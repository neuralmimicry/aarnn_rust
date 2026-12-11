// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Distributed simulation module for scaling neuromorphic workloads across multiple nodes.
//!
//! This module implements a gRPC-based distributed architecture that allows a large
//! neural network to be partitioned and simulated across a cluster of compute nodes.
//!
//! ## Architecture
//! - **Orchestrator**: A singleton node that manages the cluster, monitors node
//!   health/resources, and handles network partitioning and rebalancing.
//! - **Compute Node**: A participant that executes a subset of the neural network
//!   layers. It communicates with the Orchestrator via gRPC (heartbeats, commands)
//!   and with other compute nodes via spike streaming.
//! - **Network Partitioning**: The active hierarchical planner selects
//!   communication groups, physical area shards, layer sub-shards and their
//!   measured-latency host placement. The legacy layer range remains the
//!   worker wire projection while finer neuron-owned state moves through the
//!   stable shard executor.
//!
//! ## Communication
//! - **Discovery**: Nodes find the Orchestrator using UDP broadcast/multicast beacons.
//! - **Heartbeats**: Nodes periodically report their resource usage (CPU, RAM) and
//!   simulation performance to the Orchestrator.
//! - **Spike Streaming**: Real-time spike events are streamed between nodes to
//!   synchronize activity across layer boundaries.
//!
//! ## Key Components
//! - `DistributedNode`: The primary interface for both Orchestrator and Compute roles.
//! - `NodeState`: Maintains the local view of the cluster and managed networks.
//! - `ManagedNetwork`: Represents a partition of a neural network being simulated on the local node.
#[cfg(not(feature = "sysinfo"))]
use self::sysinfo_dummy::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
#[cfg(feature = "openmpi")]
use prost::Message;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hasher;
use std::sync::Arc;
#[cfg(feature = "sysinfo")]
use sysinfo::{Components, CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tokio::sync::{RwLock, mpsc};
use tonic::{Request, Response, Status};

#[cfg(not(feature = "sysinfo"))]
mod sysinfo_dummy {
    pub struct System;
    impl System {
        pub fn new_with_specifics(_: RefreshKind) -> Self {
            Self
        }
        pub fn refresh_cpu_usage(&mut self) {}
        pub fn refresh_memory(&mut self) {}
        pub fn global_cpu_usage(&self) -> f32 {
            0.0
        }
        pub fn available_memory(&self) -> u64 {
            0
        }
        pub fn total_memory(&self) -> u64 {
            0
        }
    }
    pub struct RefreshKind;
    impl RefreshKind {
        pub fn nothing() -> Self {
            Self
        }
        pub fn with_cpu(self, _: CpuRefreshKind) -> Self {
            self
        }
        pub fn with_memory(self, _: MemoryRefreshKind) -> Self {
            self
        }
    }
    pub struct CpuRefreshKind;
    impl CpuRefreshKind {
        pub fn everything() -> Self {
            Self
        }
    }
    pub struct MemoryRefreshKind;
    impl MemoryRefreshKind {
        pub fn everything() -> Self {
            Self
        }
    }
}
use crate::cluster_snapshot::{self, ShardSnapshotInput};
use crate::config::{LIFParams, NetworkConfig, STDPParams};
use crate::consistent_cut::{
    AsyncConsistentCutCollector, ChannelMarker, ConsistentCutCoordinator, ConsistentCutMessage,
    ParticipantReport,
};
use crate::deployment::{DeploymentConfig, ExecutionMode};
#[cfg(feature = "replicated_durability")]
use crate::deterministic::LeaseTerm;
use crate::deterministic::LogicalTag;
pub(crate) use crate::node_auth::{
    authenticated_request, certificate_sha256_der,
    configured_node_cert_fingerprints as configured_causal_node_cert_fingerprints,
    configured_node_tokens as configured_causal_node_tokens, live_causal_transport_enabled,
    validate_live_request, validate_peer_metadata as validate_causal_peer_metadata,
};
use crate::runner::Runner;
use crate::sim::{Learning, NeuronModel};
use crate::spike_io::transport::{encode_exchange, spikes_from_transport};
use crate::stable_worker::{
    StableExecutorCapability as StableExecutorCapabilityModel, StableShardApplicationAck,
    StableWorkerActivationCommand, StableWorkerRegistration,
};
#[cfg(feature = "superdense_executor")]
use crate::superdense::SuperdenseController;
use anyhow::Context;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::watch;

/// Whether a distributed network may begin stepping as soon as it is loaded.
/// Simulator launchers set this to false until their environment has completed
/// its input/output handshake; ordinary distributed launches retain the
/// historical autostart default.
pub(crate) fn distributed_autostart_enabled() -> bool {
    std::env::var("NM_DISTRIBUTED_AUTOSTART")
        .ok()
        .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
        .unwrap_or(true)
}

// Include the generated gRPC code
pub mod proto {
    tonic::include_proto!("distributed");
}

pub const PEER_STALE_AFTER: Duration = Duration::from_secs(20);
/// Special layer index used on `StreamSpikes` to inject sensory spikes from external
/// AER/HTTP sources into the network's next simulation step.
pub const EXTERNAL_SENSORY_LAYER_INDEX: u32 = u32::MAX;
/// Bound externally admitted sensory frames before they reach a worker queue.
const MAX_EXTERNAL_SENSORY_SPIKES: usize = 16 * 1024 * 1024;
pub const SENSORY_INPUT_FRAME_SCHEMA_VERSION: u32 = 1;
const EXTERNAL_SENSORY_RESERVATION_TTL: Duration = Duration::from_secs(5);
const EXTERNAL_SENSORY_INGRESS_TIMEOUT: Duration = Duration::from_secs(8);
/// Retry one idempotent preparation when a busy worker delays its acknowledgement.
const EXTERNAL_SENSORY_PREPARE_ATTEMPTS: u8 = 2;
const EXTERNAL_SENSORY_PREPARE_RETRY_DELAY: Duration = Duration::from_millis(10);
/// Default timeout budget for burst-mode spike forwarding fallback.
const DEFAULT_SPIKE_BURST_TIMEOUT_MS: u64 = 120;
/// Timeout budget for short-lived gRPC connections used by burst forwarding.
const SPIKE_BURST_CONNECT_TIMEOUT: Duration = Duration::from_millis(80);
/// Bound on opening a persistent spike stream. Only the start is bounded;
/// the stream itself stays open for as long as both peers keep it.
const SPIKE_STREAM_START_TIMEOUT: Duration = Duration::from_secs(3);
/// EWMA smoothing for per-peer transport latency tracking.
const SPIKE_LATENCY_EWMA_ALPHA: f64 = 0.2;
/// Consecutive failures before preferring the alternate transport method.
const SPIKE_FAILOVER_STREAK: u32 = 3;
/// Cap queued control/config commands per node so heartbeat payloads remain bounded.
const MAX_PENDING_COMMANDS_PER_NODE: usize = 64;
/// Bound command-result error text so a failed worker cannot inflate a
/// heartbeat indefinitely. The result is diagnostic data, never executable
/// input.
const MAX_COMMAND_RESULT_ERROR_BYTES: usize = 2048;

fn sensory_prepare_status_is_retryable(code: tonic::Code) -> bool {
    matches!(
        code,
        tonic::Code::Cancelled | tonic::Code::DeadlineExceeded | tonic::Code::Unavailable
    )
}

fn stable_registration_to_proto(
    registration: StableWorkerRegistration,
) -> StableExecutorRegistration {
    let application_acks = registration
        .application_acks
        .into_iter()
        .map(stable_application_ack_to_proto)
        .collect();
    StableExecutorRegistration {
        schema_version: registration.schema_version,
        profile: registration.profile,
        network_id: registration.network_id,
        brain_id: registration.brain_id,
        topology_generation: registration.topology_generation,
        partition_generation: registration.partition_generation,
        topology_digest: registration.topology_digest,
        plan_digest: registration.plan_digest,
        shard_ids: registration.shard_ids,
        owned_shard_ids: registration.owned_shard_ids,
        application_acks,
        lease_term: registration.lease_term,
        fencing_token: registration.fencing_token,
        current_tick: registration.current_tick,
        current_microstep: registration.current_microstep,
        state_digest: registration.state_digest,
        max_input_events: registration.max_input_events,
        max_steps_per_poll: registration.max_steps_per_poll,
        authoritative: registration.authoritative,
    }
}

/// Extract the immutable identity carried by an activation command. The
/// manifest itself remains opaque here; the target worker is responsible for
/// opening and validating it. The orchestrator only needs this identity to
/// make heartbeat delivery at-least-once and acknowledgement idempotent.
fn stable_activation_command_identity(
    command: &NetworkCommand,
) -> Option<(String, String, String, String)> {
    if command.r#type != proto::network_command::CommandType::ActivateStableWorker as i32 {
        return None;
    }
    let activation = serde_json::from_slice::<crate::stable_worker::StableWorkerActivationCommand>(
        &command.config_json,
    )
    .ok()?;
    Some((
        activation.network_id,
        activation.request_id,
        activation.manifest_digest,
        activation.placement_idempotency_key,
    ))
}

fn validate_command_result(result: &proto::NetworkCommandResult) -> Result<(), Status> {
    if result.command_type != proto::network_command::CommandType::ActivateStableWorker as i32 {
        return Err(Status::invalid_argument(
            "unsupported network command result type",
        ));
    }
    for (field, value) in [
        ("network_id", result.network_id.as_str()),
        ("request_id", result.request_id.as_str()),
        ("manifest_digest", result.manifest_digest.as_str()),
    ] {
        if value.trim().is_empty() || value.len() > 256 {
            return Err(Status::invalid_argument(format!(
                "network command result {field} is invalid"
            )));
        }
    }
    if result.placement_idempotency_key.len() > 256 {
        return Err(Status::invalid_argument(
            "network command result placement key is too large",
        ));
    }
    if result.brain_id == 0 {
        return Err(Status::invalid_argument(
            "network command result brain identity is invalid",
        ));
    }
    if result.manifest_digest.len() != 64
        || !result
            .manifest_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Status::invalid_argument(
            "network command result manifest digest is invalid",
        ));
    }
    if result.error.len() > MAX_COMMAND_RESULT_ERROR_BYTES {
        return Err(Status::invalid_argument(
            "network command result error is too large",
        ));
    }
    if result.accepted && !result.error.is_empty() {
        return Err(Status::invalid_argument(
            "accepted network command result cannot contain an error",
        ));
    }
    if !result.accepted && result.error.trim().is_empty() {
        return Err(Status::invalid_argument(
            "rejected network command result must contain an error",
        ));
    }
    Ok(())
}

fn stable_application_ack_to_proto(
    ack: StableShardApplicationAck,
) -> proto::StableShardApplicationAck {
    proto::StableShardApplicationAck {
        shard_id: ack.shard_id,
        brain_id: ack.brain_id,
        topology_generation: ack.topology_generation,
        partition_generation: ack.partition_generation,
        plan_digest: ack.plan_digest,
        lease_term: ack.lease_term,
        fencing_token: ack.fencing_token,
        applied_tick: ack.applied_tick,
        applied_microstep: ack.applied_microstep,
        state_digest: ack.state_digest,
        durable_wal_sequence: ack.durable_wal_sequence.unwrap_or(0),
        durable_wal_sequence_present: ack.durable_wal_sequence.is_some(),
        committed: ack.committed,
    }
}

fn stable_application_ack_from_proto(
    ack: &proto::StableShardApplicationAck,
) -> StableShardApplicationAck {
    StableShardApplicationAck {
        shard_id: ack.shard_id,
        brain_id: ack.brain_id,
        topology_generation: ack.topology_generation,
        partition_generation: ack.partition_generation,
        plan_digest: ack.plan_digest.clone(),
        lease_term: ack.lease_term,
        fencing_token: ack.fencing_token,
        applied_tick: ack.applied_tick,
        applied_microstep: ack.applied_microstep,
        state_digest: ack.state_digest.clone(),
        durable_wal_sequence: ack
            .durable_wal_sequence_present
            .then_some(ack.durable_wal_sequence),
        committed: ack.committed,
    }
}

fn stable_registration_from_proto(
    registration: &StableExecutorRegistration,
) -> StableWorkerRegistration {
    StableWorkerRegistration {
        schema_version: registration.schema_version,
        profile: registration.profile.clone(),
        network_id: registration.network_id.clone(),
        brain_id: registration.brain_id,
        topology_generation: registration.topology_generation,
        partition_generation: registration.partition_generation,
        topology_digest: registration.topology_digest.clone(),
        plan_digest: registration.plan_digest.clone(),
        shard_ids: registration.shard_ids.clone(),
        owned_shard_ids: registration.owned_shard_ids.clone(),
        application_acks: registration
            .application_acks
            .iter()
            .map(stable_application_ack_from_proto)
            .collect(),
        lease_term: registration.lease_term,
        fencing_token: registration.fencing_token,
        current_tick: registration.current_tick,
        current_microstep: registration.current_microstep,
        state_digest: registration.state_digest.clone(),
        max_input_events: registration.max_input_events,
        max_steps_per_poll: registration.max_steps_per_poll,
        authoritative: registration.authoritative,
    }
}

fn validate_stable_registration_shape(
    registration: &StableExecutorRegistration,
) -> Result<StableWorkerRegistration, Status> {
    let registration = stable_registration_from_proto(registration);
    registration.validate().map_err(|error| {
        Status::invalid_argument(format!("invalid stable executor registration: {error}"))
    })?;
    Ok(registration)
}

fn validate_stable_registration_admission(
    state: &NodeState,
    node_id: &str,
    network_resources: &HashMap<String, NetworkResources>,
    registrations: &[StableExecutorRegistration],
) -> Result<Vec<StableWorkerRegistration>, Status> {
    let mut validated = Vec::with_capacity(registrations.len());
    let mut network_ids = HashSet::new();
    for wire_registration in registrations {
        let registration = validate_stable_registration_shape(wire_registration)?;
        if !network_resources.contains_key(&registration.network_id) {
            return Err(Status::invalid_argument(format!(
                "stable executor network '{}' is absent from network_resources",
                registration.network_id
            )));
        }
        if registration.brain_id
            != crate::managed_durability::managed_brain_id(&registration.network_id).raw()
        {
            return Err(Status::failed_precondition(format!(
                "stable executor network '{}' reports a brain identity inconsistent with its network",
                registration.network_id
            )));
        }
        if !network_ids.insert(registration.network_id.clone()) {
            return Err(Status::invalid_argument(format!(
                "stable executor network '{}' is registered more than once",
                registration.network_id
            )));
        }

        if let Some(network) = state.network_registry.get(&registration.network_id) {
            if !network.distribution.is_empty()
                && state
                    .nodes
                    .get(node_id)
                    .and_then(|node| {
                        node.stable_executors
                            .iter()
                            .find(|existing| existing.network_id == registration.network_id)
                    })
                    .is_none()
            {
                return Err(Status::failed_precondition(format!(
                    "stable executor network '{}' cannot register while legacy placement exists",
                    registration.network_id
                )));
            }
        }

        for (other_node_id, other_node) in &state.nodes {
            if other_node_id == node_id {
                continue;
            }
            for existing in other_node
                .stable_executors
                .iter()
                .filter(|existing| existing.network_id == registration.network_id)
            {
                let existing = stable_registration_from_proto(existing);
                if !registration.same_plan_identity(&existing) {
                    return Err(Status::failed_precondition(format!(
                        "stable executor network '{}' has incompatible plan identity on node {}",
                        registration.network_id, other_node_id
                    )));
                }
                let ownership_overlaps = registration
                    .owned_shard_ids
                    .iter()
                    .any(|shard| existing.owned_shard_ids.binary_search(shard).is_ok());
                if ownership_overlaps
                    && (registration.lease_term <= existing.lease_term
                        || registration.fencing_token <= existing.fencing_token)
                {
                    return Err(Status::failed_precondition(format!(
                        "stable executor network '{}' has overlapping shard ownership without a newer fenced boundary",
                        registration.network_id
                    )));
                }
            }
        }

        if let Some(existing) = state.nodes.get(node_id).and_then(|node| {
            node.stable_executors
                .iter()
                .find(|existing| existing.network_id == registration.network_id)
        }) {
            let existing = stable_registration_from_proto(existing);
            registration
                .validate_update_from(&existing)
                .map_err(|error| {
                    Status::failed_precondition(format!(
                        "stable executor network '{}' registration update rejected: {error}",
                        registration.network_id
                    ))
                })?;
        }

        let has_pending_activation = state
            .pending_commands
            .get(node_id)
            .into_iter()
            .flatten()
            // Only activation commands carry activation JSON; parsing a
            // queued checkpoint here would scan gigabytes under the lock.
            .filter(|command| {
                command.r#type == proto::network_command::CommandType::ActivateStableWorker as i32
            })
            .filter_map(|command| {
                serde_json::from_slice::<StableWorkerActivationCommand>(&command.config_json).ok()
            })
            .any(|command| {
                command.network_id == registration.network_id
                    && command.brain_id == registration.brain_id
                    && command.target_node == node_id
            });
        if state.stable_network_ids.contains(&registration.network_id)
            && !has_pending_activation
            && state
                .nodes
                .get(node_id)
                .and_then(|node| {
                    node.stable_executors
                        .iter()
                        .find(|existing| existing.network_id == registration.network_id)
                })
                .is_none()
        {
            return Err(Status::failed_precondition(format!(
                "stable executor network '{}' is fenced until an explicit migration transaction reopens it",
                registration.network_id
            )));
        }
        validated.push(registration);
    }
    Ok(validated)
}

fn stable_capability_to_proto(
    capability: StableExecutorCapabilityModel,
) -> proto::StableExecutorCapability {
    proto::StableExecutorCapability {
        schema_version: capability.schema_version,
        profile: capability.profile,
        activation_schema_version: capability.activation_schema_version,
        max_input_events: capability.max_input_events,
        max_steps_per_poll: capability.max_steps_per_poll,
    }
}

fn validate_stable_capability_admission(
    capabilities: &[proto::StableExecutorCapability],
) -> Result<Vec<StableExecutorCapabilityModel>, Status> {
    let mut validated = Vec::with_capacity(capabilities.len());
    let mut profiles = HashSet::new();
    for wire in capabilities {
        let capability = StableExecutorCapabilityModel {
            schema_version: wire.schema_version,
            profile: wire.profile.clone(),
            activation_schema_version: wire.activation_schema_version,
            max_input_events: wire.max_input_events,
            max_steps_per_poll: wire.max_steps_per_poll,
        };
        capability.validate().map_err(|error| {
            Status::invalid_argument(format!("invalid stable executor capability: {error}"))
        })?;
        if !profiles.insert(capability.profile.clone()) {
            return Err(Status::invalid_argument(
                "stable executor capability profile is advertised more than once",
            ));
        }
        validated.push(capability);
    }
    Ok(validated)
}
fn grpc_max_message_bytes() -> usize {
    const DEFAULT: usize = 512 * 1024 * 1024;
    const MIN: usize = 4 * 1024 * 1024;
    std::env::var("NM_GRPC_MAX_MESSAGE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= MIN)
        .unwrap_or(DEFAULT)
}

use proto::distributed_neuromorphic_client::DistributedNeuromorphicClient;
use proto::distributed_neuromorphic_server::DistributedNeuromorphic;
use proto::*;

#[cfg(feature = "replicated_durability")]
use crate::causal_transport::proto::causal_data_plane_client::CausalDataPlaneClient;

fn control_action_from_command(
    cmd_type: proto::network_command::CommandType,
) -> Option<proto::control_update::Action> {
    use proto::control_update::Action;
    use proto::network_command::CommandType;
    match cmd_type {
        CommandType::Start => Some(Action::Start),
        CommandType::Stop => Some(Action::Stop),
        CommandType::Repeat => Some(Action::Repeat),
        CommandType::Reset => Some(Action::Reset),
        _ => None,
    }
}

fn command_type_from_action(
    action: proto::control_update::Action,
) -> proto::network_command::CommandType {
    use proto::control_update::Action;
    use proto::network_command::CommandType;
    match action {
        Action::Start => CommandType::Start,
        Action::Stop => CommandType::Stop,
        Action::Repeat => CommandType::Repeat,
        Action::Reset => CommandType::Reset,
        Action::New => CommandType::LoadNetwork,
    }
}

/// A command waiting in a worker's heartbeat queue.
///
/// The command is shared so a heartbeat or a payload fetch can use it without
/// copying a checkpoint under the cluster lock. A `LoadNetwork` command carries
/// its fingerprint, computed once when it is queued: hashing a gigabyte
/// checkpoint on every heartbeat under the write lock stalled every node's
/// heartbeat past its deadline.
#[derive(Clone, Debug)]
pub struct PendingCommand {
    command: Arc<NetworkCommand>,
    load_fingerprint: Option<u64>,
    /// When the full payload last went out inline, for a worker that cannot
    /// fetch payloads by reference.
    last_inline_delivery: Option<std::time::Instant>,
}

impl PendingCommand {
    /// Queues a `LoadNetwork` command whose fingerprint the caller already
    /// knows (the scheduler computes it from the held payload's cached seed).
    fn with_load_fingerprint(command: NetworkCommand, load_fingerprint: u64) -> Self {
        debug_assert_eq!(
            command.r#type,
            proto::network_command::CommandType::LoadNetwork as i32
        );
        debug_assert_eq!(
            load_fingerprint,
            network_load_command_fingerprint(
                &command.config_json,
                &command.layers,
                &command.redundant_layers,
                command.desired_aarnn_depth,
                &command.neuron_model,
                &command.learning_rule,
            ),
            "the scheduler's fingerprint must describe the queued command"
        );
        Self {
            command: Arc::new(command),
            load_fingerprint: Some(load_fingerprint),
            last_inline_delivery: None,
        }
    }

    pub fn load_fingerprint(&self) -> Option<u64> {
        self.load_fingerprint
    }

    pub fn command(&self) -> &NetworkCommand {
        &self.command
    }

    fn shared(&self) -> Arc<NetworkCommand> {
        Arc::clone(&self.command)
    }

    fn into_command(self) -> NetworkCommand {
        Arc::unwrap_or_clone(self.command)
    }
}

impl From<NetworkCommand> for PendingCommand {
    fn from(command: NetworkCommand) -> Self {
        let load_fingerprint = (command.r#type
            == proto::network_command::CommandType::LoadNetwork as i32)
            .then(|| {
                network_load_command_fingerprint(
                    &command.config_json,
                    &command.layers,
                    &command.redundant_layers,
                    command.desired_aarnn_depth,
                    &command.neuron_model,
                    &command.learning_rule,
                )
            });
        Self {
            command: Arc::new(command),
            load_fingerprint,
            last_inline_delivery: None,
        }
    }
}

impl std::ops::Deref for PendingCommand {
    type Target = NetworkCommand;

    fn deref(&self) -> &NetworkCommand {
        &self.command
    }
}

/// How long a worker that cannot fetch by reference waits before a large load
/// payload is sent inline again. It drops a repeat while the load is in
/// flight, so resending a checkpoint on every heartbeat only wastes the link.
const LOAD_INLINE_RESEND_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// What a heartbeat sends for a pending `LoadNetwork` the worker has not yet
/// reported as applied.
fn pending_load_delivery(
    pending: &PendingCommand,
    worker_fetches_payloads: bool,
    now: std::time::Instant,
) -> Option<NetworkCommand> {
    let payload_len = pending.config_json.len();
    if payload_len <= crate::load_payload::LOAD_PAYLOAD_INLINE_MAX_BYTES {
        return Some(pending.command().clone());
    }
    if worker_fetches_payloads {
        let fingerprint = pending.load_fingerprint()?;
        return Some(crate::load_payload::by_reference(
            pending.command(),
            fingerprint,
        ));
    }
    let due = pending
        .last_inline_delivery
        .is_none_or(|last| now.duration_since(last) >= LOAD_INLINE_RESEND_AFTER);
    due.then(|| pending.command().clone())
}

fn enqueue_pending_command(
    pending_commands: &mut HashMap<String, Vec<PendingCommand>>,
    node_id: String,
    cmd: impl Into<PendingCommand>,
) {
    let cmd = cmd.into();
    let queue = pending_commands.entry(node_id.clone()).or_default();
    queue.retain(|existing| {
        !(existing.network_id == cmd.network_id && existing.r#type == cmd.r#type)
    });
    queue.push(cmd);
    if queue.len() > MAX_PENDING_COMMANDS_PER_NODE {
        let overflow = queue.len() - MAX_PENDING_COMMANDS_PER_NODE;
        queue.drain(0..overflow);
        nm_err!(
            "[warn] Pending command queue overflow for {} (max {}); dropped {} oldest commands",
            node_id,
            MAX_PENDING_COMMANDS_PER_NODE,
            overflow
        );
    }
}

/// Whether the exact load command is already queued for the node. Compares
/// cached fingerprints: comparing gigabyte payloads byte for byte under the
/// cluster lock was a measurable share of the orchestrator's CPU.
fn pending_load_command_matches(
    pending_commands: &HashMap<String, Vec<PendingCommand>>,
    node_id: &str,
    network_id: &str,
    expected_load_fingerprint: u64,
) -> bool {
    pending_commands
        .get(node_id)
        .into_iter()
        .flatten()
        .any(|command| {
            command.network_id == network_id
                && command.r#type == proto::network_command::CommandType::LoadNetwork as i32
                && command.load_fingerprint() == Some(expected_load_fingerprint)
        })
}

fn fresh_single_neuron_config(desired_depth: u32) -> NetworkConfig {
    let mut cfg = NetworkConfig::default();
    if desired_depth > 0 {
        cfg.aarnn_layer_depth = desired_depth as usize;
    }
    cfg
}

fn fresh_single_neuron_snapshot(
    desired_depth: u32,
    model: NeuronModel,
    learning: Learning,
) -> Result<(NetworkConfig, String), String> {
    let cfg = fresh_single_neuron_config(desired_depth);
    let runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        cfg.clone(),
        model,
        learning,
    );
    runner
        .export_network_json()
        .map(|json| (cfg, json))
        .map_err(|e| e.to_string())
}

fn default_workspace_autosave_steps() -> u64 {
    10
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NetworkWorkspaceBinding {
    pub workspace_id: String,
    pub latest_snapshot_path: String,
    #[serde(default)]
    pub manifest_path: Option<String>,
    #[serde(default = "default_workspace_autosave_steps")]
    pub autosave_steps: u64,
}

fn load_workspace_bindings_from_env() -> HashMap<String, NetworkWorkspaceBinding> {
    let Some(raw) = std::env::var("NM_RUNTIME_WORKSPACE_BINDINGS").ok() else {
        return HashMap::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HashMap::new();
    }
    serde_json::from_str(trimmed).unwrap_or_else(|err| {
        nm_err!(
            "[warn] Failed to parse NM_RUNTIME_WORKSPACE_BINDINGS: {}",
            err
        );
        HashMap::new()
    })
}

fn atomic_write_workspace_snapshot(path: &str, payload: &[u8]) -> anyhow::Result<()> {
    let path = std::path::Path::new(path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create '{}'", parent.display()))?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", fastrand::u32(..)));
    let mut file = std::fs::File::create(&tmp_path)
        .with_context(|| format!("failed to create '{}'", tmp_path.display()))?;
    std::io::Write::write_all(&mut file, payload)
        .with_context(|| format!("failed to write '{}'", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to flush '{}'", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename '{}' to '{}'",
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

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn update_workspace_manifest_saved_at(path: &str, saved_at_ms: u64) -> anyhow::Result<()> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("failed to read '{}'", path))?;
    let mut value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("failed to parse '{}'", path))?;
    let Some(obj) = value.as_object_mut() else {
        anyhow::bail!("workspace manifest '{}' is not a JSON object", path);
    };
    obj.insert("updated_at_ms".to_string(), serde_json::json!(saved_at_ms));
    obj.insert(
        "last_saved_at_ms".to_string(),
        serde_json::json!(saved_at_ms),
    );
    let payload = serde_json::to_vec_pretty(&value)
        .with_context(|| format!("failed to serialize '{}'", path))?;
    atomic_write_workspace_snapshot(path, &payload)
}

fn persist_workspace_snapshot(
    binding: &NetworkWorkspaceBinding,
    snapshot_json: &str,
) -> anyhow::Result<()> {
    // An atomic write needs room for the new copy beside the old one; a full
    // disk would otherwise fail mid-write or starve the host.
    crate::monitor::check_disk_for_write(
        std::path::Path::new(&binding.latest_snapshot_path),
        snapshot_json.len() as u64,
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    atomic_write_workspace_snapshot(&binding.latest_snapshot_path, snapshot_json.as_bytes())?;
    if let Some(manifest_path) = binding.manifest_path.as_deref() {
        if let Err(err) = update_workspace_manifest_saved_at(manifest_path, now_ms()) {
            nm_err!(
                "[warn] Failed to update workspace manifest '{}' after snapshot save: {}",
                manifest_path,
                err
            );
        }
    }
    Ok(())
}

async fn run_workspace_autosave_writer(
    network_id: String,
    mut receiver: mpsc::Receiver<WorkspaceAutosaveJob>,
) {
    let mut last_published_step = 0_u64;
    while let Some(job) = receiver.recv().await {
        // A worker emits jobs in commit order. Keep this guard as a second
        // line of defence if a future recovery path replays an older job.
        if job.committed_step < last_published_step {
            nm_err!(
                "[warn] Ignoring stale autosave for network {} at step {} (last published {})",
                network_id,
                job.committed_step,
                last_published_step
            );
            continue;
        }
        let committed_step = job.committed_step;
        let workspace_id = job.binding.workspace_id.clone();
        let result = tokio::task::spawn_blocking(move || {
            persist_workspace_snapshot(&job.binding, &job.snapshot_json)
        })
        .await;
        match result {
            Ok(Ok(())) => {
                last_published_step = committed_step;
            }
            Ok(Err(error)) => nm_err!(
                "[warn] Failed to persist workspace '{}' for network {} at committed step {}: {}",
                workspace_id,
                network_id,
                committed_step,
                error
            ),
            Err(error) => nm_err!(
                "[warn] Workspace autosave writer failed for network {} at committed step {}: {}",
                network_id,
                committed_step,
                error
            ),
        }
    }
}

fn apply_control_to_managed_network(
    net: &mut ManagedNetwork,
    action: proto::control_update::Action,
) {
    // A control command decides the playing state from here on; a pending
    // resource resume must not undo it.
    net.resource_paused = false;
    match action {
        proto::control_update::Action::Start => {
            net.playing = true;
        }
        proto::control_update::Action::Stop => {
            net.playing = false;
            net.remote_spikes_fwd.clear();
            net.remote_spikes_bwd.clear();
            net.remote_spike_steps_fwd.clear();
            net.remote_spike_steps_bwd.clear();
            net.remote_membrane_v.clear();
            discard_staged_remote_layers(&net.external_sensory_ingress);
            net.shard_lockstep_origin = None;
        }
        proto::control_update::Action::Repeat => {
            net.runner.reset();
            #[cfg(feature = "superdense_executor")]
            net.superdense.reset();
            net.remote_spikes_fwd.clear();
            net.remote_spikes_bwd.clear();
            net.remote_spike_steps_fwd.clear();
            net.remote_spike_steps_bwd.clear();
            net.remote_membrane_v.clear();
            discard_staged_remote_layers(&net.external_sensory_ingress);
            net.shard_lockstep_origin = None;
            net.avg_step_time_ms = 0.0;
            net.playing = true;
        }
        proto::control_update::Action::Reset => {
            let mut runner = Runner::new(
                net.initial_lif.clone(),
                net.initial_stdp.clone(),
                net.initial_config.clone(),
                net.initial_model.clone(),
                net.initial_learning.clone(),
            );
            restore_configured_io_dimensions(&mut runner, &net.initial_config, &net.id);
            if !net.assigned_layers.is_empty() {
                if let (Some(min), Some(max)) = (
                    net.assigned_layers.iter().min(),
                    net.assigned_layers.iter().max(),
                ) {
                    runner.layer_range = Some(*min as usize..(*max as usize + 1));
                    #[cfg(feature = "growth3d")]
                    runner.rebuild_default_topology();
                }
            }
            net.runner = runner;
            #[cfg(feature = "superdense_executor")]
            net.superdense.reset();
            net.remote_spikes_fwd.clear();
            net.remote_spikes_bwd.clear();
            net.remote_spike_steps_fwd.clear();
            net.remote_spike_steps_bwd.clear();
            net.remote_membrane_v.clear();
            discard_staged_remote_layers(&net.external_sensory_ingress);
            net.shard_lockstep_origin = None;
            net.avg_step_time_ms = 0.0;
            net.playing = false;
        }
        proto::control_update::Action::New => {
            let lif = net.runner.lif.clone();
            let stdp = net.runner.stdp.clone();
            let model = net.runner.neuron_model;
            let learning = net.runner.learning;
            let cfg = fresh_single_neuron_config(net.desired_aarnn_depth);
            let mut runner = Runner::new(lif.clone(), stdp.clone(), cfg.clone(), model, learning);
            if !net.assigned_layers.is_empty() {
                if let (Some(min), Some(max)) = (
                    net.assigned_layers.iter().min(),
                    net.assigned_layers.iter().max(),
                ) {
                    runner.layer_range = Some(*min as usize..(*max as usize + 1));
                    #[cfg(feature = "growth3d")]
                    runner.rebuild_default_topology();
                }
            }
            net.runner = runner;
            #[cfg(feature = "superdense_executor")]
            net.superdense.reset();
            net.remote_spikes_fwd.clear();
            net.remote_spikes_bwd.clear();
            net.remote_spike_steps_fwd.clear();
            net.remote_spike_steps_bwd.clear();
            net.remote_membrane_v.clear();
            discard_staged_remote_layers(&net.external_sensory_ingress);
            net.shard_lockstep_origin = None;
            net.avg_step_time_ms = 0.0;
            net.playing = false;
            net.initial_config = cfg;
            net.initial_model = model;
            net.initial_learning = learning;
            net.initial_lif = lif;
            net.initial_stdp = stdp;
        }
    }
}

/// Pause a playing network because memory stayed critical. Its state stays
/// in memory and it is marked so the pacer can start it again later.
fn pause_for_resources(net: &mut ManagedNetwork, reason: &str) {
    if net.playing {
        net.playing = false;
        net.resource_paused = true;
        lock_external_sensory_ingress(&net.external_sensory_ingress).sync_network_metadata(net);
        nm_err!("[error] {}", reason);
    }
}

/// Start a network again once memory has recovered, but only if the pacer
/// paused it and no control command has decided its state since.
fn resume_after_resources(net: &mut ManagedNetwork, reason: &str) -> bool {
    if !net.resource_paused {
        return false;
    }
    net.resource_paused = false;
    if net.playing {
        return false;
    }
    net.playing = true;
    lock_external_sensory_ingress(&net.external_sensory_ingress).sync_network_metadata(net);
    nm_log!("[info] {}", reason);
    true
}

fn split_host_port(addr: &str) -> Option<(String, u16)> {
    let trimmed = addr.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let without_path = without_scheme.split('/').next().unwrap_or(without_scheme);
    if without_path.starts_with('[') {
        let end = without_path.find(']')?;
        let host = &without_path[1..end];
        let port_str = without_path.get(end + 1..)?.strip_prefix(':')?;
        let port = port_str.parse().ok()?;
        return Some((host.to_string(), port));
    }
    let mut parts = without_path.rsplitn(2, ':');
    let port_str = parts.next()?;
    let host = parts.next()?;
    let port = port_str.parse().ok()?;
    Some((host.to_string(), port))
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{}]:{}", host, port)
    } else {
        format!("{}:{}", host, port)
    }
}

/// Normalize and de-duplicate a sequence of orchestrator endpoints while
/// preserving preference order. Values may be comma, semicolon, or
/// whitespace separated so they can be supplied conveniently through env.
pub fn merge_orchestrator_endpoints<I, S>(values: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut endpoints = Vec::new();
    let mut seen = HashSet::new();
    for value in values {
        for raw in value.as_ref().split([',', ';', ' ', '\t', '\n']) {
            let raw = raw.trim().trim_end_matches('/');
            if raw.is_empty() {
                continue;
            }
            let endpoint = if raw.starts_with("http://") || raw.starts_with("https://") {
                raw.to_string()
            } else {
                format!("http://{raw}")
            };
            if seen.insert(endpoint.clone()) {
                endpoints.push(endpoint);
            }
        }
    }
    endpoints
}

/// Whether a worker may join an orchestrator it heard on UDP discovery.
///
/// Discovery rescues a worker that was given no orchestrator. Any process on
/// the host or subnet can beacon, so a worker with configured endpoints only
/// accepts a beacon naming one of them. Otherwise a host that also runs
/// private test clusters captures its production worker whenever a configured
/// join times out: on 28 Nov 2026 the sm01 shared-brain worker joined a
/// replicate run's loopback orchestrator and left the production brain.
/// `NM_DISCOVERY_ACCEPT_UNLISTED=1` restores the permissive behaviour.
pub fn discovered_orchestrator_admissible(
    configured: &[String],
    discovered: &str,
    accept_unlisted: bool,
) -> bool {
    if accept_unlisted || configured.is_empty() {
        return true;
    }
    merge_orchestrator_endpoints([discovered])
        .first()
        .is_some_and(|endpoint| configured.contains(endpoint))
}

fn discovery_target_tokens(configured: Option<&str>) -> Vec<String> {
    let configured = configured.unwrap_or_default();
    let disable_defaults = std::env::var("NM_DISCOVERY_DISABLE_DEFAULTS")
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    let mut targets = if disable_defaults {
        Vec::new()
    } else {
        vec![
            "255.255.255.255:50050".to_string(),
            "127.0.0.1:50050".to_string(),
        ]
    };
    let mut seen = targets.iter().cloned().collect::<HashSet<_>>();
    for raw in configured.split([',', ';', ' ', '\t', '\n']) {
        let raw = raw
            .trim()
            .trim_start_matches("udp://")
            .trim_end_matches('/');
        if raw.is_empty() {
            continue;
        }
        let target = if split_host_port(raw).is_some() {
            raw.to_string()
        } else {
            format!("{raw}:50050")
        };
        if seen.insert(target.clone()) {
            targets.push(target);
        }
    }
    targets
}

async fn resolve_discovery_targets() -> Vec<SocketAddr> {
    let configured = std::env::var("NM_DISCOVERY_TARGETS").ok();
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();
    for target in discovery_target_tokens(configured.as_deref()) {
        match tokio::net::lookup_host(target.as_str()).await {
            Ok(addrs) => {
                for addr in addrs {
                    if seen.insert(addr) {
                        resolved.push(addr);
                    }
                }
            }
            Err(err) => nm_err!(
                "[warn] Ignoring invalid discovery target '{}': {}",
                target,
                err
            ),
        }
    }
    resolved
}

fn peer_id_from_remote_addr(state: &NodeState, remote_addr: Option<SocketAddr>) -> Option<String> {
    let remote = remote_addr?;
    for (node_id, addr) in &state.peers {
        if let Some((host, port)) = split_host_port(addr) {
            if port != remote.port() {
                continue;
            }
            if host == remote.ip().to_string() {
                return Some(node_id.clone());
            }
            if host == "0.0.0.0" {
                return Some(node_id.clone());
            }
            if host.eq_ignore_ascii_case("localhost") && remote.ip().is_loopback() {
                return Some(node_id.clone());
            }
            if host == "127.0.0.1" && remote.ip().is_loopback() {
                return Some(node_id.clone());
            }
        }
    }
    None
}

#[cfg(feature = "openmpi")]
fn mpi_rank_from_node_id(node_id: &str) -> Option<i32> {
    node_id.rsplit_once("_mpi")?.1.parse::<i32>().ok()
}

#[cfg(feature = "openmpi")]
fn peer_id_from_mpi_rank(state: &NodeState, rank: i32) -> Option<String> {
    if mpi_rank_from_node_id(&state.node_id) == Some(rank) {
        return Some(state.node_id.clone());
    }
    for node_id in state.peers.keys() {
        if mpi_rank_from_node_id(node_id) == Some(rank) {
            return Some(node_id.clone());
        }
    }
    None
}

fn normalize_peer_address(advertised: &str, remote_addr: Option<SocketAddr>) -> (String, String) {
    let trimmed = advertised.trim();
    let fallback_display = trimmed.to_string();
    let fallback_connect = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    };

    let Some((mut host, port)) = split_host_port(trimmed) else {
        return (fallback_display, fallback_connect);
    };

    if let Some(remote_ip) = remote_addr.map(|addr| addr.ip()) {
        let host_lc = host.to_ascii_lowercase();
        let needs_replace = match host_lc.as_str() {
            "0.0.0.0" | "::" | "0:0:0:0:0:0:0:0" | "localhost" => true,
            "127.0.0.1" | "::1" => !remote_ip.is_loopback(),
            _ => false,
        };
        if needs_replace {
            host = remote_ip.to_string();
        }
    }

    let display_addr = format_host_port(&host, port);
    let connect_addr = format!("http://{}", display_addr);
    (display_addr, connect_addr)
}

/// Connect a peer client within `timeout_budget`.
///
/// The budget bounds connection setup only. Peer clients are cached in
/// `NodeState::clients` and shared by spike, sensory, snapshot and GA
/// callers, so the channel carries no request timeout: a channel-wide
/// `Endpoint::timeout` would hand the 80 ms budget of whichever burst sender
/// connected first to every later call. Each call sets its own deadline
/// (`tokio::time::timeout` or `Request::set_timeout`).
async fn connect_peer_with_timeout(
    addr: &str,
    timeout_budget: Duration,
) -> Result<DistributedNeuromorphicClient<tonic::transport::Channel>, String> {
    let target = if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_string()
    } else {
        format!("http://{}", addr)
    };
    let endpoint =
        crate::management::grpc_client_endpoint(&target)?.connect_timeout(timeout_budget);
    match tokio::time::timeout(
        timeout_budget,
        DistributedNeuromorphicClient::connect(endpoint),
    )
    .await
    {
        Ok(Ok(client)) => {
            let grpc_max_msg_bytes = grpc_max_message_bytes();
            Ok(client
                .max_decoding_message_size(grpc_max_msg_bytes)
                .max_encoding_message_size(grpc_max_msg_bytes))
        }
        Ok(Err(e)) => Err(format!("connect failed for {}: {}", target, e)),
        Err(_) => Err(format!("connect timeout for {}", target)),
    }
}

async fn connect_peer(
    addr: &str,
) -> Result<DistributedNeuromorphicClient<tonic::transport::Channel>, String> {
    connect_peer_with_timeout(addr, Duration::from_secs(3)).await
}

/// Settings of the automatic AARNN depth controller, read once per process.
struct AarnnDepthControllerConfig {
    enabled: bool,
    target_ms: f32,
    warmup_steps: usize,
    minimum_depth: usize,
    /// Steps measured at a new depth before the next change.
    cooldown_steps: usize,
    /// Minimum wall time between two changes.
    cooldown: Duration,
}

fn aarnn_depth_controller_config() -> &'static AarnnDepthControllerConfig {
    static CONFIG: std::sync::OnceLock<AarnnDepthControllerConfig> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| {
        let parsed = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let realtime_ipc = env_flag("NM_REALTIME_IPC").unwrap_or(false);
        AarnnDepthControllerConfig {
            enabled: env_flag("NM_AUTO_AARNN_DEPTH").unwrap_or(!realtime_ipc),
            target_ms: std::env::var("NM_AARNN_DEPTH_TARGET_STEP_MS")
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v >= 0.5)
                .unwrap_or(10.0),
            warmup_steps: parsed("NM_AARNN_DEPTH_WARMUP_STEPS").unwrap_or(250) as usize,
            // A depth-zero network can remain transport-ready while
            // producing no meaningful network output. Keep a configurable
            // floor for output-producing workloads; operators can still set
            // it to zero for intentionally shallow simulations.
            minimum_depth: parsed("NM_AARNN_MIN_DEPTH").unwrap_or(0) as usize,
            cooldown_steps: parsed("NM_AARNN_DEPTH_COOLDOWN_STEPS").unwrap_or(8).max(1) as usize,
            cooldown: Duration::from_millis(parsed("NM_AARNN_DEPTH_COOLDOWN_MS").unwrap_or(5_000)),
        }
    })
}

/// Per-worker state of the automatic AARNN depth controller.
///
/// It averages the step's computation time only, never waits for the
/// Runner lock. Depth goes down while that average exceeds the target and up
/// only once it falls below half the target; after each change the average
/// restarts at the new depth and no further change is made until the
/// cool-down (steps and wall time) has passed. Without this a noisy
/// measurement flipped the depth thousands of times in ten minutes.
#[derive(Default)]
struct AarnnDepthController {
    compute_ewma_ms: Option<f32>,
    steps_at_depth: usize,
    last_change: Option<std::time::Instant>,
}

impl AarnnDepthController {
    /// Record one step's computation time; return the depth to apply and
    /// the average that triggered it when the depth should change.
    fn observe(
        &mut self,
        config: &AarnnDepthControllerConfig,
        compute_ms: f32,
        runner_step: usize,
        depth: usize,
        desired_depth: usize,
        now: std::time::Instant,
    ) -> Option<(usize, f32)> {
        let average = match self.compute_ewma_ms {
            None => compute_ms,
            Some(previous) => 0.9 * previous + 0.1 * compute_ms,
        };
        self.compute_ewma_ms = Some(average);
        self.steps_at_depth = self.steps_at_depth.saturating_add(1);
        if !config.enabled
            || runner_step < config.warmup_steps
            || self.steps_at_depth < config.cooldown_steps
            || self
                .last_change
                .is_some_and(|changed| now.duration_since(changed) < config.cooldown)
        {
            return None;
        }
        let minimum_depth = config.minimum_depth.min(desired_depth);
        let next = if average > config.target_ms && depth > minimum_depth {
            depth - 1
        } else if average < config.target_ms * 0.5 && depth < desired_depth {
            depth + 1
        } else {
            return None;
        };
        self.compute_ewma_ms = None;
        self.steps_at_depth = 0;
        self.last_change = Some(now);
        Some((next, average))
    }
}

/// Opt-in lock-step execution of layer shards (`NM_SHARD_LOCKSTEP=1`).
fn shard_lockstep_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| env_flag("NM_SHARD_LOCKSTEP").unwrap_or(false))
}

fn env_flag(name: &str) -> Option<bool> {
    match std::env::var(name)
        .ok()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Production cutover is a deployment gate, not an alias for enabling the
/// migration features.  Keep this check in the distributed startup path so a
/// binary cannot silently run the legacy SpikeBatch/Runner path while an
/// operator believes production mode is active.
pub fn validate_production_cutover_config(
    node_id: &str,
    is_orchestrator: bool,
) -> Result<(), String> {
    if !crate::management::production_cutover_enabled() {
        return Ok(());
    }
    if node_id.trim().is_empty() {
        return Err("NM_PRODUCTION_CUTOVER requires a stable node identity".to_owned());
    }
    if !live_causal_transport_enabled() {
        return Err(
            "NM_PRODUCTION_CUTOVER requires NM_CAUSAL_TRANSPORT_LIVE=1 on every node".to_owned(),
        );
    }
    if !cfg!(feature = "management_v1") {
        return Err("NM_PRODUCTION_CUTOVER requires the management_v1 feature".to_owned());
    }
    validate_live_causal_transport_config(node_id)?;
    if is_orchestrator {
        crate::management::validate_production_management_config()?;
        validate_cluster_snapshot_root(std::env::var("NM_CLUSTER_SNAPSHOT_ROOT").ok().as_deref())?;
    }
    Ok(())
}

fn validate_cluster_snapshot_root(root: Option<&str>) -> Result<(), String> {
    let root = root.ok_or_else(|| {
        "NM_PRODUCTION_CUTOVER requires NM_CLUSTER_SNAPSHOT_ROOT for durable cluster cuts"
            .to_owned()
    })?;
    if root.trim().is_empty() {
        return Err("NM_CLUSTER_SNAPSHOT_ROOT must not be empty".to_owned());
    }
    Ok(())
}

/// Validate the deployment contract required by the live authoritative causal
/// path.  The normal reference profile may use plaintext and omitted node
/// credentials; an enabled live path may not.  `NM_CAUSAL_NODE_TOKENS` is a
/// temporary deployment credential bridge until node identity is supplied by
/// the production workload-mTLS provider.  It is intentionally per-node,
/// rather than one shared gateway secret.
pub fn validate_live_causal_transport_config(node_id: &str) -> Result<(), String> {
    if !live_causal_transport_enabled() {
        return Ok(());
    }
    if !cfg!(feature = "replicated_durability") {
        return Err(
            "NM_CAUSAL_TRANSPORT_LIVE requires the replicated_durability feature".to_owned(),
        );
    }
    if crate::managed_durability::configured_root().is_none() {
        return Err(
            "live causal transport requires NM_DURABLE_SHARD_ROOT for every managed network"
                .to_owned(),
        );
    }
    let warm_root = crate::managed_durability::configured_warm_root().ok_or_else(|| {
        "live causal transport requires NM_WARM_REPLICA_ROOT for warm recovery".to_owned()
    })?;
    let durable_root = crate::managed_durability::configured_root().expect("checked above");
    if durable_root == warm_root {
        return Err(
            "NM_DURABLE_SHARD_ROOT and NM_WARM_REPLICA_ROOT must be distinct failure domains"
                .to_owned(),
        );
    }
    let (replicas, members) = crate::managed_durability::configured_replicated_authority()?
        .ok_or_else(|| {
            "live causal transport requires an explicit replicated authority; the single-file authority is reference-only".to_owned()
        })?;
    if members.len() < 3 {
        return Err("live causal transport requires at least three authority members".to_owned());
    }
    let mut replica_paths = std::collections::BTreeSet::new();
    for (_, path) in replicas {
        if !replica_paths.insert(path.clone()) {
            return Err("authority replica paths must be distinct".to_owned());
        }
    }
    crate::management::configured_grpc_server_tls()?
        .ok_or_else(|| "live causal transport requires mutual TLS configuration".to_owned())?;
    let local_token = std::env::var("NM_CAUSAL_NODE_TOKEN")
        .map_err(|_| "live causal transport requires NM_CAUSAL_NODE_TOKEN".to_owned())?;
    if local_token.trim().is_empty() {
        return Err("NM_CAUSAL_NODE_TOKEN must not be empty".to_owned());
    }
    let tokens = configured_causal_node_tokens()?;
    if tokens
        .get(node_id)
        .is_none_or(|expected| expected != &local_token)
    {
        return Err(format!(
            "NM_CAUSAL_NODE_TOKENS must contain the configured token for node {node_id}"
        ));
    }
    let fingerprints = configured_causal_node_cert_fingerprints()?;
    if !fingerprints.contains_key(node_id) {
        return Err(format!(
            "NM_CAUSAL_NODE_CERT_SHA256 must contain the configured node {node_id}"
        ));
    }
    Ok(())
}

fn unix_timestamp_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct DeploymentTransitionRecord {
    observed_at: std::time::Instant,
    ts_ms: u64,
    reason: String,
    source: String,
}

fn sync_network_status_transition(
    status: &mut proto::NetworkStatus,
    transition: Option<&DeploymentTransitionRecord>,
) {
    if let Some(transition) = transition {
        status.last_transition_reason = transition.reason.clone();
        status.last_transition_ts_ms = transition.ts_ms;
        status.last_transition_source = transition.source.clone();
    } else {
        status.last_transition_reason.clear();
        status.last_transition_ts_ms = 0;
        status.last_transition_source.clear();
    }
}

pub(crate) fn sync_network_status_deployment(
    status: &mut proto::NetworkStatus,
    deployment: &DeploymentConfig,
) {
    status.deployment_modes = deployment
        .modes
        .iter()
        .map(|mode| mode.as_str().to_string())
        .collect();
    status.deployment_scope = deployment.scope.as_str().to_string();
    status.live_transition_allowed = deployment.allows_live_transition();
    status.autonomous_transition_enabled = deployment.allows_autonomous_transition();
}

fn deployment_modes_label(deployment: &DeploymentConfig) -> String {
    if deployment.modes.is_empty() {
        "auto".to_string()
    } else {
        deployment
            .modes
            .iter()
            .map(|mode| mode.as_str())
            .collect::<Vec<_>>()
            .join("+")
    }
}

#[allow(dead_code)]
pub(crate) fn sync_network_status_deployment_from_payload(
    status: &mut proto::NetworkStatus,
    payload: &str,
) {
    let deployment = network_deployment_from_payload(payload).unwrap_or_default();
    sync_network_status_deployment(status, &deployment);
    sync_network_status_transition(status, None);
}

/// A network payload (checkpoint or bare `NetworkConfig`) held by the
/// orchestrator, with the small projections that control-plane paths read
/// from it computed once.
///
/// The shared brain's checkpoint is about 500 MB of JSON. `GetSystemStatus`
/// cloned and re-parsed it on every call, and every placement pass parsed it
/// again and hashed it once per worker, all under the cluster state lock,
/// to read a deployment policy, a few layer shapes and a fingerprint. Every
/// RPC that needs that lock, spike forwarding included, waited behind them.
/// A held payload never changes: replacing it replaces the entry, and the
/// cached projections go with the old one.
#[derive(Debug)]
pub struct HeldNetworkPayload {
    payload: String,
    metadata: std::sync::OnceLock<Option<Arc<crate::runner::SnapshotMetadata>>>,
    deployment: std::sync::OnceLock<Option<DeploymentConfig>>,
    load_command_seed: std::sync::OnceLock<u64>,
}

impl HeldNetworkPayload {
    pub fn new(payload: String) -> Self {
        Self {
            payload,
            metadata: std::sync::OnceLock::new(),
            deployment: std::sync::OnceLock::new(),
            load_command_seed: std::sync::OnceLock::new(),
        }
    }

    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// Checkpoint configuration and matrix shapes, or `None` when the
    /// payload is not a checkpoint.
    fn snapshot_metadata(&self) -> Option<Arc<crate::runner::SnapshotMetadata>> {
        self.metadata
            .get_or_init(|| {
                crate::runner::decode_snapshot_metadata_with_profile_backfill(&self.payload)
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    /// Same answer as [`network_deployment_from_payload`] on this payload.
    fn deployment(&self) -> Option<DeploymentConfig> {
        self.deployment
            .get_or_init(|| {
                if let Some(metadata) = self.snapshot_metadata() {
                    let mut deployment = metadata.net.deployment.clone();
                    deployment.normalize();
                    return Some(deployment);
                }
                network_deployment_from_config_payload(&self.payload)
            })
            .clone()
    }

    /// Same answer as [`network_load_command_fingerprint`] for a load command
    /// carrying this payload; the pass over the payload bytes is made once.
    fn load_command_fingerprint(
        &self,
        layers: &[u32],
        redundant_layers: &[u32],
        desired_aarnn_depth: u32,
        neuron_model: &str,
        learning_rule: &str,
    ) -> u64 {
        let seed = *self
            .load_command_seed
            .get_or_init(|| network_load_command_fingerprint_seed(self.payload.as_bytes()));
        network_load_command_fingerprint_from_seed(
            seed,
            layers,
            redundant_layers,
            desired_aarnn_depth,
            neuron_model,
            learning_rule,
        )
    }
}

/// The orchestrator's held network payloads by network ID. Entries are
/// shared, so a placement pass can keep using a payload (and its cached
/// projections) without copying it while the map changes.
#[derive(Debug, Default)]
pub struct NetworkSnapshots {
    entries: HashMap<String, Arc<HeldNetworkPayload>>,
}

impl NetworkSnapshots {
    pub fn get(&self, network_id: &str) -> Option<&String> {
        self.entries.get(network_id).map(|held| &held.payload)
    }

    /// The held payload with its cached projections, ignoring a blank
    /// payload as every reader of the map does.
    pub fn held(&self, network_id: &str) -> Option<&Arc<HeldNetworkPayload>> {
        self.entries
            .get(network_id)
            .filter(|held| !held.payload.trim().is_empty())
    }

    /// The entry as stored, blank or not, shared with the map.
    fn shared(&self, network_id: &str) -> Option<Arc<HeldNetworkPayload>> {
        self.entries.get(network_id).cloned()
    }

    pub fn insert(&mut self, network_id: String, payload: String) {
        self.insert_held(network_id, Arc::new(HeldNetworkPayload::new(payload)));
    }

    pub fn insert_held(&mut self, network_id: String, held: Arc<HeldNetworkPayload>) {
        self.entries.insert(network_id, held);
    }

    pub fn remove(&mut self, network_id: &str) {
        self.entries.remove(network_id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Deployment policy of the payload the status of `network_id` is derived
/// from: the held snapshot when there is one, else the registered config.
fn network_status_deployment(
    snapshots: &NetworkSnapshots,
    network_id: &str,
    config_json: &str,
) -> Option<DeploymentConfig> {
    match snapshots.held(network_id) {
        Some(held) => held.deployment(),
        None => network_deployment_from_payload(config_json),
    }
}

fn network_deployment_from_config_payload(payload: &str) -> Option<DeploymentConfig> {
    serde_json::from_str::<NetworkConfig>(payload)
        .ok()
        .map(|cfg| {
            let mut deployment = cfg.deployment;
            deployment.normalize();
            deployment
        })
}

fn network_deployment_from_payload(payload: &str) -> Option<DeploymentConfig> {
    if payload.trim().is_empty() {
        return None;
    }
    if let Ok(snapshot) = crate::runner::decode_snapshot_metadata_with_profile_backfill(payload) {
        let mut deployment = snapshot.net.deployment;
        deployment.normalize();
        return Some(deployment);
    }
    network_deployment_from_config_payload(payload)
}

pub(crate) fn payload_with_updated_deployment(
    payload: &str,
    deployment: &DeploymentConfig,
) -> Option<String> {
    if payload.trim().is_empty() {
        return None;
    }
    if let Ok(mut snapshot) = crate::runner::decode_snapshot_with_profile_backfill(payload) {
        snapshot.net.deployment = deployment.clone();
        return serde_json::to_string(&snapshot).ok();
    }
    if let Ok(mut cfg) = serde_json::from_str::<NetworkConfig>(payload) {
        cfg.deployment = deployment.clone();
        return serde_json::to_string(&cfg).ok();
    }
    None
}

fn network_config_from_config_payload(payload: &str) -> Option<NetworkConfig> {
    if payload.trim().is_empty() {
        return None;
    }
    if crate::runner::decode_snapshot_metadata_with_profile_backfill(payload).is_ok() {
        return None;
    }
    serde_json::from_str::<NetworkConfig>(payload).ok()
}

fn network_config_from_payload(payload: &str) -> Option<NetworkConfig> {
    if payload.trim().is_empty() {
        return None;
    }
    if let Ok(snapshot) = crate::runner::decode_snapshot_metadata_with_profile_backfill(payload) {
        return Some(snapshot.net);
    }
    serde_json::from_str::<NetworkConfig>(payload).ok()
}

fn network_config_shape_compatible(
    current_cfg: &NetworkConfig,
    requested_cfg: &NetworkConfig,
) -> bool {
    current_cfg.num_sensory_neurons == requested_cfg.num_sensory_neurons
        && current_cfg.num_hidden_layers == requested_cfg.num_hidden_layers
        && current_cfg.num_hidden_per_layer_initial == requested_cfg.num_hidden_per_layer_initial
        && current_cfg.num_output_neurons == requested_cfg.num_output_neurons
        && current_cfg.io_channels_are_biological == requested_cfg.io_channels_are_biological
}

/// Materialize configured I/O slots on a distributed runner after load.
///
/// `Runner::new` intentionally starts unprofiled biological AARNNs with no
/// sensory or output neurons so growth can form those populations over time.
/// A distributed network config, however, is also the I/O contract consumed
/// by external devices. Preserve any explicit configured dimensions so a
/// worker reload cannot publish a zero-width sensory mailbox for a network
/// that was configured for external input.
fn restore_configured_io_dimensions(runner: &mut Runner, config: &NetworkConfig, network_id: &str) {
    let previous_sensory = runner.net.num_sensory_neurons;
    let previous_output = runner.net.num_output_neurons;
    if config.num_sensory_neurons > runner.net.num_sensory_neurons {
        let seed = configured_io_resize_seed(network_id, "sensory", config.num_sensory_neurons);
        runner.resize_sensory_seeded(config.num_sensory_neurons, seed);
    }
    if config.num_output_neurons > runner.net.num_output_neurons {
        let seed = configured_io_resize_seed(network_id, "output", config.num_output_neurons);
        runner.resize_output_seeded(config.num_output_neurons, seed);
    }
    #[cfg(feature = "growth3d")]
    {
        runner.target_num_sensory = runner.target_num_sensory.max(config.num_sensory_neurons);
        runner.target_num_output = runner.target_num_output.max(config.num_output_neurons);
    }
    if previous_sensory != runner.net.num_sensory_neurons
        || previous_output != runner.net.num_output_neurons
    {
        nm_log!(
            "[info] Restored configured I/O dimensions for network {}: sensory {}->{}, output {}->{}",
            network_id,
            previous_sensory,
            runner.net.num_sensory_neurons,
            previous_output,
            runner.net.num_output_neurons
        );
    }
}

fn configured_io_resize_seed(network_id: &str, population: &str, width: usize) -> u64 {
    // Resizing a config-only load must give every worker the same initial I/O
    // connections. Keep this independent of process-local RNG state.
    let seed_input = format!("aarnn-explicit-io-v1:{network_id}:{population}:{width}");
    seed_input
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

/// Number of distributed computational layers. External sensory and motor
/// channels are handled at the hidden-layer boundary and do not become a
/// separate biological shard when the imported profile marks I/O external.
fn configured_execution_layer_count(config: &NetworkConfig) -> u32 {
    (config
        .num_hidden_layers
        .saturating_add(usize::from(config.io_channels_are_biological))) as u32
}

fn total_neurons_from_distribution(distribution: &HashMap<String, LayerRange>) -> u64 {
    // A layer may be present on both its active owner and a warm replica.  Keep
    // the largest observed value for each layer rather than the first value we
    // happen to encounter.  HashMap iteration order is deliberately unstable,
    // and a transient zero-valued report must never make the network appear to
    // lose neurons.
    let mut layer_counts = HashMap::<u32, u64>::new();
    for range in distribution.values() {
        for (&layer, &count) in &range.layer_neuron_counts {
            layer_counts
                .entry(layer)
                .and_modify(|known| *known = (*known).max(count))
                .or_insert(count);
        }
    }
    layer_counts
        .values()
        .copied()
        .fold(0u64, u64::saturating_add)
}

#[cfg(test)]
fn redundant_neurons_from_distribution(distribution: &HashMap<String, LayerRange>) -> u64 {
    let mut backup_counts = HashMap::<u32, u64>::new();
    for range in distribution.values() {
        for &layer in &range.backup_layers {
            if let Some(&count) = range.layer_neuron_counts.get(&layer) {
                backup_counts
                    .entry(layer)
                    .and_modify(|known| *known = (*known).max(count))
                    .or_insert(count);
            }
        }
    }
    backup_counts
        .values()
        .copied()
        .fold(0u64, u64::saturating_add)
}

fn merge_layer_neuron_counts(destination: &mut HashMap<u32, u64>, incoming: &HashMap<u32, u64>) {
    for (&layer, &count) in incoming {
        destination
            .entry(layer)
            .and_modify(|known| *known = (*known).max(count))
            .or_insert(count);
    }
}

fn known_layer_neuron_counts(
    distribution: &HashMap<String, LayerRange>,
    runtime_metrics: Option<&HashMap<String, NetworkResources>>,
) -> HashMap<u32, u64> {
    let mut counts = HashMap::new();
    for range in distribution.values() {
        merge_layer_neuron_counts(&mut counts, &range.layer_neuron_counts);
    }
    if let Some(runtime_metrics) = runtime_metrics {
        for resources in runtime_metrics.values() {
            merge_layer_neuron_counts(&mut counts, &resources.layer_neuron_counts);
        }
    }
    counts
}

fn counts_for_layers(layers: &[u32], known: &HashMap<u32, u64>) -> HashMap<u32, u64> {
    layers
        .iter()
        .filter_map(|layer| known.get(layer).copied().map(|count| (*layer, count)))
        .collect()
}

/// Derive the authoritative layer dimensions available in a startup payload.
///
/// This is used only to seed placement telemetry before a worker has returned
/// its first heartbeat. It intentionally excludes the sensory input layer,
/// which is not an assigned distributed shard, and returns an empty map when
/// the payload does not contain enough validated topology information.
pub(crate) fn configured_layer_neuron_counts(payload: &str) -> HashMap<u32, u64> {
    if payload.trim().is_empty() {
        return HashMap::new();
    }

    if let Ok(snapshot) = crate::runner::decode_snapshot_metadata_with_profile_backfill(payload) {
        return configured_layer_neuron_counts_from_metadata(&snapshot);
    }

    serde_json::from_str::<NetworkConfig>(payload)
        .map(|config| configured_layer_neuron_counts_from_config(&config))
        .unwrap_or_default()
}

fn configured_layer_neuron_counts_from_config(config: &NetworkConfig) -> HashMap<u32, u64> {
    let mut counts = HashMap::new();
    for layer in 0..config.num_hidden_layers {
        counts.insert(layer as u32, config.num_hidden_per_layer_initial as u64);
    }
    if config.io_channels_are_biological {
        counts.insert(
            config.num_hidden_layers as u32,
            config.num_output_neurons as u64,
        );
    }
    counts
}

fn configured_layer_neuron_counts_from_metadata(
    snapshot: &crate::runner::SnapshotMetadata,
) -> HashMap<u32, u64> {
    let hidden_layers = snapshot.hidden_weight_shapes.len().saturating_add(1);
    let mut counts = HashMap::new();
    for layer in 0..hidden_layers {
        let size = if snapshot.hidden_weight_shapes.is_empty() {
            snapshot.input_rows
        } else if layer < snapshot.hidden_weight_shapes.len() {
            snapshot.hidden_weight_shapes[layer].1
        } else {
            snapshot.hidden_weight_shapes[layer - 1].0
        };
        counts.insert(layer as u32, size as u64);
    }
    if snapshot.net.io_channels_are_biological {
        counts.insert(hidden_layers as u32, snapshot.output_rows as u64);
    }
    counts
}

fn configured_total_neurons(payload: &str) -> u64 {
    configured_layer_neuron_counts(payload)
        .values()
        .copied()
        .fold(0u64, u64::saturating_add)
}

/// Convert the validated startup/import payload and the monotonic worker
/// counts into deterministic physical area/layer planning units. Topology and
/// morphology coordinates are persisted with snapshots when enabled; a
/// worker that has grown beyond that payload is still assigned by the stable
/// topology-block fallback until its next snapshot is published.
fn placement_units_from_payload(
    network_id: &str,
    payload: &str,
    known_counts: &HashMap<u32, u64>,
) -> Vec<crate::hierarchical_sharding::NeuralUnit> {
    #[cfg(not(feature = "growth3d"))]
    let _ = payload;
    #[cfg(feature = "growth3d")]
    use crate::hierarchical_sharding::PhysicalNeuronLocation;
    use crate::hierarchical_sharding::area_layer_units;

    let layer_counts = known_counts
        .iter()
        .map(|(&layer, &count)| (layer, count.max(1)))
        .collect::<BTreeMap<_, _>>();
    #[cfg(feature = "growth3d")]
    let mut locations = Vec::new();
    #[cfg(not(feature = "growth3d"))]
    let locations = Vec::new();

    #[cfg(feature = "growth3d")]
    if let Ok(snapshot) = crate::runner::decode_snapshot_with_profile_backfill(payload) {
        if let Some(topology) = snapshot.topo.as_ref() {
            for (layer, nodes) in topology.layers.iter().enumerate() {
                for (index, node) in nodes.iter().enumerate() {
                    locations.push(PhysicalNeuronLocation {
                        layer: layer as u32,
                        index: index as u64,
                        x: Some(node.x),
                        y: Some(node.y),
                        z: Some(node.z),
                        region_label: node.region_name.clone(),
                    });
                }
            }
        }
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        if let Some(runtime) = snapshot.runtime_state.as_ref() {
            if let Some(morphology) = runtime.morph.as_ref() {
                for (layer, somas) in morphology.somas.iter().enumerate() {
                    for soma in somas {
                        locations.push(PhysicalNeuronLocation {
                            layer: layer as u32,
                            index: soma.id as u64,
                            x: Some(soma.pos.x),
                            y: Some(soma.pos.y),
                            z: Some(soma.pos.z),
                            region_label: soma.region_name.clone(),
                        });
                    }
                }
            }
        }
    }

    area_layer_units(network_id, &layer_counts, &locations, 8)
}

/// Build bounded, deterministic placement telemetry from two immutable
/// placement projections.
///
/// The legacy layer assignment path does not yet expose a live transfer
/// acknowledgement. Consequently, `moving` means that the orchestrator has
/// queued a different owner/replica assignment, while `considering` means the
/// autonomous planner is evaluating the current assignment. The records are
/// intentionally advisory and must never be interpreted as a lease, fencing
/// token, cutover receipt or proof that a shard has become authoritative.
fn build_shard_placement_movements(
    network_id: &str,
    previous: &HashMap<String, LayerRange>,
    next: &HashMap<String, LayerRange>,
    automation_enabled: bool,
    reason: &str,
    updated_at_ms: u64,
) -> Vec<proto::ShardPlacementMovement> {
    const MAX_MOVEMENT_RECORDS: usize = 128;

    fn owners_by_layer(
        distribution: &HashMap<String, LayerRange>,
        backup: bool,
    ) -> BTreeMap<u32, Vec<String>> {
        let mut owners = BTreeMap::<u32, Vec<String>>::new();
        let mut node_ids: Vec<&String> = distribution.keys().collect();
        node_ids.sort();
        for node_id in node_ids {
            let Some(range) = distribution.get(node_id) else {
                continue;
            };
            let layers = if backup {
                &range.backup_layers
            } else {
                &range.layers
            };
            for layer in layers {
                owners.entry(*layer).or_default().push(node_id.clone());
            }
        }
        owners
    }

    let old_active = owners_by_layer(previous, false);
    let new_active = owners_by_layer(next, false);
    let old_backup = owners_by_layer(previous, true);
    let new_backup = owners_by_layer(next, true);
    let mut records = Vec::new();

    for (role, old, new) in [
        ("active", &old_active, &new_active),
        ("backup", &old_backup, &new_backup),
    ] {
        let mut layers = BTreeMap::<u32, ()>::new();
        old.keys().chain(new.keys()).for_each(|layer| {
            layers.insert(*layer, ());
        });

        for layer in layers.keys().copied() {
            let old_owners = old.get(&layer).cloned().unwrap_or_default();
            let new_owners = new.get(&layer).cloned().unwrap_or_default();
            let width = old_owners.len().max(new_owners.len());
            for replica in 0..width {
                let source = old_owners
                    .get(replica)
                    .cloned()
                    .unwrap_or_else(|| "unassigned".to_string());
                let destination = new_owners
                    .get(replica)
                    .cloned()
                    .unwrap_or_else(|| "unassigned".to_string());
                let changed = source != destination;
                if !changed && !automation_enabled {
                    continue;
                }
                if !changed && (source == "unassigned" || destination == "unassigned") {
                    continue;
                }

                let phase = if changed { "moving" } else { "considering" };
                let reported_destination = if changed {
                    destination.clone()
                } else {
                    String::new()
                };
                let movement_reason = if reason.trim().is_empty() {
                    if changed {
                        "placement assignment changed"
                    } else {
                        "autonomous placement review"
                    }
                } else {
                    reason
                };
                records.push(proto::ShardPlacementMovement {
                    shard_id: format!(
                        "{}:{}:layer-{}:replica-{}",
                        network_id, role, layer, replica
                    ),
                    source_node: source,
                    destination_node: reported_destination,
                    role: role.to_string(),
                    phase: phase.to_string(),
                    progress_milli: 0,
                    reason: movement_reason.to_string(),
                    updated_at_ms,
                });
                if records.len() >= MAX_MOVEMENT_RECORDS {
                    return records;
                }
            }
        }
    }
    records
}

/// Project the currently published compatibility distribution into the
/// additive area -> layer -> sub-shard telemetry contract. The legacy runner
/// still owns execution, so this source is labelled explicitly; it must not
/// be mistaken for a shard lease or a hierarchical cutover acknowledgement.
pub(crate) fn hierarchical_placement_from_distribution(
    network_id: &str,
    distribution: &HashMap<String, LayerRange>,
) -> Vec<proto::HierarchicalPlacementShard> {
    let mut placements = Vec::new();
    for (role, backup) in [("active", false), ("backup", true)] {
        let parent_shard_id = format!("{network_id}:area-0:{role}");
        let mut layers = BTreeMap::<u32, proto::HierarchicalPlacementLayer>::new();
        let mut sub_shards = Vec::new();
        let mut node_ids: Vec<&String> = distribution.keys().collect();
        node_ids.sort();
        for node_id in node_ids {
            let Some(range) = distribution.get(node_id) else {
                continue;
            };
            let selected_layers = if backup {
                &range.backup_layers
            } else {
                &range.layers
            };
            for layer in selected_layers {
                let neuron_count = range
                    .layer_neuron_counts
                    .get(layer)
                    .copied()
                    .unwrap_or_default();
                let sub_shard_id = format!("{parent_shard_id}:layer-{layer}:node-{node_id}");
                layers
                    .entry(*layer)
                    .or_insert_with(|| proto::HierarchicalPlacementLayer {
                        layer: *layer,
                        neuron_count,
                        sub_shard_ids: Vec::new(),
                    })
                    .sub_shard_ids
                    .push(sub_shard_id.clone());
                if let Some(layer_record) = layers.get_mut(layer) {
                    layer_record.neuron_count = layer_record.neuron_count.max(neuron_count);
                }
                sub_shards.push(proto::HierarchicalPlacementSubShard {
                    sub_shard_id,
                    parent_shard_id: parent_shard_id.clone(),
                    layer: *layer,
                    active_node: node_id.clone(),
                    neuron_count,
                    // The compatibility distribution has no measured work or
                    // state byte counters. Keep those values zero rather than
                    // inventing a capacity measurement for the UI.
                    work_units: 0,
                    state_bytes: 0,
                    latency_to_group_anchor_us: 0,
                    role: role.to_string(),
                });
            }
        }
        if sub_shards.is_empty() {
            continue;
        }
        let total_work_units = sub_shards
            .iter()
            .map(|sub_shard| sub_shard.neuron_count)
            .sum();
        placements.push(proto::HierarchicalPlacementShard {
            shard_id: parent_shard_id,
            network_id: network_id.to_owned(),
            group_id: network_id.to_owned(),
            area_id: 0,
            area_label: "legacy:layer-projection".to_owned(),
            active_node: sub_shards
                .first()
                .map(|sub_shard| sub_shard.active_node.clone())
                .unwrap_or_default(),
            role: role.to_string(),
            total_work_units,
            total_state_bytes: 0,
            latency_to_group_anchor_us: 0,
            layers: layers.into_values().collect(),
            sub_shards,
            source: "legacy-layer-projection".to_owned(),
        });
    }
    placements
}

/// Convert a measured hierarchical planner result into status telemetry. The
/// conversion stays in the distributed adapter so the planner remains
/// independent of protobuf, transport and UI concerns.
pub(crate) fn hierarchical_placement_from_plan(
    plan: &crate::hierarchical_sharding::HierarchicalShardPlan,
) -> Vec<proto::HierarchicalPlacementShard> {
    plan.shards
        .iter()
        .map(|shard| {
            let layers = shard
                .layers
                .iter()
                .map(|layer| proto::HierarchicalPlacementLayer {
                    layer: layer.layer,
                    neuron_count: layer
                        .sub_shards
                        .iter()
                        .map(|sub_shard| sub_shard.work_units)
                        .sum(),
                    sub_shard_ids: layer
                        .sub_shards
                        .iter()
                        .map(|sub_shard| sub_shard.sub_shard_id.raw().to_string())
                        .collect(),
                })
                .collect();
            let sub_shards = shard
                .layers
                .iter()
                .flat_map(|layer| layer.sub_shards.iter())
                .map(|sub_shard| proto::HierarchicalPlacementSubShard {
                    sub_shard_id: sub_shard.sub_shard_id.raw().to_string(),
                    parent_shard_id: sub_shard.parent_shard_id.raw().to_string(),
                    layer: sub_shard.layer,
                    active_node: sub_shard.active_node.clone(),
                    neuron_count: sub_shard.work_units,
                    work_units: sub_shard.work_units,
                    state_bytes: sub_shard.state_bytes,
                    latency_to_group_anchor_us: sub_shard.latency_to_group_anchor_us,
                    role: "active".to_owned(),
                })
                .collect::<Vec<_>>();
            proto::HierarchicalPlacementShard {
                shard_id: shard.shard_id.raw().to_string(),
                network_id: shard.network_id.clone(),
                group_id: shard.group_id.clone(),
                area_id: shard.area_id,
                area_label: shard.area_label.clone(),
                active_node: sub_shards
                    .first()
                    .map(|sub_shard| sub_shard.active_node.clone())
                    .unwrap_or_default(),
                role: "active".to_owned(),
                total_work_units: shard.total_work_units,
                total_state_bytes: shard.total_state_bytes,
                latency_to_group_anchor_us: sub_shards
                    .iter()
                    .map(|sub_shard| sub_shard.latency_to_group_anchor_us)
                    .min()
                    .unwrap_or_default(),
                layers,
                sub_shards,
                source: "planner".to_owned(),
            }
        })
        .collect()
}

/// Project a planner result onto the layer-sized ownership boundary accepted
/// by the compatibility worker. The planner may split one biological layer
/// into several physical area sub-shards, but the legacy LoadNetwork command
/// can only make the complete layer active on one node. Keep the area/layer
/// hierarchy visible while moving each planner sub-shard to that executable
/// layer owner and materialising a warm backup copy at the selected backup
/// owner.
pub(crate) fn hierarchical_placement_from_plan_with_layer_assignments(
    plan: &crate::hierarchical_sharding::HierarchicalShardPlan,
    active_layer_hosts: &BTreeMap<u32, String>,
    backup_layer_hosts: &BTreeMap<u32, String>,
) -> Vec<proto::HierarchicalPlacementShard> {
    let mut placements = Vec::new();
    for shard in &plan.shards {
        let mut active_layers = BTreeMap::<u32, proto::HierarchicalPlacementLayer>::new();
        let mut active_sub_shards = Vec::new();
        let mut backups_by_host =
            BTreeMap::<String, Vec<proto::HierarchicalPlacementSubShard>>::new();

        for layer in &shard.layers {
            for sub_shard in &layer.sub_shards {
                let active_node = active_layer_hosts
                    .get(&sub_shard.layer)
                    .cloned()
                    .unwrap_or_else(|| sub_shard.active_node.clone());
                let sub_shard_id = sub_shard.sub_shard_id.raw().to_string();
                active_layers
                    .entry(sub_shard.layer)
                    .or_insert_with(|| proto::HierarchicalPlacementLayer {
                        layer: sub_shard.layer,
                        neuron_count: 0,
                        sub_shard_ids: Vec::new(),
                    })
                    .sub_shard_ids
                    .push(sub_shard_id.clone());
                if let Some(layer_record) = active_layers.get_mut(&sub_shard.layer) {
                    layer_record.neuron_count = layer_record
                        .neuron_count
                        .saturating_add(sub_shard.work_units);
                }
                active_sub_shards.push(proto::HierarchicalPlacementSubShard {
                    sub_shard_id: sub_shard_id.clone(),
                    parent_shard_id: sub_shard.parent_shard_id.raw().to_string(),
                    layer: sub_shard.layer,
                    active_node: active_node.clone(),
                    neuron_count: sub_shard.work_units,
                    work_units: sub_shard.work_units,
                    state_bytes: sub_shard.state_bytes,
                    latency_to_group_anchor_us: sub_shard.latency_to_group_anchor_us,
                    role: "active".to_owned(),
                });

                if let Some(backup_node) = backup_layer_hosts.get(&sub_shard.layer) {
                    let backup_parent_id =
                        format!("{}:backup:node-{}", shard.shard_id.raw(), backup_node);
                    let backup_sub_shard_id = format!("{}:sub-{}", backup_parent_id, sub_shard_id);
                    backups_by_host
                        .entry(backup_node.clone())
                        .or_default()
                        .push(proto::HierarchicalPlacementSubShard {
                            sub_shard_id: backup_sub_shard_id,
                            parent_shard_id: backup_parent_id,
                            layer: sub_shard.layer,
                            active_node: backup_node.clone(),
                            neuron_count: sub_shard.work_units,
                            work_units: sub_shard.work_units,
                            state_bytes: sub_shard.state_bytes,
                            latency_to_group_anchor_us: sub_shard.latency_to_group_anchor_us,
                            role: "backup".to_owned(),
                        });
                }
            }
        }

        let active_total_work_units = active_sub_shards
            .iter()
            .map(|sub_shard| sub_shard.work_units)
            .sum();
        placements.push(proto::HierarchicalPlacementShard {
            shard_id: shard.shard_id.raw().to_string(),
            network_id: shard.network_id.clone(),
            group_id: shard.group_id.clone(),
            area_id: shard.area_id,
            area_label: shard.area_label.clone(),
            active_node: active_sub_shards
                .first()
                .map(|sub_shard| sub_shard.active_node.clone())
                .unwrap_or_default(),
            role: "active".to_owned(),
            total_work_units: active_total_work_units,
            total_state_bytes: active_sub_shards
                .iter()
                .map(|sub_shard| sub_shard.state_bytes)
                .sum(),
            latency_to_group_anchor_us: active_sub_shards
                .iter()
                .map(|sub_shard| sub_shard.latency_to_group_anchor_us)
                .min()
                .unwrap_or_default(),
            layers: active_layers.into_values().collect(),
            sub_shards: active_sub_shards,
            source: "planner".to_owned(),
        });

        for (backup_node, sub_shards) in backups_by_host {
            let parent_shard_id = format!("{}:backup:node-{}", shard.shard_id.raw(), backup_node);
            let mut layers = BTreeMap::<u32, proto::HierarchicalPlacementLayer>::new();
            for sub_shard in &sub_shards {
                layers
                    .entry(sub_shard.layer)
                    .or_insert_with(|| proto::HierarchicalPlacementLayer {
                        layer: sub_shard.layer,
                        neuron_count: 0,
                        sub_shard_ids: Vec::new(),
                    })
                    .sub_shard_ids
                    .push(sub_shard.sub_shard_id.clone());
                if let Some(layer_record) = layers.get_mut(&sub_shard.layer) {
                    layer_record.neuron_count = layer_record
                        .neuron_count
                        .saturating_add(sub_shard.work_units);
                }
            }
            placements.push(proto::HierarchicalPlacementShard {
                shard_id: parent_shard_id,
                network_id: shard.network_id.clone(),
                group_id: shard.group_id.clone(),
                area_id: shard.area_id,
                area_label: shard.area_label.clone(),
                active_node: backup_node,
                role: "backup".to_owned(),
                total_work_units: sub_shards
                    .iter()
                    .map(|sub_shard| sub_shard.work_units)
                    .sum(),
                total_state_bytes: sub_shards
                    .iter()
                    .map(|sub_shard| sub_shard.state_bytes)
                    .sum(),
                latency_to_group_anchor_us: sub_shards
                    .iter()
                    .map(|sub_shard| sub_shard.latency_to_group_anchor_us)
                    .min()
                    .unwrap_or_default(),
                layers: layers.into_values().collect(),
                sub_shards,
                source: "planner".to_owned(),
            });
        }
    }
    placements
}

fn snapshot_with_network_config(snapshot_payload: &str, net_cfg: &NetworkConfig) -> Option<String> {
    let mut snapshot =
        crate::runner::decode_snapshot_with_profile_backfill(snapshot_payload).ok()?;
    snapshot.net = net_cfg.clone();
    serde_json::to_string(&snapshot).ok()
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ManagedChannelState {
    remote_spikes_fwd: std::collections::BTreeMap<u32, Vec<i8>>,
    remote_spikes_bwd: std::collections::BTreeMap<u32, Vec<i8>>,
    remote_spike_steps_fwd: std::collections::BTreeMap<u32, i64>,
    remote_spike_steps_bwd: std::collections::BTreeMap<u32, i64>,
    remote_membrane_v: std::collections::BTreeMap<u32, Vec<f64>>,
    external_sensory_spikes: Option<Vec<i8>>,
}

/// Versioned payload carried by an authoritative causal envelope for a
/// cross-process layer input.  Network identity is repeated in the payload so
/// a receiver cannot route a valid envelope to a different local network.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CausalSpikeIngress {
    schema_version: u32,
    network_id: String,
    layer_index: u32,
    step_index: i64,
    is_backward: bool,
    spike_indices: Vec<u32>,
    aer_payload: Vec<u8>,
    aer_base: u32,
    /// Graded-layer membrane voltages (`SpikeBatch::membrane_v`).
    #[serde(default)]
    membrane_v: Vec<u8>,
}

#[cfg(feature = "replicated_durability")]
const CAUSAL_INGRESS_SCHEMA_VERSION: u32 = 1;
#[cfg(feature = "replicated_durability")]
const MAX_CAUSAL_INGRESS_SPIKES: usize = 16 * 1024 * 1024;
// Keep the realtime spike-ingress payload bound independent from the larger
// durable network checkpoint limit.
#[cfg(feature = "replicated_durability")]
const MAX_CAUSAL_INGRESS_BYTES: usize = 64 * 1024 * 1024;

fn capture_channel_state(net: &ManagedNetwork) -> ManagedChannelState {
    capture_channel_state_excluding(net, None)
}

fn capture_channel_state_excluding(
    net: &ManagedNetwork,
    consumed_sensory: Option<&ExternalSensoryFrameIdentity>,
) -> ManagedChannelState {
    let queued_sensory = lock_external_sensory_ingress(&net.external_sensory_ingress)
        .committed
        .as_ref()
        .filter(|frame| Some(&frame.identity) != consumed_sensory)
        .map(|frame| frame.spikes.clone());
    ManagedChannelState {
        remote_spikes_fwd: net
            .remote_spikes_fwd
            .iter()
            .map(|(key, value)| (*key, value.clone()))
            .collect(),
        remote_spikes_bwd: net
            .remote_spikes_bwd
            .iter()
            .map(|(key, value)| (*key, value.clone()))
            .collect(),
        remote_spike_steps_fwd: net
            .remote_spike_steps_fwd
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect(),
        remote_spike_steps_bwd: net
            .remote_spike_steps_bwd
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect(),
        remote_membrane_v: net
            .remote_membrane_v
            .iter()
            .map(|(key, value)| (*key, value.clone()))
            .collect(),
        external_sensory_spikes: net.external_sensory_spikes.clone().or(queued_sensory),
    }
}

/// Channel state for a snapshot export: the network's own channels plus the
/// input staged in its ingress mailbox since the last step, which the next
/// step would apply. A durable step commits only the network's own channels
/// ([`capture_channel_state_excluding`]): input staged while it ran belongs
/// to the next step, and committing it would restore it into the channels
/// after every following step.
fn capture_channel_state_with_staged_ingress(net: &ManagedNetwork) -> ManagedChannelState {
    let mut state = capture_channel_state(net);
    let (staged_legacy_sensory, staged_batches) = {
        let ingress = lock_external_sensory_ingress(&net.external_sensory_ingress);
        (
            ingress.legacy_spikes.clone(),
            ingress.remote_layers.cloned_in_arrival_order(),
        )
    };
    if state.external_sensory_spikes.is_none() {
        state.external_sensory_spikes = staged_legacy_sensory;
    }
    for batch in &staged_batches {
        if let Some(layer_size) =
            remote_layer_admission_size(&net.runner, &net.redundant_layers, batch)
        {
            admit_remote_layer_batch(&mut state, layer_size, batch);
        }
    }
    state
}

impl RemoteLayerChannels for ManagedChannelState {
    fn last_remote_step(&self, is_backward: bool, layer: u32) -> Option<i64> {
        let steps = if is_backward {
            &self.remote_spike_steps_bwd
        } else {
            &self.remote_spike_steps_fwd
        };
        steps.get(&layer).copied()
    }

    fn record_remote_layer(
        &mut self,
        is_backward: bool,
        layer: u32,
        step: i64,
        spikes: Vec<i8>,
        membrane_v: Option<Vec<f64>>,
    ) {
        let (steps, layers) = if is_backward {
            (
                &mut self.remote_spike_steps_bwd,
                &mut self.remote_spikes_bwd,
            )
        } else {
            (
                &mut self.remote_spike_steps_fwd,
                &mut self.remote_spikes_fwd,
            )
        };
        steps.insert(layer, step);
        layers.insert(layer, spikes);
        match membrane_v {
            Some(v) => {
                self.remote_membrane_v.insert(layer, v);
            }
            None => {
                self.remote_membrane_v.remove(&layer);
            }
        }
    }
}

impl RemoteLayerChannels for ManagedNetwork {
    fn last_remote_step(&self, is_backward: bool, layer: u32) -> Option<i64> {
        let steps = if is_backward {
            &self.remote_spike_steps_bwd
        } else {
            &self.remote_spike_steps_fwd
        };
        steps.get(&layer).copied()
    }

    fn record_remote_layer(
        &mut self,
        is_backward: bool,
        layer: u32,
        step: i64,
        spikes: Vec<i8>,
        membrane_v: Option<Vec<f64>>,
    ) {
        let (steps, layers) = if is_backward {
            (
                &mut self.remote_spike_steps_bwd,
                &mut self.remote_spikes_bwd,
            )
        } else {
            (
                &mut self.remote_spike_steps_fwd,
                &mut self.remote_spikes_fwd,
            )
        };
        steps.insert(layer, step);
        layers.insert(layer, spikes);
        match membrane_v {
            Some(v) => {
                self.remote_membrane_v.insert(layer, v);
            }
            None => {
                self.remote_membrane_v.remove(&layer);
            }
        }
    }
}

#[cfg(any(feature = "superdense_executor", feature = "replicated_durability"))]
fn restore_channel_state(net: &mut ManagedNetwork, state: ManagedChannelState) {
    net.remote_spikes_fwd = state.remote_spikes_fwd.into_iter().collect();
    net.remote_spikes_bwd = state.remote_spikes_bwd.into_iter().collect();
    net.remote_spike_steps_fwd = state.remote_spike_steps_fwd.into_iter().collect();
    net.remote_spike_steps_bwd = state.remote_spike_steps_bwd.into_iter().collect();
    net.remote_membrane_v = state.remote_membrane_v.into_iter().collect();
    net.external_sensory_spikes = state.external_sensory_spikes;
}

fn local_channel_state_json(net: &ManagedNetwork) -> Result<String, String> {
    serde_json::to_string(&capture_channel_state_with_staged_ingress(net))
        .map_err(|error| error.to_string())
}

fn local_channel_state_json_after_sensory_step(
    net: &ManagedNetwork,
    consumed_sensory: Option<&ExternalSensoryFrameIdentity>,
) -> Result<String, String> {
    serde_json::to_string(&capture_channel_state_excluding(net, consumed_sensory))
        .map_err(|error| error.to_string())
}

/// Shard state captured under the network lock, serialised after it is
/// released (`CapturedShardSnapshot::into_json`).
struct CapturedShardSnapshot {
    snapshot: CapturedSnapshotBody,
    channel_state_json: String,
}

enum CapturedSnapshotBody {
    /// Copy of the live runner state; serialising a large network takes
    /// far longer than copying it.
    Runner(Box<crate::runner::Snapshot>),
    /// Already-serialised authoritative bytes from a durable owner.
    #[cfg(feature = "replicated_durability")]
    Durable(String),
}

/// Copy the shard state. Only this part needs the network lock: a FAFB-sized
/// export took ~150 s under the read lock, during which every simulation
/// step, load and Start command on the network waited (29 Nov 2026).
fn capture_local_shard_snapshot(net: &ManagedNetwork) -> Result<CapturedShardSnapshot, String> {
    #[cfg(feature = "replicated_durability")]
    if let Some(owner) = net.durable_owner.as_ref() {
        let state = owner
            .authoritative_state()
            .map_err(|error| error.to_string())?;
        let snapshot = String::from_utf8(state.biological_state.clone())
            .map_err(|error| format!("durable biological snapshot is not UTF-8: {error}"))?;
        let channel_state_json = String::from_utf8(state.channel_state.clone())
            .map_err(|error| format!("durable channel state is not UTF-8: {error}"))?;
        return Ok(CapturedShardSnapshot {
            snapshot: CapturedSnapshotBody::Durable(snapshot),
            channel_state_json,
        });
    }
    Ok(CapturedShardSnapshot {
        snapshot: CapturedSnapshotBody::Runner(Box::new(net.runner.snapshot())),
        channel_state_json: local_channel_state_json(net)?,
    })
}

impl CapturedShardSnapshot {
    /// `(snapshot_json, channel_state_json, step, sim_time_ms_bits)`, exactly
    /// as `Runner::export_network_json` would have produced them.
    fn into_json(self) -> Result<(String, String, u64, u64), String> {
        let snapshot_json = match self.snapshot {
            CapturedSnapshotBody::Runner(snapshot) => {
                serde_json::to_string_pretty(&*snapshot).map_err(|error| error.to_string())?
            }
            #[cfg(feature = "replicated_durability")]
            CapturedSnapshotBody::Durable(snapshot) => snapshot,
        };
        // The step and time come from the serialised bytes (for a durable
        // owner they can trail the runner). The metadata pass reads them
        // without decoding the weights a second time; the previous full
        // decode cost another complete copy of the checkpoint per export.
        let metadata = crate::runner::decode_snapshot_metadata_from_slice(snapshot_json.as_bytes())
            .map_err(|error| error.to_string())?;
        Ok((
            snapshot_json,
            self.channel_state_json,
            metadata.t as u64,
            metadata.t_ms.to_bits(),
        ))
    }
}

fn local_shard_snapshot(net: &ManagedNetwork) -> Result<(String, String, u64, u64), String> {
    capture_local_shard_snapshot(net)?.into_json()
}

/// Return the complete sealed shard boundary for a durable managed network.
/// Compatibility runner networks intentionally return an empty value so a
/// caller cannot accidentally label a projection as a recoverable shard
/// state.  Cluster snapshot assembly validates and digests a non-empty value
/// as `authoritative_shard::ShardState`.
fn local_authoritative_state_json(_net: &ManagedNetwork) -> Result<String, String> {
    #[cfg(feature = "replicated_durability")]
    if let Some(owner) = _net.durable_owner.as_ref() {
        let state = owner
            .authoritative_state()
            .map_err(|error| error.to_string())?;
        return serde_json::to_string(&state).map_err(|error| error.to_string());
    }
    Ok(String::new())
}

fn local_cut_evidence(
    network_id: &str,
    node_id: &str,
    epoch: u64,
    snapshot_json: &str,
    channel_state_json: &str,
) -> Result<(ParticipantReport, ChannelMarker), String> {
    if epoch == 0 {
        return Err("consistent-cut epoch must be non-zero".to_owned());
    }
    let snapshot = crate::runner::decode_snapshot_with_profile_backfill(snapshot_json)
        .map_err(|error| format!("invalid captured shard snapshot: {error}"))?;
    let channel_state: ManagedChannelState = serde_json::from_str(channel_state_json)
        .map_err(|error| format!("invalid captured channel state: {error}"))?;
    let queued_min = channel_state
        .remote_spike_steps_fwd
        .values()
        .chain(channel_state.remote_spike_steps_bwd.values())
        .filter_map(|step| u64::try_from(*step).ok())
        .min()
        .map(|tick| LogicalTag::new(tick, 0));
    let local_frontier = LogicalTag::new(
        u64::try_from(snapshot.t).map_err(|_| "captured shard tick exceeds u64".to_owned())?,
        0,
    );
    let participant = ParticipantReport {
        participant: node_id.to_owned(),
        local_frontier,
        queued_min,
        in_flight_min: None,
        // The runner has no biological activity epoch of its own yet; the
        // non-zero monotonic step-derived epoch still makes stale reports
        // distinguishable within a cut protocol.
        activity_epoch: local_frontier.tick.saturating_add(1),
    };
    let marker = ChannelMarker::new(
        format!("{network_id}/{node_id}"),
        epoch,
        queued_min,
        channel_state_json.as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    Ok((participant, marker))
}

#[derive(Clone, Debug)]
struct LiveSnapshotSource {
    network_id: String,
    primary_node_id: Option<String>,
    peer_addr: Option<String>,
    local: bool,
}

fn connect_addr_for_node(state: &NodeState, node_id: &str) -> Option<String> {
    if let Some(addr) = state.peers.get(node_id) {
        return Some(addr.clone());
    }
    let advertised = state.nodes.get(node_id)?.address.trim();
    if advertised.is_empty() {
        return None;
    }
    if advertised.starts_with("http://") || advertised.starts_with("https://") {
        Some(advertised.to_string())
    } else {
        Some(format!("http://{}", advertised))
    }
}

fn live_snapshot_source_for(
    state: &NodeState,
    network_id: &str,
    distribution: &HashMap<String, LayerRange>,
) -> Option<LiveSnapshotSource> {
    let hosted_locally = state.networks.contains_key(network_id);
    let primary_node_id = primary_node_for_distribution(distribution)
        .or_else(|| hosted_locally.then(|| state.node_id.clone()));

    let local = primary_node_id
        .as_deref()
        .map(|node_id| node_id == state.node_id && hosted_locally)
        .unwrap_or(hosted_locally);
    let peer_addr = primary_node_id.as_ref().and_then(|node_id| {
        if node_id == &state.node_id {
            None
        } else {
            connect_addr_for_node(state, node_id)
        }
    });

    if !local && peer_addr.is_none() {
        return None;
    }

    Some(LiveSnapshotSource {
        network_id: network_id.to_string(),
        primary_node_id,
        peer_addr,
        local,
    })
}

#[derive(Clone, Debug)]
struct AutonomousTransitionPlan {
    network_id: String,
    next_deployment: DeploymentConfig,
    fallback_payload: String,
    reason: String,
    snapshot_source: Option<LiveSnapshotSource>,
}

#[derive(Clone, Debug, Default)]
struct ExternalTelemetrySnapshot {
    source: String,
    ts_ms: u64,
    cpu_usage_pct: Option<f32>,
    mem_used_pct: Option<f32>,
    net_rx_bps: Option<f64>,
    net_tx_bps: Option<f64>,
    disk_used_pct: Option<f32>,
    disk_read_bps: Option<f64>,
    disk_write_bps: Option<f64>,
    gpu_count: u32,
    gpu_util_pct: Option<f32>,
    gpu_temp_c: Option<f32>,
    gpu_power_w: Option<f32>,
    gpu_mem_used_pct: Option<f32>,
    recent_action_count: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TraceyStatusEnvelope {
    ts_ms: u64,
    continuum_telemetry: Option<TraceyContinuumTelemetry>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TraceyContinuumTelemetry {
    ts_ms: u64,
    server: TraceyContinuumServer,
    gpus: Vec<TraceyContinuumGpu>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TraceyContinuumServer {
    cpu_usage_pct: Option<f64>,
    mem_used_pct: Option<f64>,
    net_rx_bps: Option<f64>,
    net_tx_bps: Option<f64>,
    recent_action_count: usize,
    disks: Vec<TraceyContinuumDisk>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TraceyContinuumDisk {
    used_ratio: Option<f64>,
    read_bps: Option<f64>,
    write_bps: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TraceyContinuumGpu {
    util_pct: Option<f64>,
    temp_c: Option<f64>,
    power_w: Option<f64>,
    mem_used_pct: Option<f64>,
}

#[derive(Clone, Debug, Default)]
struct TraceyProbeCache {
    last_attempt: Option<std::time::Instant>,
    last_success: Option<std::time::Instant>,
    snapshot: Option<ExternalTelemetrySnapshot>,
}

#[derive(Clone)]
struct TraceyStatusProbe {
    client: reqwest::Client,
    url: String,
    cache_ttl: Duration,
    failure_backoff: Duration,
    cache: Arc<RwLock<TraceyProbeCache>>,
}

impl TraceyStatusProbe {
    fn from_env() -> Option<Self> {
        #[cfg(test)]
        if std::env::var("NM_TRACEY_STATUS_URL").is_err() {
            return None;
        }

        let url = tracey_status_url_from_env()?;
        let timeout = tracey_status_timeout();
        let client = reqwest::Client::builder()
            .connect_timeout(timeout)
            .timeout(timeout)
            .build()
            .ok()?;
        Some(Self {
            client,
            url,
            cache_ttl: tracey_status_cache_ttl(),
            failure_backoff: tracey_status_failure_backoff(),
            cache: Arc::new(RwLock::new(TraceyProbeCache::default())),
        })
    }

    async fn snapshot(&self) -> Option<ExternalTelemetrySnapshot> {
        {
            let cache = self.cache.read().await;
            if let (Some(snapshot), Some(last_success)) = (&cache.snapshot, cache.last_success) {
                if last_success.elapsed() <= self.cache_ttl {
                    return Some(snapshot.clone());
                }
            }
            if cache.snapshot.is_none()
                && cache
                    .last_attempt
                    .map(|last_attempt| last_attempt.elapsed() <= self.failure_backoff)
                    .unwrap_or(false)
            {
                return None;
            }
        }

        {
            let mut cache = self.cache.write().await;
            if let (Some(snapshot), Some(last_success)) = (&cache.snapshot, cache.last_success) {
                if last_success.elapsed() <= self.cache_ttl {
                    return Some(snapshot.clone());
                }
            }
            if cache
                .last_attempt
                .map(|last_attempt| last_attempt.elapsed() <= self.failure_backoff)
                .unwrap_or(false)
                && cache.snapshot.is_none()
            {
                return None;
            }
            cache.last_attempt = Some(std::time::Instant::now());
        }

        let stale_snapshot = self.cache.read().await.snapshot.clone();
        let response = match self.client.get(&self.url).send().await {
            Ok(response) => response,
            Err(_) => return stale_snapshot,
        };
        let envelope = match response.json::<TraceyStatusEnvelope>().await {
            Ok(envelope) => envelope,
            Err(_) => return stale_snapshot,
        };
        let Some(snapshot) = external_telemetry_from_tracey(&self.url, envelope) else {
            return stale_snapshot;
        };
        let mut cache = self.cache.write().await;
        cache.last_success = Some(std::time::Instant::now());
        cache.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }
}

fn normalize_tracey_status_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let disabled = trimmed.to_ascii_lowercase();
    if matches!(
        disabled.as_str(),
        "0" | "false" | "off" | "disable" | "disabled"
    ) {
        return None;
    }

    let mut url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    };
    if !url.trim_end_matches('/').ends_with("/status") {
        url = format!("{}/status", url.trim_end_matches('/'));
    }
    Some(url)
}

fn tracey_status_url_from_env() -> Option<String> {
    if let Ok(raw) = std::env::var("NM_TRACEY_STATUS_URL") {
        return normalize_tracey_status_url(&raw);
    }
    normalize_tracey_status_url("http://127.0.0.1:48000")
}

fn tracey_duration_env(name: &str, default_ms: u64) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(default_ms))
}

fn tracey_status_timeout() -> Duration {
    tracey_duration_env("NM_TRACEY_STATUS_TIMEOUT_MS", 80)
}

fn spike_burst_timeout() -> Duration {
    tracey_duration_env("NM_SPIKE_BURST_TIMEOUT_MS", DEFAULT_SPIKE_BURST_TIMEOUT_MS)
}

fn tracey_status_cache_ttl() -> Duration {
    tracey_duration_env("NM_TRACEY_STATUS_CACHE_TTL_MS", 1_000)
}

fn tracey_status_failure_backoff() -> Duration {
    tracey_duration_env("NM_TRACEY_STATUS_FAILURE_BACKOFF_MS", 2_000)
}

fn external_telemetry_from_tracey(
    url: &str,
    envelope: TraceyStatusEnvelope,
) -> Option<ExternalTelemetrySnapshot> {
    let continuum = envelope.continuum_telemetry?;
    let disk_used_pct = continuum
        .server
        .disks
        .iter()
        .filter_map(|disk| disk.used_ratio)
        .map(|ratio| (ratio * 100.0).clamp(0.0, 100.0) as f32)
        .max_by(f32::total_cmp);
    let disk_read_bps = continuum
        .server
        .disks
        .iter()
        .filter_map(|disk| disk.read_bps)
        .max_by(f64::total_cmp);
    let disk_write_bps = continuum
        .server
        .disks
        .iter()
        .filter_map(|disk| disk.write_bps)
        .max_by(f64::total_cmp);
    let gpu_count = continuum.gpus.len().min(u32::MAX as usize) as u32;
    let gpu_util_pct = if continuum.gpus.is_empty() {
        None
    } else {
        let mut samples = 0usize;
        let mut total = 0.0f64;
        for gpu in &continuum.gpus {
            if let Some(util_pct) = gpu.util_pct {
                total += util_pct.clamp(0.0, 100.0);
                samples += 1;
            }
        }
        (samples > 0).then_some((total / samples as f64) as f32)
    };
    let gpu_temp_c = continuum
        .gpus
        .iter()
        .filter_map(|gpu| gpu.temp_c)
        .max_by(f64::total_cmp)
        .map(|value| value as f32);
    let gpu_power_total = continuum
        .gpus
        .iter()
        .filter_map(|gpu| gpu.power_w)
        .sum::<f64>();
    let gpu_power_w = (gpu_power_total > 0.0).then_some(gpu_power_total as f32);
    let gpu_mem_used_pct = continuum
        .gpus
        .iter()
        .filter_map(|gpu| gpu.mem_used_pct)
        .max_by(f64::total_cmp)
        .map(|value| value as f32);

    Some(ExternalTelemetrySnapshot {
        source: url.to_string(),
        ts_ms: continuum.ts_ms.max(envelope.ts_ms),
        cpu_usage_pct: continuum.server.cpu_usage_pct.map(|value| value as f32),
        mem_used_pct: continuum.server.mem_used_pct.map(|value| value as f32),
        net_rx_bps: continuum.server.net_rx_bps,
        net_tx_bps: continuum.server.net_tx_bps,
        disk_used_pct,
        disk_read_bps,
        disk_write_bps,
        gpu_count,
        gpu_util_pct,
        gpu_temp_c,
        gpu_power_w,
        gpu_mem_used_pct,
        recent_action_count: continuum.server.recent_action_count.min(u32::MAX as usize) as u32,
    })
}

/// A process's cgroup memory budget as (limit, available) when it is tighter
/// than host RAM. `limit_bytes` and `headroom_bytes` are the
/// `monitor::ResourceSample` figures (min(cgroup limit, host total) and the
/// allocatable bytes under it); `None` for an uncapped process, whose host
/// figures already describe it.
fn cgroup_memory_budget(
    limit_bytes: u64,
    headroom_bytes: u64,
    host_total: u64,
) -> Option<(u64, u64)> {
    (limit_bytes > 0 && (host_total == 0 || limit_bytes < host_total))
        .then(|| (limit_bytes, headroom_bytes.min(limit_bytes)))
}

fn node_cgroup_memory_budget(resources: &Resources) -> Option<(u64, u64)> {
    cgroup_memory_budget(
        resources.memory_limit_bytes,
        resources.memory_headroom_bytes,
        resources.total_ram,
    )
}

/// (memory, available) a node may actually use: its cgroup budget when one
/// caps it below host RAM (a 12 GiB pod on a 128 GB host is OOM-killed at
/// 12 GiB, not when the host runs out), else host RAM.
fn node_usable_memory(resources: &Resources) -> (u64, u64) {
    node_cgroup_memory_budget(resources).unwrap_or((
        resources.total_ram,
        resources.available_ram.min(resources.total_ram),
    ))
}

fn resource_memory_pressure(resources: &Resources) -> f32 {
    let host = if !resources.telemetry_source.is_empty() && resources.telemetry_mem_used_pct > 0.0 {
        (resources.telemetry_mem_used_pct / 100.0).clamp(0.0, 1.0)
    } else if resources.total_ram == 0 {
        0.0
    } else {
        let used = resources.total_ram.saturating_sub(resources.available_ram);
        (used as f32 / resources.total_ram as f32).clamp(0.0, 1.0)
    };
    // A capped node is under pressure when its own budget fills, whatever
    // the host has left.
    let budget = node_cgroup_memory_budget(resources).map_or(0.0, |(limit, available)| {
        (limit.saturating_sub(available) as f32 / limit as f32).clamp(0.0, 1.0)
    });
    host.max(budget)
}

fn external_telemetry_network_pressure(snapshot: &ExternalTelemetrySnapshot) -> f32 {
    let rx = snapshot.net_rx_bps.unwrap_or_default().max(0.0);
    let tx = snapshot.net_tx_bps.unwrap_or_default().max(0.0);
    ((rx.max(tx) / 125_000_000.0) as f32).clamp(0.0, 1.0)
}

fn external_telemetry_disk_pressure(snapshot: &ExternalTelemetrySnapshot) -> f32 {
    let usage = snapshot
        .disk_used_pct
        .map(|value| (value / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let throughput = ((snapshot
        .disk_read_bps
        .unwrap_or_default()
        .max(snapshot.disk_write_bps.unwrap_or_default())
        / 200_000_000.0) as f32)
        .clamp(0.0, 1.0);
    usage.max(throughput)
}

fn external_telemetry_gpu_pressure(snapshot: &ExternalTelemetrySnapshot) -> f32 {
    let util = snapshot
        .gpu_util_pct
        .map(|value| (value / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let mem = snapshot
        .gpu_mem_used_pct
        .map(|value| (value / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let temp = snapshot
        .gpu_temp_c
        .map(|value| (value / 85.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let power = if snapshot.gpu_count > 0 {
        snapshot
            .gpu_power_w
            .map(|value| (value / (snapshot.gpu_count as f32 * 300.0)).clamp(0.0, 1.0))
            .unwrap_or(0.0)
    } else {
        0.0
    };
    util.max(mem).max(temp).max(power)
}

fn external_telemetry_pressure(snapshot: &ExternalTelemetrySnapshot) -> f32 {
    let network = external_telemetry_network_pressure(snapshot);
    let disk = external_telemetry_disk_pressure(snapshot);
    let gpu = external_telemetry_gpu_pressure(snapshot);
    let actions = (snapshot.recent_action_count as f32 / 16.0).clamp(0.0, 1.0);
    ((network * 0.20) + (disk * 0.20) + (gpu * 0.45) + (actions * 0.15)).clamp(0.0, 1.0)
}

fn resource_network_pressure(resources: &Resources) -> f32 {
    if resources.telemetry_source.is_empty() {
        return 0.0;
    }
    external_telemetry_network_pressure(&ExternalTelemetrySnapshot {
        net_rx_bps: Some(resources.telemetry_net_rx_bps),
        net_tx_bps: Some(resources.telemetry_net_tx_bps),
        ..ExternalTelemetrySnapshot::default()
    })
}

fn resource_disk_pressure(resources: &Resources) -> f32 {
    if resources.telemetry_source.is_empty() {
        return 0.0;
    }
    external_telemetry_disk_pressure(&ExternalTelemetrySnapshot {
        disk_used_pct: Some(resources.telemetry_disk_used_pct),
        disk_read_bps: Some(resources.telemetry_disk_read_bps),
        disk_write_bps: Some(resources.telemetry_disk_write_bps),
        ..ExternalTelemetrySnapshot::default()
    })
}

fn resource_gpu_pressure(resources: &Resources) -> f32 {
    if resources.telemetry_source.is_empty() {
        return 0.0;
    }
    external_telemetry_gpu_pressure(&ExternalTelemetrySnapshot {
        gpu_count: resources.num_gpus,
        gpu_util_pct: Some(resources.telemetry_gpu_util_pct),
        gpu_temp_c: Some(resources.telemetry_gpu_temp_c),
        gpu_power_w: Some(resources.telemetry_gpu_power_w),
        gpu_mem_used_pct: Some(resources.telemetry_gpu_mem_used_pct),
        ..ExternalTelemetrySnapshot::default()
    })
}

fn resource_external_pressure(resources: &Resources) -> f32 {
    if resources.telemetry_source.is_empty() {
        return 0.0;
    }
    external_telemetry_pressure(&ExternalTelemetrySnapshot {
        source: resources.telemetry_source.clone(),
        net_rx_bps: Some(resources.telemetry_net_rx_bps),
        net_tx_bps: Some(resources.telemetry_net_tx_bps),
        disk_used_pct: Some(resources.telemetry_disk_used_pct),
        disk_read_bps: Some(resources.telemetry_disk_read_bps),
        disk_write_bps: Some(resources.telemetry_disk_write_bps),
        gpu_count: resources.num_gpus,
        gpu_util_pct: Some(resources.telemetry_gpu_util_pct),
        gpu_temp_c: Some(resources.telemetry_gpu_temp_c),
        gpu_power_w: Some(resources.telemetry_gpu_power_w),
        gpu_mem_used_pct: Some(resources.telemetry_gpu_mem_used_pct),
        recent_action_count: resources.telemetry_recent_action_count,
        ..ExternalTelemetrySnapshot::default()
    })
}

fn effective_capacity_score(resources: &Resources, rebalance_target_step_ms: f32) -> f32 {
    let mut effective = resources.capacity_score.max(0.1);
    let latency_ms = resources.avg_step_time_ms.max(0.0);
    if latency_ms > 0.0 {
        let latency_scale = (rebalance_target_step_ms / latency_ms).clamp(0.25, 2.0);
        effective *= latency_scale;
    }
    let external_pressure = resource_external_pressure(resources);
    if external_pressure > 0.0 {
        effective *= (1.0 - (external_pressure * 0.55)).clamp(0.35, 1.0);
    }
    effective.max(0.05)
}

fn node_memory_pressure(resources: &Resources) -> f32 {
    resource_memory_pressure(resources)
}

#[derive(Clone, Debug, Default)]
struct DeploymentTelemetry {
    avg_step_time_ms: f32,
    max_step_time_ms: f32,
    active_nodes: usize,
    avg_cpu_utilization: f32,
    max_cpu_utilization: f32,
    avg_memory_pressure: f32,
    avg_network_pressure: f32,
    avg_disk_pressure: f32,
    avg_gpu_pressure: f32,
    shared_with_related: bool,
    related_hotspot: bool,
}

fn maybe_autonomous_transition(
    deployment: &DeploymentConfig,
    telemetry: &DeploymentTelemetry,
    available_nodes: usize,
) -> Option<(DeploymentConfig, String)> {
    if !deployment.allows_autonomous_transition() || available_nodes == 0 {
        return None;
    }

    let target_step_time_ms = deployment.transition_policy.target_step_time_ms();
    let has_related_networks = !deployment.related_network_ids.is_empty()
        || deployment.combined_group.is_some()
        || deployment.federation_group.is_some();
    let can_shard =
        deployment.transition_mode_allowed(ExecutionMode::Sharded) && available_nodes > 1;
    let can_individual = deployment.transition_mode_allowed(ExecutionMode::Individual);
    let can_combined =
        has_related_networks && deployment.transition_mode_allowed(ExecutionMode::Combined);
    let can_federated =
        has_related_networks && deployment.transition_mode_allowed(ExecutionMode::Federated);

    let hot_network = telemetry.avg_step_time_ms > target_step_time_ms
        || telemetry.max_step_time_ms > target_step_time_ms * 1.15;
    let cluster_busy = telemetry.avg_cpu_utilization > 0.80
        || telemetry.max_cpu_utilization > 0.92
        || telemetry.avg_memory_pressure > 0.82
        || telemetry.avg_network_pressure > 0.80
        || telemetry.avg_disk_pressure > 0.82
        || telemetry.avg_gpu_pressure > 0.85;
    let underutilized =
        telemetry.avg_step_time_ms > 0.0 && telemetry.avg_step_time_ms < target_step_time_ms * 0.55;
    let current_shards = telemetry
        .active_nodes
        .max(if deployment.prefers_sharding() { 2 } else { 1 })
        .min(available_nodes.max(1));

    let mut next = deployment.clone();
    let mut reasons = Vec::new();

    if (hot_network || cluster_busy) && can_shard {
        let desired_shards = current_shards.saturating_add(1).clamp(2, available_nodes);
        if !next.prefers_sharding() || next.desired_shards != desired_shards {
            next.set_mode(ExecutionMode::Individual, false);
            next.add_mode(ExecutionMode::Distributed);
            next.add_mode(ExecutionMode::Sharded);
            next.desired_shards = desired_shards;
            reasons.push(format!("scale out to {} shard targets", desired_shards));
        }
    } else if underutilized && (next.prefers_sharding() || telemetry.active_nodes > 1) {
        if current_shards > 2 {
            let desired_shards = current_shards.saturating_sub(1).clamp(2, available_nodes);
            if next.desired_shards != desired_shards {
                next.desired_shards = desired_shards;
                reasons.push(format!("scale in to {} shard targets", desired_shards));
            }
        } else if can_individual {
            if next.prefers_sharding() || !next.has_mode(ExecutionMode::Individual) {
                next.set_mode(ExecutionMode::Sharded, false);
                next.set_mode(ExecutionMode::Individual, true);
                next.desired_shards = 1;
                reasons.push("collapse to isolated single-target execution".to_string());
            }
        }
    }

    if telemetry.shared_with_related && (hot_network || cluster_busy || telemetry.related_hotspot) {
        if can_federated && !next.has_mode(ExecutionMode::Federated) {
            next.set_mode(ExecutionMode::Federated, true);
            next.set_mode(ExecutionMode::Combined, false);
            reasons.push("spread related networks across different targets".to_string());
        }
    } else if can_combined && underutilized && !cluster_busy && !telemetry.shared_with_related {
        if !next.has_mode(ExecutionMode::Combined) || next.has_mode(ExecutionMode::Federated) {
            next.set_mode(ExecutionMode::Combined, true);
            next.set_mode(ExecutionMode::Federated, false);
            reasons.push("co-locate related networks to reduce coordination latency".to_string());
        }
    }

    if !next.prefers_sharding() && can_individual && !next.constrains_to_single_target() {
        next.set_mode(ExecutionMode::Individual, true);
    }
    if next.prefers_sharding() {
        next.set_mode(ExecutionMode::Individual, false);
    }

    next.normalize();
    (next != *deployment).then(|| (next, reasons.join("; ")))
}

fn collect_autonomous_transition_plans(
    state: &NodeState,
    transition_now: std::time::Instant,
) -> Vec<AutonomousTransitionPlan> {
    let node_ids: Vec<String> = state.nodes.keys().cloned().collect();
    if node_ids.is_empty() {
        return Vec::new();
    }

    let active_network_counts: HashMap<String, usize> = state
        .nodes
        .iter()
        .map(|(node_id, status)| (node_id.clone(), status.active_networks.len()))
        .collect();
    let existing_primary_nodes: HashMap<String, String> = state
        .network_registry
        .iter()
        .filter_map(|(net_id, status)| {
            primary_node_for_distribution(&status.distribution)
                .map(|node_id| (net_id.clone(), node_id))
        })
        .collect();
    let deployment_by_network: HashMap<String, DeploymentConfig> = state
        .network_registry
        .iter()
        .filter(|(net_id, status)| {
            status.autonomous_transition_enabled && !state.stable_network_ids.contains(*net_id)
        })
        .map(|(net_id, status)| {
            let deployment =
                network_status_deployment(&state.network_snapshots, net_id, &status.config_json)
                    .unwrap_or_default();
            (net_id.clone(), deployment)
        })
        .collect();

    let mut plans = Vec::new();
    for (net_id, deployment) in &deployment_by_network {
        if !deployment.allows_autonomous_transition() {
            continue;
        }
        let cooldown_ms = deployment.transition_policy.cooldown_ms;
        if cooldown_ms > 0
            && state
                .last_deployment_transition
                .get(net_id)
                .map(|last| {
                    transition_now.duration_since(last.observed_at).as_millis()
                        < cooldown_ms as u128
                })
                .unwrap_or(false)
        {
            continue;
        }

        let Some(net_status) = state.network_registry.get(net_id) else {
            continue;
        };
        let related_ids = related_network_ids_for(net_id, deployment, &deployment_by_network);
        let primary_node = existing_primary_nodes.get(net_id);
        let shared_with_related = primary_node
            .map(|node_id| {
                related_ids
                    .iter()
                    .filter_map(|related_id| existing_primary_nodes.get(related_id))
                    .any(|other_node| other_node == node_id)
            })
            .unwrap_or(false);
        let related_hotspot = related_ids.iter().any(|related_id| {
            let Some(node_id) = existing_primary_nodes.get(related_id) else {
                return false;
            };
            let active_networks = active_network_counts.get(node_id).copied().unwrap_or(0);
            let node_resources = state
                .nodes
                .get(node_id)
                .and_then(|node| node.resources.as_ref());
            let cpu_ratio = node_resources
                .map(|resources| (resources.cpu_usage / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let memory_pressure = node_resources.map(node_memory_pressure).unwrap_or(0.0);
            let external_pressure = node_resources
                .map(resource_external_pressure)
                .unwrap_or(0.0);
            active_networks > deployment.max_concurrent_networks.max(1)
                || cpu_ratio > 0.80
                || memory_pressure > 0.82
                || external_pressure > 0.82
        });

        let mut telemetry = DeploymentTelemetry {
            active_nodes: net_status.distribution.len(),
            shared_with_related,
            related_hotspot,
            ..DeploymentTelemetry::default()
        };

        if let Some(per_node_metrics) = state.network_runtime_metrics.get(net_id) {
            telemetry.active_nodes = telemetry.active_nodes.max(per_node_metrics.len());
            let metric_count = per_node_metrics.len() as f32;
            if metric_count > 0.0 {
                telemetry.avg_step_time_ms = per_node_metrics
                    .values()
                    .map(|metrics| metrics.avg_step_time_ms.max(0.0))
                    .sum::<f32>()
                    / metric_count;
                telemetry.max_step_time_ms = per_node_metrics
                    .values()
                    .map(|metrics| metrics.avg_step_time_ms.max(0.0))
                    .fold(0.0, f32::max);
            }
        }

        let mut cpu_sum = 0.0f32;
        let mut mem_sum = 0.0f32;
        let mut net_sum = 0.0f32;
        let mut disk_sum = 0.0f32;
        let mut gpu_sum = 0.0f32;
        let mut util_samples = 0usize;
        let mut max_cpu = 0.0f32;
        let mut assignment_nodes: HashSet<String> =
            net_status.distribution.keys().cloned().collect();
        if assignment_nodes.is_empty() {
            if let Some(metric_nodes) = state.network_runtime_metrics.get(net_id) {
                assignment_nodes.extend(metric_nodes.keys().cloned());
            }
        }
        for node_id in assignment_nodes {
            if let Some(resources) = state
                .nodes
                .get(&node_id)
                .and_then(|node| node.resources.as_ref())
            {
                let cpu_ratio = (resources.cpu_usage / 100.0).clamp(0.0, 1.0);
                let memory_pressure = node_memory_pressure(resources);
                let network_pressure = resource_network_pressure(resources);
                let disk_pressure = resource_disk_pressure(resources);
                let gpu_pressure = resource_gpu_pressure(resources);
                cpu_sum += cpu_ratio;
                mem_sum += memory_pressure;
                net_sum += network_pressure;
                disk_sum += disk_pressure;
                gpu_sum += gpu_pressure;
                max_cpu = max_cpu.max(cpu_ratio);
                util_samples += 1;
            }
        }
        if util_samples > 0 {
            telemetry.avg_cpu_utilization = cpu_sum / util_samples as f32;
            telemetry.avg_memory_pressure = mem_sum / util_samples as f32;
            telemetry.avg_network_pressure = net_sum / util_samples as f32;
            telemetry.avg_disk_pressure = disk_sum / util_samples as f32;
            telemetry.avg_gpu_pressure = gpu_sum / util_samples as f32;
            telemetry.max_cpu_utilization = max_cpu;
        }

        let Some((next_deployment, reason)) =
            maybe_autonomous_transition(deployment, &telemetry, node_ids.len())
        else {
            continue;
        };

        let fallback_payload = state
            .network_snapshots
            .get(net_id)
            .filter(|payload| !payload.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| net_status.config_json.clone());

        plans.push(AutonomousTransitionPlan {
            network_id: net_id.clone(),
            next_deployment,
            fallback_payload,
            reason,
            snapshot_source: live_snapshot_source_for(state, net_id, &net_status.distribution),
        });
    }

    plans
}

fn primary_node_for_distribution(distribution: &HashMap<String, LayerRange>) -> Option<String> {
    distribution
        .iter()
        .max_by(|lhs, rhs| {
            let lhs_len = lhs.1.layers.len();
            let rhs_len = rhs.1.layers.len();
            lhs_len
                .cmp(&rhs_len)
                .then_with(|| {
                    let lhs_min = lhs.1.layers.iter().min().copied().unwrap_or(u32::MAX);
                    let rhs_min = rhs.1.layers.iter().min().copied().unwrap_or(u32::MAX);
                    rhs_min.cmp(&lhs_min)
                })
                .then_with(|| lhs.0.cmp(rhs.0))
        })
        .map(|(node_id, _)| node_id.clone())
}

fn related_network_ids_for(
    network_id: &str,
    deployment: &DeploymentConfig,
    deployments: &HashMap<String, DeploymentConfig>,
) -> Vec<String> {
    let mut related: Vec<String> = deployment.related_network_ids.clone();
    if let Some(group) = deployment.combined_group.as_deref() {
        for (other_id, other) in deployments {
            if other_id != network_id && other.combined_group.as_deref() == Some(group) {
                related.push(other_id.clone());
            }
        }
    }
    if let Some(group) = deployment.federation_group.as_deref() {
        for (other_id, other) in deployments {
            if other_id != network_id && other.federation_group.as_deref() == Some(group) {
                related.push(other_id.clone());
            }
        }
    }
    let mut seen = HashSet::new();
    related.retain(|item| seen.insert(item.clone()));
    related
}

fn choose_single_node_target(
    network_id: &str,
    candidates: &[(String, f32)],
    deployment: &DeploymentConfig,
    deployments: &HashMap<String, DeploymentConfig>,
    primary_nodes: &HashMap<String, String>,
) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }

    let related = related_network_ids_for(network_id, deployment, deployments);
    let related_nodes: HashSet<String> = related
        .iter()
        .filter_map(|related_id| primary_nodes.get(related_id).cloned())
        .collect();

    if deployment.combined_group.is_some()
        || deployment.has_mode(crate::deployment::ExecutionMode::Combined)
    {
        if let Some(best) = candidates
            .iter()
            .filter(|(node_id, _)| related_nodes.contains(node_id))
            .max_by(|lhs, rhs| lhs.1.total_cmp(&rhs.1))
        {
            return Some(best.0.clone());
        }
    }

    if deployment.federation_group.is_some()
        || deployment.has_mode(crate::deployment::ExecutionMode::Federated)
    {
        if let Some(best) = candidates
            .iter()
            .filter(|(node_id, _)| !related_nodes.contains(node_id))
            .max_by(|lhs, rhs| lhs.1.total_cmp(&rhs.1))
        {
            return Some(best.0.clone());
        }
    }

    candidates
        .iter()
        .max_by(|lhs, rhs| lhs.1.total_cmp(&rhs.1))
        .map(|(node_id, _)| node_id.clone())
}

/// Networks `node_id` reports that are placed whole on one other node (no
/// backup layers) which already reports them running: copies to unload.
fn leftover_network_copies(
    state: &NodeState,
    node_id: &str,
    reported: &HashSet<String>,
) -> Vec<String> {
    let mut copies = reported
        .iter()
        .filter(|net_id| !state.stable_network_ids.contains(*net_id))
        .filter(|net_id| {
            state.network_registry.get(*net_id).is_some_and(|status| {
                status.distribution.len() == 1
                    && status.distribution.iter().all(|(owner, range)| {
                        owner != node_id
                            && range.backup_layers.is_empty()
                            && state.nodes.get(owner).is_some_and(|node| {
                                node.active_networks.iter().any(|id| id == *net_id)
                            })
                    })
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    copies.sort();
    copies
}

/// How long a live snapshot request may take to open its stream. An
/// ordinary live snapshot must answer at once (2 s); a handoff waits for the
/// network's current step and the export of its whole state, so it gets
/// `NM_HANDOFF_SNAPSHOT_TIMEOUT_S` (default 120 s).
fn snapshot_open_timeout(pause_for_handoff: bool) -> Duration {
    if !pause_for_handoff {
        return Duration::from_secs(2);
    }
    Duration::from_secs(
        std::env::var("NM_HANDOFF_SNAPSHOT_TIMEOUT_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(120),
    )
}

fn handoff_land_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("NM_HANDOFF_LAND_TIMEOUT_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(180),
    )
}

/// Placement is frozen while the file named by `NM_PLACEMENT_FREEZE_FILE`
/// exists: no network is placed, moved or reloaded and the capacity policy
/// acts on nothing. Used to hold placement still during a measurement.
fn placement_frozen() -> bool {
    placement_frozen_by(std::env::var_os("NM_PLACEMENT_FREEZE_FILE").as_deref())
}

fn placement_frozen_by(path: Option<&std::ffi::OsStr>) -> bool {
    path.filter(|path| !path.is_empty())
        .is_some_and(|path| std::path::Path::new(path).exists())
}

/// Placement quorum (`NM_PLACEMENT_MIN_NODES`, default 1): after the
/// orchestrator starts, placement waits until this many nodes have joined,
/// for at most `NM_PLACEMENT_QUORUM_WAIT_S` (default 60 s). Without it the
/// first node to (re)join takes every network, and single-target networks
/// keep that node when the others arrive. Returns the time left to wait.
fn placement_quorum_wait(joined_nodes: usize) -> Option<Duration> {
    static FIRST_PLACEMENT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let min_nodes = std::env::var("NM_PLACEMENT_MIN_NODES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(1);
    let wait = Duration::from_secs(
        std::env::var("NM_PLACEMENT_QUORUM_WAIT_S")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(60),
    );
    let started = *FIRST_PLACEMENT.get_or_init(std::time::Instant::now);
    let remaining = quorum_wait_remaining(joined_nodes, min_nodes, wait, started.elapsed())?;
    nm_log!(
        "[placement] {} of {} nodes joined; placement waits up to {:.0} s more for the quorum",
        joined_nodes,
        min_nodes,
        remaining.as_secs_f64()
    );
    Some(remaining)
}

fn quorum_wait_remaining(
    joined_nodes: usize,
    min_nodes: usize,
    wait: Duration,
    elapsed: Duration,
) -> Option<Duration> {
    (joined_nodes < min_nodes && elapsed < wait).then(|| wait - elapsed)
}

/// Candidates for a single-target network's placement, scaled down by the
/// number of networks each node will already run. A network that is already
/// running somewhere keeps its candidates unchanged (affinity decides), so
/// only new placements are spread.
fn balance_single_target_candidates(
    candidates: &[(String, f32)],
    projected_networks: &HashMap<String, usize>,
    existing_affinity_nodes: &HashSet<String>,
) -> Vec<(String, f32)> {
    if !existing_affinity_nodes.is_empty() {
        return candidates.to_vec();
    }
    candidates
        .iter()
        .map(|(node_id, capacity)| {
            let load = projected_networks.get(node_id).copied().unwrap_or(0) as f32;
            (node_id.clone(), capacity / (1.0 + load))
        })
        .collect()
}

fn build_sharded_node_assignments(
    target_node_capacities: &[(String, f32)],
    total_layers: u32,
) -> Vec<(String, Vec<u32>, Vec<u32>)> {
    build_sharded_node_assignments_preferred(target_node_capacities, total_layers, None)
}

/// Per-node `(node, active layers, redundant layers)` assignments and the
/// hierarchical placement telemetry that produced them.
type ActiveLayerPlan = (
    Vec<(String, Vec<u32>, Vec<u32>)>,
    Vec<proto::HierarchicalPlacementShard>,
);

/// Run the hierarchical planner for the currently executable layer
/// compatibility worker. Each assigned layer is an executable physical
/// sub-shard; the worker protocol still accepts whole layer ranges, so a
/// layer is not split into multiple biological writers until the stable
/// shard executor owns that finer-grained state boundary.
fn plan_active_layer_assignments(
    network_id: &str,
    home_node: &str,
    total_layers: u32,
    payload: &str,
    known_counts: &HashMap<u32, u64>,
    target_nodes: &[(String, f32)],
    node_statuses: &HashMap<String, NodeStatus>,
    transport_stats: &HashMap<String, SpikeTransportStats>,
) -> Option<ActiveLayerPlan> {
    if total_layers == 0 || target_nodes.is_empty() {
        return None;
    }
    let units = placement_units_from_payload(network_id, payload, known_counts);
    plan_active_layer_assignments_for_units(
        network_id,
        home_node,
        total_layers,
        units,
        known_counts,
        target_nodes,
        node_statuses,
        transport_stats,
    )
}

/// [`plan_active_layer_assignments`] after the payload has been reduced to
/// area/layer planning units; split out so the placement budget can be tested
/// against a recorded production layout without decoding a snapshot.
#[allow(clippy::too_many_arguments)]
fn plan_active_layer_assignments_for_units(
    network_id: &str,
    home_node: &str,
    total_layers: u32,
    units: Vec<crate::hierarchical_sharding::NeuralUnit>,
    known_counts: &HashMap<u32, u64>,
    target_nodes: &[(String, f32)],
    node_statuses: &HashMap<String, NodeStatus>,
    transport_stats: &HashMap<String, SpikeTransportStats>,
) -> Option<ActiveLayerPlan> {
    use crate::hierarchical_sharding::{
        HierarchicalShardingRequest, HostCapacity, LatencyMatrix, NeuralNetworkInput,
        plan_hierarchical_shards,
    };

    if total_layers == 0 || target_nodes.is_empty() || units.is_empty() {
        return None;
    }
    let mut nodes = target_nodes.to_vec();
    nodes.sort_by(|left, right| left.0.cmp(&right.0));
    let home_node = nodes
        .iter()
        .find(|(node_id, _)| node_id == home_node)
        .map(|(node_id, _)| node_id.as_str())
        .unwrap_or(nodes[0].0.as_str());
    // The proportional shares below must cover every unit the planner packs,
    // so never budget for less work than the units actually carry.
    let total_work = (0..total_layers)
        .map(|layer| known_counts.get(&layer).copied().unwrap_or(1).max(1))
        .sum::<u64>()
        .max(units.iter().map(|unit| unit.work_units).sum::<u64>());
    let total_state = total_work.saturating_mul(8).max(1);
    let target_sub_shard_work_units = (total_work / (nodes.len().saturating_mul(2) as u64)).max(1);
    // Area blocks are indivisible planning units. Reserve, on each host, room
    // for one more fragment of the largest of them, so latency-first placement
    // can never strand a block: if every host refused a unit of work w, each
    // would already hold more than its proportional share, which together is
    // at least the whole network. A target-sized reserve alone was not enough
    // once a unit outgrew the target (2 Dec 2026: one cortex unit of about
    // 3,500 neurons against a target of 359), and the planner then failed on
    // every pass.
    let largest_unit_work = units.iter().map(|unit| unit.work_units).max().unwrap_or(1);
    let placement_fragment_headroom = target_sub_shard_work_units.max(largest_unit_work);
    let capacity_sum = nodes
        .iter()
        .map(|(_, capacity)| capacity.max(0.001))
        .sum::<f32>();
    let hosts = nodes
        .iter()
        .map(|(node_id, capacity)| {
            let proportional = (total_work as f32 * capacity.max(0.001) / capacity_sum)
                .ceil()
                .max(1.0) as u64;
            let memory_bytes = node_statuses
                .get(node_id)
                .and_then(|node| node.resources.as_ref())
                // The node's own headroom (cgroup-aware, monitor::ResourceSample)
                // when it reports one (a reported limit makes zero headroom a
                // real reading, not a missing one), else host available RAM;
                // the former `total_ram / 2` floor let a full host look half
                // empty.
                .map(|resources| {
                    if resources.memory_limit_bytes > 0 || resources.memory_headroom_bytes > 0 {
                        resources.memory_headroom_bytes
                    } else {
                        resources.available_ram
                    }
                })
                .unwrap_or(total_state)
                .max(total_state);
            HostCapacity {
                node_id: node_id.clone(),
                capacity_units: proportional.saturating_add(placement_fragment_headroom),
                memory_bytes,
            }
        })
        .collect::<Vec<_>>();
    let mut latency_measurements = Vec::new();
    for (node_id, _) in &nodes {
        let latency_us = if node_id == home_node {
            0
        } else if let Some(stats) = transport_stats.get(node_id) {
            [stats.mpi_ewma_us, stats.stream_ewma_us, stats.burst_ewma_us]
                .into_iter()
                .flatten()
                .filter(|sample| sample.is_finite() && *sample >= 0.0)
                .fold(None, |best: Option<f64>, sample| {
                    Some(best.map_or(sample, |current| current.min(sample)))
                })
                .map(|sample| sample.round().min(u64::MAX as f64) as u64)
                .unwrap_or_else(|| {
                    node_statuses
                        .get(node_id)
                        .and_then(|node| node.resources.as_ref())
                        .map(|resources| (resources.avg_step_time_ms.max(0.001) * 1_000.0) as u64)
                        .unwrap_or(1_000_000)
                })
        } else {
            node_statuses
                .get(node_id)
                .and_then(|node| node.resources.as_ref())
                .map(|resources| (resources.avg_step_time_ms.max(0.001) * 1_000.0) as u64)
                .unwrap_or(1_000_000)
        };
        latency_measurements.push((home_node.to_owned(), node_id.clone(), latency_us));
    }
    let latency = LatencyMatrix::new(
        nodes.iter().map(|(node_id, _)| node_id.clone()).collect(),
        latency_measurements,
    );
    let plan = match plan_hierarchical_shards(HierarchicalShardingRequest {
        networks: vec![NeuralNetworkInput {
            network_id: network_id.to_owned(),
            home_node: home_node.to_owned(),
            units,
        }],
        interactions: Vec::new(),
        hosts: hosts.clone(),
        latency: latency.clone(),
        // Area/layer units are the planner's physical slices. The compatibility
        // worker still receives one complete layer, so the layer assignment
        // below coalesces any same-layer area slices onto one selected host.
        // Stable executor workers can consume the finer sub-shards directly.
        target_sub_shard_work_units,
    }) {
        Ok(plan) => plan,
        Err(error) => {
            nm_log!(
                "[warn] hierarchical placement planner fell back for {}: {}; total_work={} target={} hosts={:?}",
                network_id,
                error,
                total_work,
                target_sub_shard_work_units,
                hosts
                    .iter()
                    .map(|host| (host.node_id.clone(), host.capacity_units, host.memory_bytes))
                    .collect::<Vec<_>>()
            );
            return None;
        }
    };
    let mut layer_hosts = BTreeMap::<u32, (u64, String)>::new();
    let mut layer_candidate_hosts = BTreeMap::<u32, BTreeSet<String>>::new();
    for shard in &plan.shards {
        for layer in &shard.layers {
            for sub_shard in &layer.sub_shards {
                layer_candidate_hosts
                    .entry(sub_shard.layer)
                    .or_default()
                    .insert(sub_shard.active_node.clone());
                let candidate = (
                    sub_shard.latency_to_group_anchor_us,
                    sub_shard.active_node.clone(),
                );
                if layer_hosts
                    .get(&sub_shard.layer)
                    .is_none_or(|current| candidate < *current)
                {
                    layer_hosts.insert(sub_shard.layer, candidate);
                }
            }
        }
    }
    let mut active_layer_hosts = layer_hosts
        .iter()
        .map(|(&layer, (_, node))| (layer, node.clone()))
        .collect::<BTreeMap<_, _>>();
    // The compatibility worker executes a complete layer at one host. When
    // the finer planner has found capacity on more than one host but its
    // latency-first layer coalescing would otherwise place every complete
    // layer on the home host, retain a second executable owner. Choose the
    // lowest-latency planner candidate that can hold the moved layer; this is
    // a bounded compatibility projection and does not change biological
    // ordering or ownership semantics.
    if nodes.len() > 1 && active_layer_hosts.values().collect::<BTreeSet<_>>().len() == 1 {
        let current_node = active_layer_hosts.values().next().cloned();
        let mut target_candidates = nodes
            .iter()
            .filter(|(node_id, _)| Some(node_id) != current_node.as_ref())
            .filter_map(|(node_id, _)| {
                latency
                    .latency(home_node, node_id)
                    .map(|measured_latency| (measured_latency, node_id.clone()))
            })
            .collect::<Vec<_>>();
        target_candidates.sort();
        for (_, target_node) in target_candidates {
            let Some(target_capacity) = hosts
                .iter()
                .find(|host| host.node_id == target_node)
                .map(|host| host.capacity_units)
            else {
                continue;
            };
            let mut layer_work = BTreeMap::<u32, u64>::new();
            for shard in &plan.shards {
                for layer in &shard.layers {
                    let work = layer
                        .sub_shards
                        .iter()
                        .map(|sub_shard| sub_shard.work_units)
                        .sum::<u64>();
                    *layer_work.entry(layer.layer).or_default() += work;
                }
            }
            let candidate_layer = layer_candidate_hosts
                .iter()
                .filter(|(layer, candidates)| {
                    candidates.contains(&target_node)
                        && active_layer_hosts.get(layer) == current_node.as_ref()
                })
                .filter_map(|(layer, _)| {
                    let work = layer_work.get(layer).copied().unwrap_or(1).max(1);
                    (work <= target_capacity).then_some((*layer, work))
                })
                .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)));
            if let Some((layer, _)) = candidate_layer {
                active_layer_hosts.insert(layer, target_node);
                break;
            }
        }
    }
    let mut active_by_node = BTreeMap::<String, Vec<u32>>::new();
    for (layer, node) in &active_layer_hosts {
        active_by_node.entry(node.clone()).or_default().push(*layer);
    }
    if active_by_node.values().map(Vec::len).sum::<usize>() != total_layers as usize {
        return None;
    }
    // Backups must mirror the layers the latency planner actually selected.
    // Re-running the old proportional layer splitter here was incorrect when
    // latency co-located every active layer on one host: it could omit a
    // layer from the backup set. Select one destination for each real active
    // range, preferring the lowest measured latency to the network home and
    // using capacity/load/node identity as deterministic tie-breaks.
    let mut backup_by_node = BTreeMap::<String, Vec<u32>>::new();
    let mut backup_load = HashMap::<String, usize>::new();
    for (source_node, active_layers) in &active_by_node {
        // Never back a range up on its own owner. Workers treat
        // `layers - redundant_layers` as their active set, so a node listed as
        // the backup of its own layers owns nothing: it runs warm, with no
        // sensory or output stage, and the network has no output at all.
        let destination = nodes
            .iter()
            .filter(|(node_id, _)| node_id != source_node)
            .filter_map(|(node_id, capacity)| {
                latency.latency(home_node, node_id).map(|measured_latency| {
                    let load = *backup_load.get(node_id).unwrap_or(&0) as u64;
                    (
                        measured_latency,
                        load,
                        std::cmp::Reverse(capacity.to_bits()),
                        node_id,
                    )
                })
            })
            .min_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| left.1.cmp(&right.1))
                    .then_with(|| left.2.cmp(&right.2))
                    .then_with(|| left.3.cmp(right.3))
            })
            .map(|(_, _, _, node_id)| node_id.clone());
        if let Some(destination) = destination {
            backup_by_node
                .entry(destination.clone())
                .or_default()
                .extend(active_layers.iter().copied());
            *backup_load.entry(destination).or_default() += active_layers.len();
        }
    }
    let mut backup_layer_hosts = BTreeMap::<u32, String>::new();
    for (backup_node, layers) in &backup_by_node {
        for layer in layers {
            backup_layer_hosts.insert(*layer, backup_node.clone());
        }
    }
    let mut assignments = Vec::new();
    // Retain a deterministic union so a host that holds only a warm backup is
    // still represented in the executable distribution.
    let mut assignment_nodes = active_by_node
        .keys()
        .chain(backup_by_node.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for node_id in assignment_nodes {
        let mut layers = active_by_node.remove(&node_id).unwrap_or_default();
        layers.sort_unstable();
        layers.dedup();
        let mut backups = backup_by_node.remove(&node_id).unwrap_or_default();
        backups.sort_unstable();
        backups.dedup();
        assignments.push((node_id, layers, backups));
    }
    assignments.sort_by(|left, right| left.0.cmp(&right.0));
    let plan_telemetry = hierarchical_placement_from_plan_with_layer_assignments(
        &plan,
        &active_layer_hosts,
        &backup_layer_hosts,
    );
    Some((assignments, plan_telemetry))
}

fn build_sharded_node_assignments_preferred(
    target_node_capacities: &[(String, f32)],
    total_layers: u32,
    preferred_node: Option<&str>,
) -> Vec<(String, Vec<u32>, Vec<u32>)> {
    if target_node_capacities.is_empty() || total_layers == 0 {
        return Vec::new();
    }

    let mut sorted_targets = target_node_capacities.to_vec();
    sorted_targets.sort_by(|lhs, rhs| {
        match (
            preferred_node == Some(lhs.0.as_str()),
            preferred_node == Some(rhs.0.as_str()),
        ) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => rhs.1.total_cmp(&lhs.1).then_with(|| lhs.0.cmp(&rhs.0)),
        }
    });

    // First give each layer exactly one active owner.  The old implementation
    // expanded every range by one layer on both sides and then marked that
    // overlap as redundant on the same node.  That was a local duplicate, not
    // a failure-tolerant backup.  Primary ranges remain contiguous, but their
    // copies are assigned to a different eligible node below.
    let primary_count = (total_layers as usize).min(sorted_targets.len());
    let primary_targets = &sorted_targets[..primary_count];
    let mut active_by_node = HashMap::<String, Vec<u32>>::new();
    let mut target_capacity_sum: f32 = primary_targets.iter().map(|(_, cap)| *cap).sum();
    if target_capacity_sum <= 0.0 {
        target_capacity_sum = primary_targets.len() as f32;
    }

    let mut current_cap_sum = 0.0f32;
    let mut start = 0u32;
    for (index, (node_id, cap)) in primary_targets.iter().enumerate() {
        current_cap_sum += cap.max(0.0);
        let remaining_nodes = (primary_count - index - 1) as u32;
        let end = if index + 1 == primary_count {
            total_layers
        } else {
            ((current_cap_sum / target_capacity_sum) * total_layers as f32)
                .round()
                .max((start + 1) as f32)
                .min((total_layers - remaining_nodes) as f32) as u32
        };
        active_by_node.insert(node_id.clone(), (start..end).collect());
        start = end;
    }

    // Place each primary range on a different node.  Minimise the projected
    // backup load relative to capacity, with deterministic capacity/node-id
    // tie-breaks.  This gives a strong node the work when it has room, while
    // never placing a backup beside its active owner if another node exists.
    let mut backup_by_node = HashMap::<String, Vec<u32>>::new();
    let mut backup_load = HashMap::<String, usize>::new();
    for (source_node, layers) in primary_targets.iter().filter_map(|(node_id, _)| {
        active_by_node
            .get(node_id)
            .filter(|layers| !layers.is_empty())
            .map(|layers| (node_id, layers))
    }) {
        let destination = sorted_targets
            .iter()
            .filter(|(node_id, _)| node_id != source_node)
            .min_by(|lhs, rhs| {
                let lhs_load = *backup_load.get(&lhs.0).unwrap_or(&0) as f32 / lhs.1.max(1.0);
                let rhs_load = *backup_load.get(&rhs.0).unwrap_or(&0) as f32 / rhs.1.max(1.0);
                lhs_load
                    .total_cmp(&rhs_load)
                    .then_with(|| rhs.1.total_cmp(&lhs.1))
                    .then_with(|| lhs.0.cmp(&rhs.0))
            })
            .map(|(node_id, _)| node_id.clone());
        if let Some(destination) = destination {
            backup_by_node
                .entry(destination.clone())
                .or_default()
                .extend(layers.iter().copied());
            *backup_load.entry(destination).or_default() += layers.len();
        }
    }

    sorted_targets
        .iter()
        .filter_map(|(node_id, _)| {
            let active = active_by_node.remove(node_id).unwrap_or_default();
            let mut backups = backup_by_node.remove(node_id).unwrap_or_default();
            backups.sort_unstable();
            backups.dedup();
            if active.is_empty() && backups.is_empty() {
                None
            } else {
                Some((node_id.clone(), active, backups))
            }
        })
        .collect()
}

/// Keep a healthy sharded assignment while workers report biological growth.
///
/// Capacity telemetry is intentionally noisy because it includes measured
/// step latency. Rebuilding a placement from that value on every heartbeat
/// causes an otherwise healthy network to oscillate between workers. A legacy
/// `UnloadNetwork` also discards the worker's in-memory growth state, so this
/// oscillation looked like a network that could never grow. Preserve the last
/// complete assignment until an assigned worker disappears or the placement
/// no longer covers every layer.
fn preserve_sharded_node_assignments(
    previous: &HashMap<String, LayerRange>,
    eligible_nodes: &HashSet<String>,
    total_layers: u32,
) -> Option<Vec<(String, Vec<u32>, Vec<u32>)>> {
    if previous.is_empty() || total_layers == 0 {
        return None;
    }

    // A complete assignment is stable during telemetry churn, but it must not
    // permanently pin a network to the workers that happened to register
    // first. When the target set grows, return None so the caller rebuilds a
    // deterministic assignment that includes the newly eligible worker. The
    // target set has already been reduced by desired_shards and placement
    // policy, so this only fires when the active policy admits an additional
    // target.
    if eligible_nodes.len() > previous.len() {
        return None;
    }

    let mut active_coverage = vec![0u8; total_layers as usize];
    let mut backup_coverage = vec![0u8; total_layers as usize];
    let mut assignments = Vec::new();
    let mut nodes: Vec<&String> = previous.keys().collect();
    nodes.sort();
    for node_id in nodes {
        if !eligible_nodes.contains(node_id) {
            return None;
        }
        let range = previous.get(node_id)?;
        let mut active = range
            .layers
            .iter()
            .copied()
            .filter(|layer| *layer < total_layers)
            .collect::<Vec<_>>();
        let mut backups = range
            .backup_layers
            .iter()
            .copied()
            .filter(|layer| *layer < total_layers)
            .collect::<Vec<_>>();
        active.sort_unstable();
        active.dedup();
        backups.sort_unstable();
        backups.dedup();
        for layer in &active {
            active_coverage[*layer as usize] = active_coverage[*layer as usize].saturating_add(1);
        }
        for layer in &backups {
            backup_coverage[*layer as usize] = backup_coverage[*layer as usize].saturating_add(1);
        }
        if active.is_empty() && backups.is_empty() {
            return None;
        }
        assignments.push((node_id.clone(), active, backups));
    }

    if active_coverage.iter().any(|count| *count != 1)
        || (eligible_nodes.len() > 1 && backup_coverage.iter().any(|count| *count == 0))
    {
        return None;
    }
    Some(assignments)
}

/// How long a newly assigned primary may take to load a network and report
/// it before placement treats it as stale. Loading the 557 MB shared-brain
/// checkpoint takes about 7 s on qc01; topology-change heartbeats from the
/// other workers re-ran placement inside that window, declared the loading
/// primary stale, unloaded it and reassigned it on the next pass (2 Dec 2026:
/// 55 load/unload cycles in 40 minutes after an orchestrator restart, with
/// two in three Gail mirror stimulations timing out).
const PRIMARY_LOAD_GRACE_DEFAULT: Duration = Duration::from_secs(60);

fn primary_load_grace() -> Duration {
    std::env::var("NM_PRIMARY_LOAD_GRACE_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(PRIMARY_LOAD_GRACE_DEFAULT)
}

/// Whether `primary` became the network's primary less than `grace` ago, so
/// a missing report means it is still loading rather than that it lost the
/// network.
fn primary_still_loading(
    assigned: Option<&(String, std::time::Instant)>,
    primary: Option<&str>,
    now: std::time::Instant,
    grace: Duration,
) -> bool {
    match (assigned, primary) {
        (Some((node_id, since)), Some(primary)) => {
            node_id == primary && now.saturating_duration_since(*since) < grace
        }
        _ => false,
    }
}

/// The node a single-target network that no node reports yet must keep: the
/// node it was given less than `grace` ago, while that node builds it. A busy
/// worker can take minutes to build a network; placing it again elsewhere in
/// the meantime starts a second copy and, pass after pass, churns placement.
/// Empty (any node) once the grace has passed or the node has gone.
fn single_target_loading_node(
    primary: Option<&str>,
    assigned: Option<&(String, std::time::Instant)>,
    node_capacity_map: &HashMap<String, f32>,
    now: std::time::Instant,
    grace: Duration,
) -> Vec<(String, f32)> {
    primary
        .filter(|primary| primary_still_loading(assigned, Some(primary), now, grace))
        .and_then(|primary| {
            node_capacity_map
                .get(primary)
                .map(|capacity| vec![(primary.to_string(), *capacity)])
        })
        .unwrap_or_default()
}

fn primary_owner_missing_from_network_affinity(
    primary_node: Option<&str>,
    active_network_nodes: &[String],
) -> bool {
    primary_node.is_some_and(|primary| {
        !active_network_nodes.is_empty()
            && !active_network_nodes
                .iter()
                .any(|node_id| node_id == primary)
    })
}

/// Return whether a heartbeat changes the layer placement shape.
///
/// A larger count for an already hosted layer is biological growth. It must
/// be merged into the authoritative placement telemetry, but it must not
/// trigger `rebalance_networks`: the legacy LoadNetwork command carries the
/// last published snapshot and would otherwise replace the worker's newer
/// in-memory topology with that older snapshot. Placement is only required
/// when the set of hosted layers changes.
fn network_resource_topology_changed(range: &LayerRange, resources: &NetworkResources) -> bool {
    // Heartbeats use a cached resource sample when the simulation owns the
    // Runner lock. An empty layer map is therefore a transient unknown, not
    // a request to erase and reload the worker's biological state.
    if resources.layer_neuron_counts.is_empty() {
        return false;
    }
    let hosted_layers = range
        .layers
        .iter()
        .chain(range.backup_layers.iter())
        .copied()
        .collect::<HashSet<_>>();
    let reported_layers = resources
        .layer_neuron_counts
        .keys()
        .copied()
        .collect::<HashSet<_>>();
    if hosted_layers != reported_layers {
        return true;
    }
    false
}

fn hosted_layers_for_assignment(active_layers: &[u32], backup_layers: &[u32]) -> Vec<u32> {
    let mut layers = active_layers.to_vec();
    layers.extend(backup_layers.iter().copied());
    layers.sort_unstable();
    layers.dedup();
    layers
}

/// Return the legacy runner range for the layers this worker actively owns.
///
/// A `LoadNetwork` command also carries warm backup layers so a worker can be
/// promoted without another model transfer. Those layers are placement data;
/// they are not biological ownership. The runner projection used by cluster
/// snapshot assembly must therefore be based on `active_layers` only.
fn layer_range_for_active_layers(active_layers: &[u32]) -> Option<std::ops::Range<usize>> {
    let min = active_layers.iter().min().copied()? as usize;
    let max = active_layers.iter().max().copied()? as usize;
    Some(min..max.saturating_add(1))
}

/// Make every policy-selected worker visible in the executable placement.
///
/// The compatibility LoadNetwork command owns complete biological layers. A
/// profile with fewer executable layers than requested workers therefore
/// cannot give every worker a distinct active layer. Keep one active owner per
/// layer, and place an additional warm copy on any selected worker that would
/// otherwise disappear from the placement. Redundant workers never become
/// active owners or emit external effects.
fn ensure_selected_targets_represented(
    assignments: &mut Vec<(String, Vec<u32>, Vec<u32>)>,
    selected_targets: &[(String, f32)],
    total_layers: u32,
) {
    if assignments.is_empty() || selected_targets.is_empty() || total_layers == 0 {
        return;
    }

    let Some((active_owner, active_layers, _)) = assignments
        .iter()
        .find(|(_, active_layers, _)| !active_layers.is_empty())
    else {
        return;
    };
    let backup_layer = active_layers
        .iter()
        .copied()
        .find(|layer| *layer < total_layers)
        .unwrap_or(0);
    let active_owner = active_owner.clone();
    let mut represented = assignments
        .iter()
        .map(|(node_id, _, _)| node_id.clone())
        .collect::<HashSet<_>>();

    for (node_id, _) in selected_targets {
        if represented.contains(node_id) {
            continue;
        }
        // The selected target is absent from the assignment, so it cannot be
        // the active owner of this layer. Add a warm copy only.
        assignments.push((node_id.clone(), Vec::new(), vec![backup_layer]));
        represented.insert(node_id.clone());
        nm_log!(
            "[info] Adding warm compatibility copy of layer {} on selected worker {} (active owner {})",
            backup_layer,
            node_id,
            active_owner
        );
    }
    assignments.sort_by(|left, right| left.0.cmp(&right.0));
}

fn reported_layers_for_resources(active_layers: &[u32], backup_layers: &[u32]) -> Vec<u32> {
    hosted_layers_for_assignment(active_layers, backup_layers)
}

fn deployment_prefers_combined(deployment: &DeploymentConfig) -> bool {
    deployment.combined_group.is_some()
        || deployment.has_mode(crate::deployment::ExecutionMode::Combined)
}

fn deployment_prefers_federated(deployment: &DeploymentConfig) -> bool {
    deployment.federation_group.is_some()
        || deployment.has_mode(crate::deployment::ExecutionMode::Federated)
}

fn should_shard_across_nodes(deployment: &DeploymentConfig) -> bool {
    if deployment.constrains_to_single_target() {
        return false;
    }
    deployment.modes.is_empty() || deployment.prefers_sharding()
}

fn limit_target_nodes_for_deployment(
    network_id: &str,
    candidates: &[(String, f32)],
    deployment: &DeploymentConfig,
    deployments: &HashMap<String, DeploymentConfig>,
    primary_nodes: &HashMap<String, String>,
    active_network_counts: &HashMap<String, usize>,
    existing_affinity_nodes: &HashSet<String>,
) -> Vec<(String, f32)> {
    if candidates.is_empty() {
        return Vec::new();
    }

    let mut filtered: Vec<(String, f32)> = candidates.to_vec();

    if deployment.max_concurrent_networks > 0 {
        let concurrency_limit = deployment.max_concurrent_networks.max(1);
        let under_limit: Vec<(String, f32)> = filtered
            .iter()
            .filter(|(node_id, _)| {
                active_network_counts.get(node_id).copied().unwrap_or(0) < concurrency_limit
                    || existing_affinity_nodes.contains(node_id)
            })
            .cloned()
            .collect();
        if !under_limit.is_empty() {
            filtered = under_limit;
        }
    }

    if !should_shard_across_nodes(deployment) {
        return filtered;
    }

    let target_count = deployment.requested_shard_count(filtered.len());
    if target_count == 0 || filtered.len() <= target_count {
        return filtered;
    }

    let related_nodes: HashSet<String> =
        related_network_ids_for(network_id, deployment, deployments)
            .iter()
            .filter_map(|related_id| primary_nodes.get(related_id).cloned())
            .collect();
    let prefers_combined = deployment_prefers_combined(deployment);
    let prefers_federated = deployment_prefers_federated(deployment);

    filtered.sort_by(|lhs, rhs| {
        let lhs_affinity = existing_affinity_nodes.contains(&lhs.0);
        let rhs_affinity = existing_affinity_nodes.contains(&rhs.0);
        rhs_affinity
            .cmp(&lhs_affinity)
            .then_with(|| {
                if prefers_combined {
                    let lhs_related = related_nodes.contains(&lhs.0);
                    let rhs_related = related_nodes.contains(&rhs.0);
                    rhs_related.cmp(&lhs_related)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| {
                if prefers_federated {
                    let lhs_separate = !related_nodes.contains(&lhs.0);
                    let rhs_separate = !related_nodes.contains(&rhs.0);
                    rhs_separate.cmp(&lhs_separate)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| rhs.1.total_cmp(&lhs.1))
            .then_with(|| lhs.0.cmp(&rhs.0))
    });
    filtered.truncate(target_count);
    filtered
}

/// Keep a brain's IPC owner in the placement candidate set and rank it first.
///
/// Cluster launchers may start more worker processes than the biological
/// topology can use as active primary/backup placements. The IPC owner still
/// has to remain available for the frontend, so a capacity-only placement
/// decision must not evict it during the warm-copy handoff.
fn prioritize_ipc_node(
    candidates: &mut Vec<(String, f32)>,
    owner_id: &str,
    all_capacities: &HashMap<String, f32>,
) {
    let Some(owner_capacity) = all_capacities.get(owner_id).copied() else {
        return;
    };

    if let Some(index) = candidates
        .iter()
        .position(|(node_id, _)| node_id == owner_id)
    {
        let owner = candidates.remove(index);
        candidates.insert(0, owner);
        return;
    }

    // The deployment policy may have truncated the candidate set. Replace its
    // weakest retained target so the IPC owner remains represented without
    // changing the requested shard count.
    if let Some(last) = candidates.last_mut() {
        *last = (owner_id.to_owned(), owner_capacity);
        candidates.sort_by(|left, right| {
            if left.0 == owner_id {
                std::cmp::Ordering::Less
            } else if right.0 == owner_id {
                std::cmp::Ordering::Greater
            } else {
                right
                    .1
                    .total_cmp(&left.1)
                    .then_with(|| left.0.cmp(&right.0))
            }
        });
    }
}

/// Represents a partial or whole neural network running on this node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExternalSensoryFrameIdentity {
    network_id: String,
    source_node_id: String,
    session_id: String,
    sequence: u64,
}

#[derive(Clone, Debug)]
struct CommittedExternalSensoryFrame {
    identity: ExternalSensoryFrameIdentity,
    spikes: Vec<i8>,
}

pub(crate) struct PendingExternalSensoryFrame {
    identity: ExternalSensoryFrameIdentity,
    spikes: Vec<i8>,
    reserved_at: std::time::Instant,
}

/// Short-lived ingress state shared by the RPC handlers, the spike receive
/// path and the simulation worker. Its mutex protects only metadata, one
/// bounded sensory frame and the bounded staged remote layer batches;
/// biological stepping never holds it, so a long Runner step cannot starve
/// frame preparation or spike reception.
struct ExternalSensoryIngress {
    sensory_width: usize,
    sensory_target_layer: u32,
    assigned_layers: Vec<u32>,
    playing: bool,
    /// Uncommitted reservations, at most one per source session.
    pending: Vec<PendingExternalSensoryFrame>,
    committed: Option<CommittedExternalSensoryFrame>,
    /// Newest committed frame and its digest for each recent source
    /// session, most recent last; retries and stale sequences are checked
    /// against the frame's own session.
    recent_commits: Vec<(ExternalSensoryFrameIdentity, [u8; 32])>,
    /// Committed frame the running step consumes. It stays in `committed`
    /// until the step completes, so a failed step can retry it, but a newer
    /// frame may replace it there without dropping it.
    in_flight: Option<ExternalSensoryFrameIdentity>,
    /// Legacy `StreamSpikes` sensory frame staged for the next step; the
    /// network worker moves it into the Runner input at step start.
    legacy_spikes: Option<Vec<i8>>,
    /// Frames replaced by a newer frame before any step consumed them.
    superseded_frames: u64,
    /// Remote layer batches received while the Runner may be mid-step.
    remote_layers: StagedRemoteLayers,
    /// Activity projection the network worker published, and when.
    activity: Option<(Arc<NetworkActivityProjection>, std::time::Instant)>,
    /// Activity readers keep per-step publication on until this instant.
    activity_demand_until: Option<std::time::Instant>,
}

/// Upper bound on distinct (direction, layer) channels staged for one
/// network. A network has tens of layers; the cap only stops a malformed peer
/// from growing the mailbox without bound.
const MAX_STAGED_REMOTE_LAYER_CHANNELS: usize = 4096;

/// Remote layer batches staged outside the Runner lock.
///
/// The spike receive path stages each batch here instead of waiting for the
/// Runner lock: a network step can hold that lock for seconds, and one peer
/// stream carries the spikes of every network. Only the newest batch per
/// direction and layer is kept. The Runner reads one boundary vector per layer
/// per step, and a newer batch also replaced an older one when batches were
/// applied directly. The network worker applies the staged batches at the
/// start of its next step, in arrival order, with the unchanged admission
/// rules of [`admit_remote_layer_batch`].
#[derive(Default)]
struct StagedRemoteLayers {
    batches: HashMap<(bool, u32), (u64, SpikeBatch)>,
    next_arrival: u64,
    /// Batches refused because the channel cap was reached.
    refused: u64,
}

impl StagedRemoteLayers {
    /// Stage `batch` as the newest state of its channel. A batch older than
    /// the one already staged for its channel is dropped, as admission would
    /// drop it after the staged one. Returns false only when the channel cap
    /// refused it.
    fn stage(&mut self, batch: SpikeBatch) -> bool {
        let key = (batch.is_backward, batch.layer_index);
        match self.batches.get(&key) {
            Some((_, staged)) if batch.step_index < staged.step_index => return true,
            Some(_) => {}
            None if self.batches.len() >= MAX_STAGED_REMOTE_LAYER_CHANNELS => {
                self.refused += 1;
                return false;
            }
            None => {}
        }
        let arrival = self.next_arrival;
        self.next_arrival = self.next_arrival.wrapping_add(1);
        self.batches.insert(key, (arrival, batch));
        true
    }

    fn take_in_arrival_order(&mut self) -> Vec<SpikeBatch> {
        let mut staged = self
            .batches
            .drain()
            .map(|(_, staged)| staged)
            .collect::<Vec<_>>();
        staged.sort_unstable_by_key(|(arrival, _)| *arrival);
        staged.into_iter().map(|(_, batch)| batch).collect()
    }

    fn cloned_in_arrival_order(&self) -> Vec<SpikeBatch> {
        let mut staged = self.batches.values().collect::<Vec<_>>();
        staged.sort_unstable_by_key(|(arrival, _)| *arrival);
        staged.into_iter().map(|(_, batch)| batch.clone()).collect()
    }
}

/// Spike batches the orchestrator still has to relay to one target node.
///
/// Each target has its own queue and one drain task, so a slow or
/// unreachable target never delays or drops another target's batches.
/// Waiting batches coalesce to the newest per network, direction and layer
/// (the receiver keeps only the newest step per layer anyway) and are sent
/// in arrival order, so the receiver's stale-step check never drops a batch
/// because relays overtook each other. A coalesced boundary still satisfies
/// lock-step admission (`lockstep_boundary_ready` accepts any newer step),
/// and in lock-step mode a channel never holds two waiting steps: the
/// upstream shard cannot publish its next boundary before the downstream
/// shard has received the current one.
#[derive(Default)]
struct SpikeRelayTarget {
    address: String,
    networks: BTreeMap<String, StagedRemoteLayers>,
    draining: bool,
}

/// Discard remote layer batches staged before a channel reset, which would
/// otherwise be applied after it.
fn discard_staged_remote_layers(ingress: &ExternalSensoryIngressHandle) {
    lock_external_sensory_ingress(ingress)
        .remote_layers
        .batches
        .clear();
}

/// Stage one received batch in its network's mailbox without touching the
/// Runner lock. The legacy sensory layer shares the one bounded input slot.
fn stage_incoming_spike_batch(ingress: &ExternalSensoryIngressHandle, batch: SpikeBatch) {
    if batch.layer_index != EXTERNAL_SENSORY_LAYER_INDEX {
        let mut state = lock_external_sensory_ingress(ingress);
        if !state.remote_layers.stage(batch) {
            let refused = state.remote_layers.refused;
            drop(state);
            if refused.is_power_of_two() {
                nm_err!(
                    "[warn] refused {} remote layer batches beyond the {} staged channel bound",
                    refused,
                    MAX_STAGED_REMOTE_LAYER_CHANNELS
                );
            }
        }
        return;
    }
    // Decode outside the mutex; the width is rechecked before staging.
    let sensory_len = lock_external_sensory_ingress(ingress).sensory_width;
    let spikes = spikes_from_transport(
        &batch.aer_payload,
        batch.aer_base,
        &batch.spike_indices,
        sensory_len,
    )
    .unwrap_or_else(|_| vec![0i8; sensory_len]);
    let mut state = lock_external_sensory_ingress(ingress);
    if state.sensory_width == spikes.len() {
        // Latest wins: a newer frame replaces one no step has started.
        state.supersede_unconsumed_frame();
        state.legacy_spikes = Some(spikes);
    } else {
        drop(state);
        nm_err!(
            "[distributed-input] rejected legacy sensory batch for {} at step {} because its width {} no longer matches the network",
            batch.network_id,
            batch.step_index,
            spikes.len()
        );
    }
}

/// Boundary channel maps that admit remote layer state: the live network,
/// or a captured copy of its channels.
trait RemoteLayerChannels {
    fn last_remote_step(&self, is_backward: bool, layer: u32) -> Option<i64>;
    fn record_remote_layer(
        &mut self,
        is_backward: bool,
        layer: u32,
        step: i64,
        spikes: Vec<i8>,
        membrane_v: Option<Vec<f64>>,
    );
}

/// Size of `batch`'s layer when this shard takes remote state for it: the
/// layer exists here and another shard evaluates it, or this shard keeps only
/// a warm copy of it.
fn remote_layer_admission_size(
    runner: &Runner,
    redundant_layers: &[u32],
    batch: &SpikeBatch,
) -> Option<usize> {
    let layer_index = batch.layer_index as usize;
    let layer_size = runner.layer_size(layer_index);
    if layer_size == 0 {
        return None;
    }
    let is_assigned = runner.is_layer_assigned(layer_index);
    let is_redundant = redundant_layers.contains(&batch.layer_index);
    (!is_assigned || is_redundant).then_some(layer_size)
}

/// Admit one remote layer batch. A step older than the last one received for
/// its direction and layer is dropped; otherwise its spikes, and the graded
/// voltages carried with them, become that layer's newest boundary state.
fn admit_remote_layer_batch(
    channels: &mut impl RemoteLayerChannels,
    layer_size: usize,
    batch: &SpikeBatch,
) {
    let stale = channels
        .last_remote_step(batch.is_backward, batch.layer_index)
        .is_some_and(|prev| batch.step_index < prev);
    if stale {
        return;
    }
    let spikes = spikes_from_transport(
        &batch.aer_payload,
        batch.aer_base,
        &batch.spike_indices,
        layer_size,
    )
    .unwrap_or_else(|_| vec![0i8; layer_size]);
    // Graded release crosses the boundary as voltage.
    let membrane_v = crate::layer_shard::decode_membrane_v(&batch.membrane_v, layer_size);
    channels.record_remote_layer(
        batch.is_backward,
        batch.layer_index,
        batch.step_index,
        spikes,
        membrane_v,
    );
}

type ExternalSensoryIngressHandle = Arc<std::sync::Mutex<ExternalSensoryIngress>>;

impl ExternalSensoryIngress {
    fn new(
        sensory_width: usize,
        sensory_target_layer: u32,
        assigned_layers: Vec<u32>,
        playing: bool,
    ) -> Self {
        Self {
            sensory_width,
            sensory_target_layer,
            assigned_layers,
            playing,
            pending: Vec::new(),
            committed: None,
            recent_commits: Vec::new(),
            in_flight: None,
            legacy_spikes: None,
            superseded_frames: 0,
            remote_layers: StagedRemoteLayers::default(),
            activity: None,
            activity_demand_until: None,
        }
    }

    /// Newest committed frame of `identity`'s source session.
    fn last_commit_of_session(
        &self,
        identity: &ExternalSensoryFrameIdentity,
    ) -> Option<&(ExternalSensoryFrameIdentity, [u8; 32])> {
        self.recent_commits
            .iter()
            .rev()
            .find(|(committed, _)| same_sensory_session(committed, identity))
    }

    fn record_commit(&mut self, identity: ExternalSensoryFrameIdentity, digest: [u8; 32]) {
        self.recent_commits
            .retain(|(committed, _)| !same_sensory_session(committed, &identity));
        if self.recent_commits.len() >= MAX_SENSORY_SESSIONS {
            self.recent_commits.remove(0);
        }
        self.recent_commits.push((identity, digest));
    }

    /// Latest-wins admission: clear the next-step frame a newer one replaces.
    /// A committed frame already handed to the running step is not dropped;
    /// that step still applies it.
    fn supersede_unconsumed_frame(&mut self) {
        let committed_dropped = self
            .committed
            .take()
            .is_some_and(|frame| self.in_flight.as_ref() != Some(&frame.identity));
        let legacy_dropped = self.legacy_spikes.take().is_some();
        if committed_dropped || legacy_dropped {
            self.superseded_frames += 1;
            if self.superseded_frames.is_power_of_two() {
                nm_log!(
                    "[distributed-input] {} sensory frames superseded by a newer frame before a step consumed them",
                    self.superseded_frames
                );
            }
        }
    }

    fn sync_network_metadata(&mut self, net: &ManagedNetwork) {
        self.sensory_width = net.runner.net.num_sensory_neurons;
        self.sensory_target_layer = net.runner.net.sensory_target_layer.unwrap_or(0) as u32;
        self.assigned_layers = net.assigned_layers.clone();
        self.playing = net.playing;
    }
}

/// Concurrent source sessions that may hold a sensory reservation on one
/// network; their latest commits are remembered for idempotent retries.
const MAX_SENSORY_SESSIONS: usize = 8;

fn same_sensory_session(
    left: &ExternalSensoryFrameIdentity,
    right: &ExternalSensoryFrameIdentity,
) -> bool {
    left.source_node_id == right.source_node_id && left.session_id == right.session_id
}

fn lock_external_sensory_ingress(
    ingress: &ExternalSensoryIngressHandle,
) -> std::sync::MutexGuard<'_, ExternalSensoryIngress> {
    // Recover the small metadata mailbox after an unrelated task panic. The
    // state remains bounded and every operation validates its frame identity.
    ingress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reserve one frame while holding only the ingress mailbox and return
/// whether this exact frame was already applied. Admission is latest-wins: a
/// newer frame of the same source session replaces that session's
/// uncommitted reservation (other sessions keep theirs), and commit replaces
/// a frame no step has started, so preparation never waits for the previous
/// frame to be consumed.
fn try_prepare_external_sensory_frame(
    ingress: &ExternalSensoryIngressHandle,
    identity: &ExternalSensoryFrameIdentity,
    spikes: &[i8],
    wire_spikes: &[u8],
) -> Result<bool, Status> {
    let mut state = lock_external_sensory_ingress(ingress);
    if !state.playing {
        return Err(Status::failed_precondition("managed network is paused"));
    }
    if !state.assigned_layers.is_empty()
        && !state.assigned_layers.contains(&state.sensory_target_layer)
    {
        return Err(Status::permission_denied(format!(
            "worker does not own sensory target layer {}",
            state.sensory_target_layer
        )));
    }
    if spikes.len() != state.sensory_width {
        return Err(Status::invalid_argument(format!(
            "external sensory width {} does not match network width {}",
            spikes.len(),
            state.sensory_width
        )));
    }
    if let Some((last, digest)) = state.last_commit_of_session(identity) {
        if last == identity {
            if *digest != external_sensory_spike_digest(wire_spikes) {
                return Err(Status::invalid_argument(
                    "a sensory frame sequence was reused with different spike values",
                ));
            }
            return Ok(true);
        }
        if identity.sequence < last.sequence {
            return Err(Status::failed_precondition(
                "external sensory frame sequence is stale",
            ));
        }
    }

    let now = std::time::Instant::now();
    state.pending.retain(|pending| {
        now.duration_since(pending.reserved_at) <= EXTERNAL_SENSORY_RESERVATION_TTL
    });
    if let Some(index) = state
        .pending
        .iter()
        .position(|pending| same_sensory_session(&pending.identity, identity))
    {
        let pending = &state.pending[index];
        if pending.identity == *identity {
            if pending.spikes != spikes {
                return Err(Status::invalid_argument(
                    "a sensory frame sequence was reused with different spike values",
                ));
            }
            return Ok(false);
        }
        if identity.sequence < pending.identity.sequence {
            return Err(Status::failed_precondition(
                "external sensory frame sequence is stale",
            ));
        }
        // Latest wins within the session: the newer frame takes its
        // reservation; a late commit of the replaced frame fails as not
        // owning the prepared slot.
        state.superseded_frames += 1;
        state.pending.remove(index);
    } else if state.pending.len() >= MAX_SENSORY_SESSIONS {
        return Err(Status::resource_exhausted(
            "too many sensory sessions hold reservations on this network",
        ));
    }

    state.pending.push(PendingExternalSensoryFrame {
        identity: identity.clone(),
        spikes: spikes.to_vec(),
        reserved_at: now,
    });
    Ok(false)
}

fn external_sensory_identity(frame: &proto::SensoryInputFrame) -> ExternalSensoryFrameIdentity {
    ExternalSensoryFrameIdentity {
        network_id: frame.network_id.clone(),
        source_node_id: frame.source_node_id.clone(),
        session_id: frame.session_id.clone(),
        sequence: frame.frame_sequence,
    }
}

fn sensory_frame_id(identity: &ExternalSensoryFrameIdentity) -> proto::SensoryInputFrameId {
    proto::SensoryInputFrameId {
        schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
        network_id: identity.network_id.clone(),
        source_node_id: identity.source_node_id.clone(),
        session_id: identity.session_id.clone(),
        frame_sequence: identity.sequence,
    }
}

fn validate_sensory_frame_id(frame_id: &proto::SensoryInputFrameId) -> Result<(), Status> {
    if frame_id.schema_version != SENSORY_INPUT_FRAME_SCHEMA_VERSION
        || frame_id.network_id.trim().is_empty()
        || frame_id.source_node_id.trim().is_empty()
        || frame_id.session_id.trim().is_empty()
        || frame_id.session_id.len() > 128
    {
        return Err(Status::invalid_argument(
            "sensory frame identity fields are missing or exceed their bounds",
        ));
    }
    Ok(())
}

fn external_sensory_spike_digest(spikes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(spikes).into()
}

fn external_sensory_i8_digest(spikes: &[i8]) -> [u8; 32] {
    let encoded = spikes.iter().map(|spike| *spike as u8).collect::<Vec<_>>();
    external_sensory_spike_digest(&encoded)
}

/// Resolve the single active owner of the configured sensory target layer.
/// That owner is the cluster's sensory I/O bridge: input is admitted there and
/// normal direct inter-node spike routes carry resulting activity onwards.
/// Ambiguous ownership fails closed rather than duplicating input.
fn resolve_external_sensory_ingress_owner(
    distribution: &HashMap<String, proto::LayerRange>,
    configured_target_layer: Option<u32>,
) -> Result<Option<String>, String> {
    let Some(target_layer) = configured_target_layer.or_else(|| {
        distribution
            .values()
            .flat_map(|assignment| assignment.layers.iter().copied())
            .min()
    }) else {
        return Ok(None);
    };
    let mut owners = distribution
        .iter()
        .filter(|(_, assignment)| assignment.layers.contains(&target_layer))
        .map(|(node_id, _)| node_id.as_str());
    let Some(owner) = owners.next() else {
        return Err(format!(
            "sensory target layer {target_layer} has no active I/O bridge owner"
        ));
    };
    if owners.next().is_some() {
        return Err(format!(
            "sensory target layer {target_layer} has multiple active I/O bridge owners"
        ));
    }
    Ok(Some(owner.to_owned()))
}

fn resolve_network_sensory_ingress_owner(
    status: &proto::NetworkStatus,
) -> Result<Option<String>, String> {
    let configured_target_layer = network_config_from_payload(&status.config_json)
        .and_then(|config| config.sensory_target_layer)
        .and_then(|layer| u32::try_from(layer).ok());
    resolve_external_sensory_ingress_owner(&status.distribution, configured_target_layer)
}

/// A placement-selected executor is ready for sensory ingress only after it
/// has reported the network in a heartbeat. Peer connectivity and desired
/// placement alone can precede the worker's asynchronous `LoadNetwork` apply.
fn sensory_ingress_owner_is_ready(
    state: &NodeState,
    network_id: &str,
    owner_node_id: &str,
) -> bool {
    if owner_node_id == state.node_id {
        return state
            .sensory_ingress_mailboxes
            .get(network_id)
            .is_some_and(|ingress| {
                let ingress = lock_external_sensory_ingress(ingress);
                ingress.playing
                    && (ingress.assigned_layers.is_empty()
                        || ingress
                            .assigned_layers
                            .contains(&ingress.sensory_target_layer))
            });
    }
    let Some(expected_load_fingerprint) = state
        .network_expected_load_fingerprints
        .get(network_id)
        .and_then(|workers| workers.get(owner_node_id))
    else {
        return false;
    };
    state.peers.contains_key(owner_node_id)
        && state
            .network_runtime_metrics
            .get(network_id)
            .and_then(|workers| workers.get(owner_node_id))
            .is_some_and(|metrics| metrics.load_fingerprint == *expected_load_fingerprint)
}

fn validate_external_sensory_gateway_request<T>(request: &Request<T>) -> Result<(), Status> {
    let configured_token = ["NM_ORCHESTRATOR_BEARER_TOKEN", "NM_MANAGEMENT_BEARER_TOKEN"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_owned())
        .map(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .unwrap_or(&value)
                .trim()
                .to_owned()
        })
        .find(|value| !value.is_empty());
    validate_external_sensory_gateway_authorization(request, configured_token.as_deref())
}

fn validate_external_sensory_gateway_authorization<T>(
    request: &Request<T>,
    configured_token: Option<&str>,
) -> Result<(), Status> {
    let Some(expected) = configured_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Err(Status::unauthenticated(
            "sensory-ingress credentials are not configured",
        ));
    };
    let supplied = request
        .metadata()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim);
    if supplied != Some(expected) {
        return Err(Status::unauthenticated(
            "valid trusted sensory-ingress credentials are required",
        ));
    }
    Ok(())
}

fn validate_sensory_rpc_source<T>(
    request: &Request<T>,
    source_node_id: &str,
) -> Result<(), Status> {
    if source_node_id.trim().is_empty() {
        return Err(Status::invalid_argument(
            "sensory frame source node identity is required",
        ));
    }
    if live_causal_transport_enabled() {
        validate_live_request(request)?;
        let authenticated_source = request
            .metadata()
            .get("x-aarnn-node-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if authenticated_source != source_node_id {
            return Err(Status::permission_denied(
                "sensory frame source does not match its authenticated node session",
            ));
        }
    }
    Ok(())
}

/// Bounded read-only activity samples. Biological delay histories can be just
/// two steps long; they must not be enlarged merely to satisfy a slow UI poll.
const DISPLAY_ACTIVITY_HISTORY_STEPS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayActivityFrame {
    step: u64,
    spikes: Vec<(u32, i8)>,
}

impl DisplayActivityFrame {
    fn from_dense(step: u64, spikes: impl Iterator<Item = (usize, i8)>) -> Self {
        Self {
            step,
            spikes: spikes
                .filter_map(|(index, spike)| {
                    if spike == 0 {
                        None
                    } else {
                        u32::try_from(index).ok().map(|index| (index, spike))
                    }
                })
                .collect(),
        }
    }

    fn into_proto(self, ts_us: u64) -> SpikeIndices {
        let aer_events = self
            .spikes
            .iter()
            .map(|&(index, spike)| crate::aer::AerEvent {
                ts_us,
                addr: index,
                value: u8::from(spike > 0),
            })
            .collect::<Vec<_>>();
        SpikeIndices {
            indices: self.spikes.into_iter().map(|(index, _)| index).collect(),
            aer_payload: crate::aer::encode_events(&aer_events),
            aer_base: 0,
        }
    }
}

#[derive(Default)]
struct DisplayActivityHistory {
    sensory: VecDeque<DisplayActivityFrame>,
    output: VecDeque<DisplayActivityFrame>,
}

impl DisplayActivityHistory {
    fn record(&mut self, sensory: DisplayActivityFrame, output: DisplayActivityFrame) {
        debug_assert_eq!(sensory.step, output.step);
        let step = sensory.step;
        if let Some(previous) = self.sensory.front() {
            if previous.step == step {
                self.sensory.pop_front();
                self.output.pop_front();
            } else if previous.step.checked_add(1) != Some(step) {
                self.sensory.clear();
                self.output.clear();
            }
        }
        self.sensory.push_front(sensory);
        self.output.push_front(output);
        self.sensory.truncate(DISPLAY_ACTIVITY_HISTORY_STEPS);
        self.output.truncate(DISPLAY_ACTIVITY_HISTORY_STEPS);
    }

    fn runner_step_frames(runner: &Runner) -> (DisplayActivityFrame, DisplayActivityFrame) {
        let step = runner.t as u64;
        let sensory = DisplayActivityFrame::from_dense(
            step,
            runner
                .spk_hist_s
                .front()
                .into_iter()
                .flat_map(|frame| frame.iter().copied().enumerate()),
        );
        let output =
            DisplayActivityFrame::from_dense(step, runner.last_spk_o.iter().copied().enumerate());
        (sensory, output)
    }
}

/// An activity read keeps the network worker publishing a projection after
/// every step for this long.
const ACTIVITY_DEMAND_WINDOW: Duration = Duration::from_secs(10);
/// Without a recent reader the projection is refreshed at most this often,
/// so the first read after an idle period sees state at most this old.
const ACTIVITY_IDLE_PUBLISH_INTERVAL: Duration = Duration::from_secs(1);
/// Until the worker's first publication an activity read may wait this long
/// for the Runner (a shared-brain first step takes up to ~2.5 s).
const ACTIVITY_FIRST_READ_WAIT: Duration = Duration::from_secs(3);

/// What `GetNetworkActivity` reports for one network after its latest step,
/// before the node's provisional-preload mask. The network worker publishes
/// it in the ingress mailbox so activity readers never wait for the Runner
/// lock, which a step can hold for seconds.
#[derive(Clone)]
struct NetworkActivityProjection {
    sensory: Vec<i8>,
    sensory_history: Vec<DisplayActivityFrame>,
    hidden: Vec<Vec<i8>>,
    output: Vec<i8>,
    output_history: Vec<DisplayActivityFrame>,
    sim_step: u64,
    sim_time_ms: f64,
    output_source_layer: u32,
    output_stage_assigned: bool,
    sensory_target_layer: u32,
    sensory_stage_assigned: bool,
    neuromod_sample: crate::aarnn::neuromodulation::NeuromodSample,
    step_digests: Vec<proto::StepActivityDigest>,
}

impl NetworkActivityProjection {
    /// Copy the bounded display projection of `net`. The stage flags ignore
    /// the node's provisional mark, which the reader applies.
    fn capture(net: &ManagedNetwork) -> Self {
        let sim_step = net.runner.t as u64;
        let sim_time_ms = net.runner.t_ms;
        let sensory_target_layer = net.runner.get_io_layers().0;
        let sensory_target_layer_u32 = sensory_target_layer.min(u32::MAX as usize) as u32;
        let sensory_stage_assigned = if net.assigned_layers.is_empty() {
            net.runner.layer_range.is_none()
        } else {
            net.assigned_layers.contains(&sensory_target_layer_u32)
        };
        let (sensory, sensory_history) = if sensory_stage_assigned {
            let history = if net
                .display_activity
                .sensory
                .front()
                .is_some_and(|frame| frame.step == sim_step)
            {
                net.display_activity
                    .sensory
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                net.runner
                    .spk_hist_s
                    .iter()
                    .take(DISPLAY_ACTIVITY_HISTORY_STEPS)
                    .enumerate()
                    .filter_map(|(offset, frame)| {
                        sim_step.checked_sub(offset as u64).map(|step| {
                            DisplayActivityFrame::from_dense(
                                step,
                                frame.iter().copied().enumerate(),
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            };
            let current = net
                .runner
                .spk_hist_s
                .front()
                .map(|frame| frame.iter().copied().collect::<Vec<i8>>())
                .unwrap_or_else(|| vec![0; net.runner.net.num_sensory_neurons]);
            (current, history)
        } else {
            (Vec::new(), Vec::new())
        };
        let hidden = net
            .runner
            .last_spk_h
            .iter()
            .map(|layer| layer.iter().copied().collect::<Vec<i8>>())
            .collect::<Vec<_>>();
        let output_source_layer = if net.runner.net.io_channels_are_biological {
            net.runner.net.num_hidden_layers
        } else {
            net.runner.get_io_layers().1
        };
        let output_source_layer_u32 = output_source_layer.min(u32::MAX as usize) as u32;
        let output_stage_assigned = if net.assigned_layers.is_empty() {
            // Empty active ownership is a complete local network only
            // when its Runner is unsliced. A warm compatibility copy
            // retains a layer range but owns no active effects.
            net.runner.layer_range.is_none()
        } else {
            net.assigned_layers.contains(&output_source_layer_u32)
        };
        let (output, output_history) = if output_stage_assigned {
            let history = if net
                .display_activity
                .output
                .front()
                .is_some_and(|frame| frame.step == sim_step)
            {
                net.display_activity
                    .output
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                net.runner
                    .spk_hist_o
                    .iter()
                    .take(DISPLAY_ACTIVITY_HISTORY_STEPS)
                    .enumerate()
                    .filter_map(|(offset, frame)| {
                        sim_step.checked_sub(offset as u64).map(|step| {
                            DisplayActivityFrame::from_dense(
                                step,
                                frame.iter().copied().enumerate(),
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            };
            (
                net.runner.last_spk_o.iter().copied().collect::<Vec<i8>>(),
                history,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Self {
            sensory,
            sensory_history,
            hidden,
            output,
            output_history,
            sim_step,
            sim_time_ms,
            output_source_layer: output_source_layer_u32,
            output_stage_assigned,
            sensory_target_layer: sensory_target_layer_u32,
            sensory_stage_assigned,
            neuromod_sample: net.runner.neuromod_sample,
            step_digests: net.capacity.step_digests.iter().cloned().collect(),
        }
    }

    /// A provisional preload is not part of the placement: it owns no stage
    /// until the orchestrator's LoadNetwork has been applied.
    fn mask_provisional_copy(&mut self) {
        self.sensory_stage_assigned = false;
        self.sensory.clear();
        self.sensory_history.clear();
        self.output_stage_assigned = false;
        self.output.clear();
        self.output_history.clear();
        self.step_digests.clear();
    }

    fn into_response(self, network_id: String) -> NetworkActivityResponse {
        let ts_us = (self.sim_time_ms * 1000.0) as u64;
        let sensory_exchange = encode_exchange(ts_us, 0, &self.sensory);
        let sensory = SpikeIndices {
            indices: sensory_exchange.spike_indices,
            aer_payload: sensory_exchange.aer_payload,
            aer_base: sensory_exchange.aer_base,
        };
        let sensory_history = self
            .sensory_history
            .into_iter()
            .map(|frame| frame.into_proto(ts_us))
            .collect::<Vec<_>>();
        let hidden = self
            .hidden
            .iter()
            .map(|layer_vec| {
                let exchange = encode_exchange(ts_us, 0, layer_vec);
                SpikeIndices {
                    indices: exchange.spike_indices,
                    aer_payload: exchange.aer_payload,
                    aer_base: exchange.aer_base,
                }
            })
            .collect::<Vec<_>>();
        let output = if self.output_stage_assigned {
            let exchange = encode_exchange(ts_us, 0, &self.output);
            SpikeIndices {
                indices: exchange.spike_indices,
                aer_payload: exchange.aer_payload,
                aer_base: exchange.aer_base,
            }
        } else {
            SpikeIndices::default()
        };
        let output_history = self
            .output_history
            .into_iter()
            .map(|frame| frame.into_proto(ts_us))
            .collect::<Vec<_>>();
        NetworkActivityResponse {
            network_id,
            sensory: Some(sensory),
            hidden,
            output: Some(output),
            sim_step: self.sim_step,
            sim_time_ms: self.sim_time_ms,
            output_history,
            output_source_layer: self.output_source_layer,
            output_stage_assigned: self.output_stage_assigned,
            sensory_history,
            sensory_stage_assigned: self.sensory_stage_assigned,
            sensory_target_layer: self.sensory_target_layer,
            neuromod: Some(neuromod_state_proto(&self.neuromod_sample)),
            step_digests: self.step_digests,
        }
    }
}

pub struct ManagedNetwork {
    pub id: String,
    pub runner: Runner,
    /// Fenced stable-shard admission gate. The legacy runner is a projection
    /// until this gate has matching durable owner evidence and an adopted
    /// placement generation.
    pub shard_runtime: Option<crate::managed_shard_runtime::ManagedShardRuntime>,
    /// Explicit stable-ID durable executor registration. When present, the
    /// compatibility Runner is a presentation projection and the legacy
    /// managed step path is fenced off until the stable adapter is removed.
    #[cfg(feature = "stable_executor_live")]
    pub stable_executor: Option<crate::managed_stable_executor::ManagedStableExecutor>,
    /// Opt-in durable owner for the live managed-network loop. The legacy
    /// runner remains the rollback path until the production migration gate is
    /// explicitly enabled and its storage/authority policy is configured.
    #[cfg(feature = "replicated_durability")]
    pub durable_owner: Option<crate::managed_durability::ManagedDurability>,
    #[cfg(feature = "superdense_executor")]
    pub(crate) superdense: SuperdenseController,
    pub assigned_layers: Vec<u32>,
    pub redundant_layers: Vec<u32>,
    /// Spikes received from other nodes for layers adjacent to our assigned layers.
    /// Key: layer_index, Value: spikes
    pub remote_spikes_fwd: HashMap<u32, Vec<i8>>,
    pub remote_spikes_bwd: HashMap<u32, Vec<i8>>,
    /// Last received step index per layer (forward/backward).
    pub remote_spike_steps_fwd: HashMap<u32, i64>,
    pub remote_spike_steps_bwd: HashMap<u32, i64>,
    /// Membrane voltages received with a remote layer's newest spikes when
    /// that layer contains graded cells (see `SpikeBatch::membrane_v`).
    pub remote_membrane_v: HashMap<u32, Vec<f64>>,
    /// Starting tick of opt-in lock-step layer-shard execution
    /// (`NM_SHARD_LOCKSTEP`); reset whenever the boundary channels are.
    pub shard_lockstep_origin: Option<i64>,
    /// Optional external sensory spikes to apply on the next step.
    pub external_sensory_spikes: Option<Vec<i8>>,
    /// One bounded ingress mailbox is shared with RPC handlers. It stays
    /// separate from the Runner lock so input admission remains responsive
    /// while a biological step is running.
    external_sensory_ingress: ExternalSensoryIngressHandle,
    display_activity: DisplayActivityHistory,
    pub avg_step_time_ms: f32,
    pub desired_aarnn_depth: u32,
    pub playing: bool,
    /// The resource pacer, not a control command, paused this network. Only
    /// then does the pacer start it again once memory recovers; any control
    /// command clears the flag, so an operator's stop is never overridden.
    pub resource_paused: bool,
    pub initial_config: NetworkConfig,
    pub initial_model: NeuronModel,
    pub initial_learning: Learning,
    pub initial_lif: LIFParams,
    pub initial_stdp: STDPParams,
    /// Fingerprint of the most recently applied distributed config/snapshot
    /// payload (or of the preloaded startup network). Used to avoid expensive
    /// no-op reimports on load commands and periodic rebalance heartbeats.
    pub last_config_fingerprint: Option<ConfigFingerprint>,
    pub workspace_binding: Option<NetworkWorkspaceBinding>,
    /// FPAA orchestrator link of this network's runner, kept by the step
    /// itself (see [`ManagedNetwork::ensure_fpaa_link`]).
    fpaa_link: FpaaLinkState,
    /// Per-network compute and depth accounting reported to the
    /// orchestrator's capacity policy, and per-step activity digests.
    capacity: NetworkCapacityStats,
}

/// Per-network accounting the capacity policy and activity readers use.
#[derive(Debug, Default)]
struct NetworkCapacityStats {
    /// Average step computation (ms), the depth controller's own measure.
    compute_ewma_ms: f32,
    /// Cumulative step computation on this node (ms).
    compute_ms_total: f64,
    depth_reductions: u64,
    depth_holds: u64,
    last_hold_log: Option<std::time::Instant>,
    /// Newest first, bounded to `DISPLAY_ACTIVITY_HISTORY_STEPS`.
    step_digests: VecDeque<proto::StepActivityDigest>,
}

/// 64-bit FNV-1a over the non-zero entries of a spike vector.
fn spike_digest(seed: u64, spikes: impl Iterator<Item = (usize, i8)>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for (index, spike) in spikes {
        if spike == 0 {
            continue;
        }
        for byte in (index as u64)
            .to_le_bytes()
            .into_iter()
            .chain(std::iter::once(spike as u8))
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// Digest of the step the runner just completed (hidden, output, sensory).
fn runner_step_digest(runner: &Runner) -> proto::StepActivityDigest {
    let mut hidden_digest = 0xcbf2_9ce4_8422_2325u64;
    let mut hidden_spike_counts = Vec::with_capacity(runner.last_spk_h.len());
    for (layer, spikes) in runner.last_spk_h.iter().enumerate() {
        hidden_spike_counts.push(spikes.iter().filter(|&&spike| spike != 0).count() as u32);
        hidden_digest = spike_digest(
            hidden_digest.rotate_left(17) ^ layer as u64,
            spikes.iter().copied().enumerate(),
        );
    }
    proto::StepActivityDigest {
        step: runner.t as u64,
        hidden_spike_counts,
        hidden_digest,
        output_digest: spike_digest(0, runner.last_spk_o.iter().copied().enumerate()),
        sensory_digest: spike_digest(
            0,
            runner
                .spk_hist_s
                .front()
                .into_iter()
                .flat_map(|frame| frame.iter().copied().enumerate()),
        ),
        aarnn_depth: runner.net.aarnn_layer_depth as u32,
        input_digest: 0,
    }
}

/// Opt-in deterministic sensory drive for reproducibility probes
/// (`NM_PROBE_STIMULUS=network=seed:permille[,network=seed:permille...]`).
/// On a step without an external frame, sensory neuron `i` of a listed
/// network spikes when `splitmix64(seed, step, i) % 1000 < permille`. The
/// input is a pure function of the network's own step index, so two runs of
/// the same network see the same input whatever else the node runs.
fn probe_stimulus_frame(network_id: &str, step: usize, width: usize) -> Option<Vec<i8>> {
    static SPEC: std::sync::OnceLock<HashMap<String, (u64, u64)>> = std::sync::OnceLock::new();
    let spec = SPEC.get_or_init(|| {
        std::env::var("NM_PROBE_STIMULUS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|entry| {
                let (network, rest) = entry.trim().split_once('=')?;
                let (seed, permille) = rest.split_once(':')?;
                Some((
                    network.trim().to_owned(),
                    (seed.trim().parse().ok()?, permille.trim().parse().ok()?),
                ))
            })
            .collect()
    });
    let (seed, permille) = *spec.get(network_id)?;
    (width > 0).then(|| probe_stimulus_bits(seed, permille, step, width))
}

/// The spike vector of [`probe_stimulus_frame`] for one step.
fn probe_stimulus_bits(seed: u64, permille: u64, step: usize, width: usize) -> Vec<i8> {
    let mix = |mut z: u64| {
        z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let base = mix(seed ^ mix(step as u64));
    (0..width)
        .map(|index| i8::from(mix(base ^ index as u64) % 1000 < permille))
        .collect()
}

/// How long a node waits before trying again to attach the FPAA
/// orchestrator to a network after an attach failed.
const FPAA_ATTACH_RETRY: Duration = Duration::from_secs(60);

/// How often a node logs each attached orchestrator's decision summary
/// (`[fpaa] network <id> summary {...}`): rhythm source per layer, kernels
/// in force, decisions per kind since the last line, runtime counters.
const FPAA_REPORT_EVERY: Duration = Duration::from_secs(60);

/// The FPAA orchestrator link of one managed network
/// (`AARNN_FPAA_ORCHESTRATOR`; see `crate::fpaa_link`).
#[derive(Debug, Default)]
struct FpaaLinkState {
    /// Runner tick at the previous step. A smaller tick means the timeline
    /// restarted (Reset, Repeat, New).
    last_tick: Option<u64>,
    /// After a failed attach, no new attempt before this instant.
    retry_at: Option<std::time::Instant>,
    /// When the attached orchestrator's next summary is logged.
    report_at: Option<std::time::Instant>,
}

/// Adapter that binds one explicitly registered stable runtime to the
/// orchestrator migration registry.
///
/// The registry invokes this adapter on a blocking worker. Migration is split
/// into a warm-copy phase and a short fenced cutover: the source network lock
/// is released while checkpoint bytes and target registration are in flight.
/// No bridge or biological state is copied, and a failed warm transfer leaves
/// the source serving from its original authority.
#[cfg(feature = "stable_executor_live")]
pub struct ManagedStableNetworkMigrationExecutor {
    network: Arc<RwLock<ManagedNetwork>>,
    delegate: crate::migration_executor::StableExecutorMigrationExecutor,
}

#[cfg(feature = "stable_executor_live")]
impl ManagedStableNetworkMigrationExecutor {
    pub fn new(
        network: Arc<RwLock<ManagedNetwork>>,
        settings: crate::migration_executor::StableExecutorMigrationSettings,
    ) -> Result<Self, String> {
        Ok(Self {
            network,
            delegate:
                crate::migration_executor::StableExecutorMigrationExecutor::new_for_managed_runtime(
                    settings,
                )?,
        })
    }
}

#[cfg(feature = "stable_executor_live")]
impl crate::migration_executor::MigrationExecutor for ManagedStableNetworkMigrationExecutor {
    fn execute(
        &self,
        operation: crate::migration_operation::MigrationOperation,
        group: crate::migration_group::MigrationGroupSpec,
    ) -> Result<crate::migration_executor::MigrationDispatchReceipt, String> {
        // MigrationExecutorRegistry always calls implementations from
        // spawn_blocking. Capture only immutable source material while holding
        // the read lock, then release it so the simulation loop continues to
        // admit and commit work during the potentially slow transfer.
        let preparation = {
            let network = self.network.blocking_read();
            let Some(runtime) = network.stable_executor.as_ref() else {
                return Err("stable migration source runtime is not registered".to_owned());
            };
            self.delegate
                .prepare_live_transfer(runtime.bridge(), operation, group)?
        };
        let transfer = self.delegate.transfer_live_copy(&preparation)?;

        // Only the final bounded drain and lease publication need exclusive
        // source access. The source remains marked playing; this is an atomic
        // authority boundary, not an operational pause.
        let mut network = self.network.blocking_write();
        let Some(runtime) = network.stable_executor.as_mut() else {
            return Err("stable migration source runtime is not registered".to_owned());
        };
        let result =
            self.delegate
                .finalize_live_transfer(runtime.bridge_mut(), preparation, transfer);
        if let Err(error) = &result {
            nm_err!(
                "[warn] stable migration source {} retained its authority after failed cutover: {}",
                network.id,
                error
            );
        }
        result
    }
}

impl ManagedNetwork {
    /// Construct a managed network with no attached durable authority.
    ///
    /// Runtime owners are attached explicitly after construction so callers
    /// cannot accidentally create two authorities by copying internal state.
    /// The compatibility runner remains paused until the caller deliberately
    /// starts it, or a stable executor is registered and started.
    pub fn new(
        id: String,
        runner: Runner,
        initial_config: NetworkConfig,
        initial_model: NeuronModel,
        initial_learning: Learning,
        initial_lif: LIFParams,
        initial_stdp: STDPParams,
    ) -> Self {
        let external_sensory_ingress =
            Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
                runner.net.num_sensory_neurons,
                runner.net.sensory_target_layer.unwrap_or(0) as u32,
                Vec::new(),
                false,
            )));
        Self {
            id,
            runner,
            shard_runtime: None,
            #[cfg(feature = "stable_executor_live")]
            stable_executor: None,
            #[cfg(feature = "replicated_durability")]
            durable_owner: None,
            #[cfg(feature = "superdense_executor")]
            superdense: SuperdenseController::new(),
            assigned_layers: Vec::new(),
            redundant_layers: Vec::new(),
            remote_spikes_fwd: HashMap::new(),
            remote_spikes_bwd: HashMap::new(),
            remote_spike_steps_fwd: HashMap::new(),
            remote_spike_steps_bwd: HashMap::new(),
            remote_membrane_v: HashMap::new(),
            shard_lockstep_origin: None,
            external_sensory_spikes: None,
            external_sensory_ingress,
            display_activity: DisplayActivityHistory::default(),
            avg_step_time_ms: 0.0,
            desired_aarnn_depth: initial_config.aarnn_layer_depth as u32,
            playing: false,
            resource_paused: false,
            initial_config,
            initial_model,
            initial_learning,
            initial_lif,
            initial_stdp,
            last_config_fingerprint: None,
            workspace_binding: None,
            fpaa_link: FpaaLinkState::default(),
            capacity: NetworkCapacityStats::default(),
        }
    }

    /// Apply the input staged in the ingress mailbox since the last step:
    /// remote layer batches in arrival order, and a legacy sensory frame when
    /// the Runner input slot is free. Called by the network worker at step
    /// start, while it holds the Runner lock.
    fn admit_staged_ingress(&mut self) {
        let (batches, legacy_sensory) = {
            let mut ingress = lock_external_sensory_ingress(&self.external_sensory_ingress);
            let legacy_sensory = if self.external_sensory_spikes.is_none() {
                ingress.legacy_spikes.take()
            } else {
                None
            };
            (
                ingress.remote_layers.take_in_arrival_order(),
                legacy_sensory,
            )
        };
        if legacy_sensory.is_some() {
            self.external_sensory_spikes = legacy_sensory;
        }
        for batch in &batches {
            if let Some(layer_size) =
                remote_layer_admission_size(&self.runner, &self.redundant_layers, batch)
            {
                admit_remote_layer_batch(self, layer_size, batch);
            }
        }
    }

    /// Publish this network's activity projection for lock-free readers:
    /// after every step while a reader polled within the demand window,
    /// otherwise at most once per idle interval. Called by the network
    /// worker while it holds the Runner lock.
    fn publish_activity(&self) {
        let now = std::time::Instant::now();
        {
            let ingress = lock_external_sensory_ingress(&self.external_sensory_ingress);
            let demanded = ingress
                .activity_demand_until
                .is_some_and(|until| now < until);
            let idle_refresh_due = ingress.activity.as_ref().is_none_or(|(_, published_at)| {
                now.duration_since(*published_at) >= ACTIVITY_IDLE_PUBLISH_INTERVAL
            });
            if !demanded && !idle_refresh_due {
                return;
            }
        }
        // Copy outside the mailbox mutex; the receive path shares it.
        let projection = Arc::new(NetworkActivityProjection::capture(self));
        lock_external_sensory_ingress(&self.external_sensory_ingress).activity =
            Some((projection, now));
    }

    /// Whether this node steps any of the network's layers. A warm-only
    /// backup copy hosts layers it does not step.
    fn owns_active_layers(&self) -> bool {
        !self.assigned_layers.is_empty() || self.redundant_layers.is_empty()
    }

    /// Keep the FPAA orchestrator (`AARNN_FPAA_ORCHESTRATOR`, the estate's
    /// pool mode) attached to the runner this network steps. It is checked
    /// before every step, so every way a runner is built, replaced, reset or
    /// promoted from a warm backup is covered:
    /// - not configured: nothing (one cached environment read);
    /// - a warm-only backup: any link is dropped, which gives its FPAA
    ///   leases back;
    /// - the timeline restarted (the tick went backwards): the orchestrator,
    ///   whose clock only moves forward, is dropped and a new one attached;
    /// - no link (a new runner): one is attached; after a failed attach the
    ///   next attempt waits [`FPAA_ATTACH_RETRY`];
    /// - every [`FPAA_REPORT_EVERY`], and when a link is dropped, the
    ///   orchestrator's decision summary is logged.
    fn ensure_fpaa_link(&mut self) {
        if !crate::fpaa_link::configured() {
            return;
        }
        // Each network reports its own FPAA demand: several networks share
        // this node's id, and the AMES hub keys demand by node and network.
        let network = self.id.clone();
        self.ensure_fpaa_link_with(std::time::Instant::now(), |runner| {
            crate::fpaa_link::attach_from_env_for(runner, &network)
        });
    }

    /// [`Self::ensure_fpaa_link`] once the environment asks for a link, with
    /// the clock and the attach step supplied (tests use their own).
    /// Returns the summary lines it logged.
    fn ensure_fpaa_link_with(
        &mut self,
        now: std::time::Instant,
        attach: impl FnOnce(&mut Runner) -> Option<String>,
    ) -> Vec<String> {
        let mut logged = Vec::new();
        if !self.owns_active_layers() {
            if let Some(mut source) = self.runner.detach_layer_field_source() {
                self.log_fpaa_summary(source.report(), &mut logged);
                nm_log!(
                    "[fpaa] network {}: warm backup only on this node; FPAA link released",
                    self.id
                );
            }
            self.fpaa_link = FpaaLinkState::default();
            return logged;
        }
        let tick = self.runner.t as u64;
        let rewound = self.fpaa_link.last_tick.is_some_and(|last| tick < last);
        self.fpaa_link.last_tick = Some(tick);
        if rewound && let Some(mut source) = self.runner.detach_layer_field_source() {
            self.log_fpaa_summary(source.report(), &mut logged);
            self.fpaa_link.retry_at = None;
        }
        if self.runner.has_layer_field_source() {
            if self.fpaa_link.report_at.is_none_or(|at| now >= at) {
                if self.fpaa_link.report_at.is_some() {
                    let report = self.runner.layer_field_source_report();
                    self.log_fpaa_summary(report, &mut logged);
                }
                self.fpaa_link.report_at = Some(now + FPAA_REPORT_EVERY);
            }
            return logged;
        }
        if self.fpaa_link.retry_at.is_some_and(|at| now < at) {
            return logged;
        }
        match attach(&mut self.runner) {
            Some(note) => {
                self.fpaa_link.retry_at = None;
                self.fpaa_link.report_at = Some(now + FPAA_REPORT_EVERY);
                nm_log!("{} (network {})", note, self.id);
            }
            None => self.fpaa_link.retry_at = Some(now + FPAA_ATTACH_RETRY),
        }
        logged
    }

    fn log_fpaa_summary(&self, report: Option<String>, logged: &mut Vec<String>) {
        if let Some(report) = report {
            let line = format!("[fpaa] network {} summary {}", self.id, report);
            nm_log!("{}", line);
            logged.push(line);
        }
    }

    fn admit_shard_step(&self) -> Result<(), String> {
        let Some(runtime) = self.shard_runtime.as_ref() else {
            return Ok(());
        };
        let evidence = &runtime.evidence;
        runtime
            .admit(
                evidence.brain_id,
                evidence.shard_id,
                evidence.topology_generation,
                evidence.partition_generation,
                evidence.lease_term,
                evidence.fencing_token,
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(feature = "replicated_durability")]
    fn commit_shard_step(
        &mut self,
        tag: LogicalTag,
        digest: crate::deterministic::StateDigest,
    ) -> Result<(), String> {
        if let Some(runtime) = self.shard_runtime.as_mut() {
            runtime
                .commit(tag, digest)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[cfg(feature = "superdense_executor")]
    fn step_with_superdense(
        &mut self,
        sensory: Option<&[i8]>,
    ) -> Result<crate::runner::StepOut, crate::superdense::SuperdenseError> {
        self.superdense.step(&mut self.runner, sensory)
    }

    #[cfg(feature = "stable_executor_live")]
    /// Register the authoritative stable-ID executor explicitly. Discovery,
    /// placement telemetry, and a durable legacy Runner owner never perform
    /// this registration implicitly.
    pub fn register_stable_executor(
        &mut self,
        runtime: crate::managed_stable_executor::ManagedStableExecutor,
    ) -> Result<(), String> {
        if self.stable_executor.is_some() {
            return Err("stable executor is already registered".to_owned());
        }
        if self.playing {
            return Err(
                "pause the managed network before registering a stable executor".to_owned(),
            );
        }
        #[cfg(feature = "replicated_durability")]
        if self.durable_owner.is_some() {
            return Err(
                "legacy durable Runner owner is still attached; stable executor registration would create two authorities"
                    .to_owned(),
            );
        }
        if runtime.bridge().authority().brain_id()
            != crate::managed_durability::managed_brain_id(&self.id)
        {
            return Err(
                "stable executor brain identity does not match the managed network".to_owned(),
            );
        }
        self.stable_executor = Some(runtime);
        Ok(())
    }

    #[cfg(feature = "stable_executor_live")]
    pub fn stable_executor_registered(&self) -> bool {
        self.stable_executor.is_some()
    }

    #[cfg(feature = "stable_executor_live")]
    /// Poll the explicitly registered stable executor without touching the
    /// legacy Runner projection. The caller owns scheduling and must invoke
    /// this from a bounded worker context rather than a UI thread.
    pub fn poll_stable_executor(
        &mut self,
        observed_term: crate::deterministic::LeaseTerm,
        observed_fencing_token: u64,
        inputs: &[crate::shard_executor::RoutedCausalEvent],
    ) -> Result<crate::managed_stable_executor::ManagedStablePoll, String> {
        self.stable_executor
            .as_mut()
            .ok_or_else(|| "no stable executor is registered".to_owned())?
            .poll(observed_term, observed_fencing_token, inputs)
            .map_err(|error| error.to_string())
    }

    #[cfg(feature = "stable_executor_live")]
    /// Poll the registered stable runtime with a bounded sensory vector. The
    /// runtime's own lease/fencing evidence is supplied to the executor; a
    /// caller cannot substitute the legacy Runner's authority values.
    pub fn poll_stable_executor_sensory(
        &mut self,
        sensory: Option<&[i8]>,
    ) -> Result<crate::managed_stable_executor::ManagedStablePoll, String> {
        let runtime = self
            .stable_executor
            .as_mut()
            .ok_or_else(|| "no stable executor is registered".to_owned())?;
        let term = runtime.lease_term();
        let fencing_token = runtime.fencing_token();
        match sensory {
            Some(values) => runtime
                .poll_sensory(term, fencing_token, values)
                .map_err(|error| error.to_string()),
            None => runtime
                .drain(term, fencing_token)
                .map_err(|error| error.to_string()),
        }
    }

    #[cfg(feature = "stable_executor_live")]
    /// Admit one network causal envelope through the registered stable
    /// executor. The worker loop supplies the runtime's own term and fence;
    /// callers cannot substitute the legacy Runner authority.
    pub fn poll_stable_executor_envelope(
        &mut self,
        envelope: &crate::data_plane::CausalEnvelope,
    ) -> Result<crate::managed_stable_executor::ManagedStablePoll, String> {
        let runtime = self
            .stable_executor
            .as_mut()
            .ok_or_else(|| "no stable executor is registered".to_owned())?;
        let term = runtime.lease_term();
        let fencing_token = runtime.fencing_token();
        runtime
            .poll_envelope(envelope, term, fencing_token)
            .map_err(|error| error.to_string())
    }
}

#[cfg(feature = "replicated_durability")]
impl ManagedNetwork {
    /// Execute one managed-network step and publish its result through the
    /// durable owner before the caller exposes any distributed output.  The
    /// legacy Runner remains the biological kernel during migration, but its
    /// mutation is treated as staged state and is restored when durability or
    /// fencing rejects the commit.
    #[cfg(test)]
    fn step_and_commit_durable(
        &mut self,
        sensory: Option<&[i8]>,
        previous_channel_state: ManagedChannelState,
    ) -> Result<crate::runner::StepOut, String> {
        self.step_and_commit_durable_with_outbox(sensory, previous_channel_state, &[], None)
            .map(|(out, _)| out)
    }

    /// Step the compatibility biological kernel and publish the resulting
    /// snapshot together with all destination-scoped causal output in one
    /// recoverable durable transaction. The returned batches are exactly the
    /// batches recorded in the outbox; the caller only performs network I/O
    /// after this method succeeds.
    fn step_and_commit_durable_with_outbox(
        &mut self,
        sensory: Option<&[i8]>,
        previous_channel_state: ManagedChannelState,
        outbox_peers: &[String],
        consumed_sensory: Option<&ExternalSensoryFrameIdentity>,
    ) -> Result<(crate::runner::StepOut, Vec<SpikeBatch>), String> {
        #[cfg(feature = "stable_executor_live")]
        if self.stable_executor.is_some() {
            return Err(
                "stable executor is registered; use poll_stable_executor for authoritative work"
                    .to_owned(),
            );
        }
        let mut rollback_channel_state = previous_channel_state;
        let previous_runner = self
            .durable_owner
            .as_ref()
            .map(|_| {
                self.runner
                    .export_network_json()
                    .map_err(|error| error.to_string())
            })
            .transpose()?;

        // The Runner is only a working projection while the durable profile
        // is enabled. Always refresh it from the shard owner before running a
        // transition so a restart/rejoin or another authoritative apply
        // cannot be overwritten by a stale local vector state.
        if let Some(owner) = self.durable_owner.as_ref() {
            if let Some(snapshot) = owner
                .authoritative_snapshot()
                .map_err(|error| error.to_string())?
            {
                self.runner
                    .import_network_json(&snapshot)
                    .map_err(|error| error.to_string())?;
            }
            let channel_state = owner
                .authoritative_channel_state()
                .map_err(|error| error.to_string())?;
            rollback_channel_state = serde_json::from_str(&channel_state)
                .map_err(|error| format!("invalid durable channel state: {error}"))?;
            restore_channel_state(self, rollback_channel_state.clone());
        }

        self.ensure_fpaa_link();
        #[cfg(feature = "superdense_executor")]
        let out = self
            .step_with_superdense(sensory)
            .map_err(|error| error.to_string())?;
        #[cfg(not(feature = "superdense_executor"))]
        let out = if let Some(sensory) = sensory {
            self.runner.step(Some(sensory))
        } else {
            self.runner.step(None)
        };

        let batches = managed_spike_batches(self, out.t as i64);
        let mut durable_outbox = std::collections::BTreeMap::new();
        if !batches.is_empty() {
            let durable_batches = batches
                .iter()
                .map(|batch| crate::managed_durability::DurableCausalBatch {
                    layer_index: batch.layer_index,
                    step_index: batch.step_index,
                    is_backward: batch.is_backward,
                    spike_indices: batch.spike_indices.clone(),
                    aer_payload: batch.aer_payload.clone(),
                    aer_base: batch.aer_base,
                    membrane_v: batch.membrane_v.clone(),
                })
                .collect::<Vec<_>>();
            for peer in outbox_peers {
                durable_outbox.insert(peer.clone(), durable_batches.clone());
            }
        }

        if self.durable_owner.is_none() {
            return Ok((out, batches));
        }
        let snapshot = match self.runner.export_network_json() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if let Some(previous_runner) = previous_runner.as_ref() {
                    let _ = self.runner.import_network_json(previous_runner);
                }
                restore_channel_state(self, rollback_channel_state);
                return Err(error.to_string());
            }
        };
        let channel_state =
            match local_channel_state_json_after_sensory_step(self, consumed_sensory) {
                Ok(channel_state) => channel_state,
                Err(error) => {
                    if let Some(previous_runner) = previous_runner.as_ref() {
                        let _ = self.runner.import_network_json(previous_runner);
                    }
                    restore_channel_state(self, rollback_channel_state);
                    return Err(error);
                }
            };
        let owner = self
            .durable_owner
            .as_mut()
            .expect("durable owner was checked above");
        if let Err(error) = owner.commit_snapshot_with_channel_state_and_outbox(
            snapshot.as_bytes(),
            self.runner.t as u64,
            channel_state.as_bytes(),
            durable_outbox,
        ) {
            if let Some(previous_runner) = previous_runner.as_ref() {
                let _ = self.runner.import_network_json(previous_runner);
            }
            restore_channel_state(self, rollback_channel_state);
            return Err(error.to_string());
        }
        Ok((out, batches))
    }
}

/// Build the transport representation before durable publication. Keeping
/// this pure with respect to the managed network lets the commit intent record
/// the exact causal batches that correspond to the biological boundary.
fn managed_spike_batches(net: &ManagedNetwork, step_index: i64) -> Vec<SpikeBatch> {
    let ts_us = (net.runner.t_ms * 1000.0) as u64;
    let num_hidden = net.runner.net.num_hidden_layers as u32;
    let mut batches = Vec::new();
    // Publish the state produced by layers this worker actively owns. Warm
    // backup layers are not stepped by this Runner and cannot carry the causal
    // output of the active shard to its downstream owners.
    for &layer in &net.assigned_layers {
        if layer >= num_hidden {
            continue;
        }
        let layer_idx = layer as usize;
        if layer_idx >= net.runner.last_spk_h.len() {
            continue;
        }
        let layer_spikes: Vec<i8> = net.runner.last_spk_h[layer_idx].iter().copied().collect();
        // Graded cells release as a function of voltage, not spikes.
        let membrane_v = if net.runner.layer_boundary_carries_membrane(layer_idx) {
            net.runner.v_h[layer_idx]
                .as_slice()
                .map(crate::layer_shard::encode_membrane_v)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let exchange = encode_exchange(ts_us, 0, &layer_spikes);
        let indices = exchange.spike_indices;
        let mut aer_payload = exchange.aer_payload;
        if aer_payload.is_empty() {
            aer_payload.extend_from_slice(b"AER1");
            aer_payload.extend_from_slice(&ts_us.to_le_bytes());
        }
        batches.push(SpikeBatch {
            network_id: net.id.clone(),
            layer_index: layer,
            step_index,
            spike_indices: indices,
            is_backward: false,
            aer_payload,
            aer_base: 0,
            membrane_v,
        });
    }
    batches
}

/// Fingerprint of the biology carried by a `LoadNetwork` configuration payload.
///
/// Placement and deployment policy are control-plane metadata. They may be
/// rewritten while a worker is being moved, but changing them must not make
/// the worker re-import a snapshot and clear its live biological state.
/// Likewise, runtime counters (`t`, `t_ms`), a partial `layer_range` and the
/// `runtime_state` belong to the current owner, not to the biological
/// configuration being compared here.
///
/// The fingerprint never materialises a payload twice. `raw` hashes the
/// exact bytes in one pass, so a repeated command needs no decode at all. The
/// semantic parts hash the *typed* values: a decoded checkpoint is normalised
/// in place and serialised straight into a hasher (`streaming_json_hash`),
/// which replaces the previous decode + `serde_json::to_vec` copy of the
/// whole checkpoint (~693 MB for the FAFB connectome) with no allocation at
/// all. The same decoded checkpoint is then imported, so a real change costs
/// one decode in total.
///
/// Preloaded networks (`main.rs`) record the same three parts for the
/// configuration the orchestrator derives from the same files, so its first
/// `LoadNetwork` is recognised as identical instead of re-applied (29 Nov
/// 2026: a raw-bytes preload hash never matched, FAFB re-applied its config
/// on the first load and the worker was OOM-killed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigFingerprint {
    /// Hash of the exact payload bytes.
    pub raw: u64,
    /// Hash of the biological `NetworkConfig` with deployment metadata reset;
    /// for a checkpoint payload, its `net`.
    pub config: u64,
    /// For a checkpoint payload, the hash of the whole normalised checkpoint
    /// (weights, topology, presence, config). `None` for a bare config, which
    /// is applied over the current weights with `Runner::apply_config`.
    pub snapshot: Option<u64>,
}

impl ConfigFingerprint {
    /// Fingerprint recorded for a network preloaded from local startup files
    /// (`main.rs`): `raw` hashes the startup bytes, `config` is the
    /// configuration the orchestrator derives from the same files (deployment
    /// metadata is ignored), and `snapshot_hash` is the
    /// [`snapshot_fingerprint`] of the decoded checkpoint when the
    /// orchestrator will send it in full (`None` when it sends the
    /// configuration only).
    pub fn preloaded(raw: u64, config: &NetworkConfig, snapshot_hash: Option<u64>) -> Self {
        Self {
            raw,
            config: network_config_fingerprint(config),
            snapshot: snapshot_hash,
        }
    }

    /// Whether applying `incoming` after `self` would leave the biology as it
    /// is. A checkpoint replaces weights and state, so it must match the
    /// checkpoint that was applied; a bare config only has to match the
    /// configuration. Identical bytes always match.
    pub fn is_unchanged_by(&self, incoming: &ConfigFingerprint) -> bool {
        if self.raw == incoming.raw {
            return true;
        }
        match incoming.snapshot {
            Some(snapshot) => self.snapshot == Some(snapshot),
            None => self.config == incoming.config,
        }
    }

    /// Record `incoming` as applied without re-applying it: keep the
    /// semantic parts that describe the live state and remember the new raw
    /// bytes, so the next identical command takes the no-decode path.
    fn with_raw_of(self, incoming: &ConfigFingerprint) -> ConfigFingerprint {
        ConfigFingerprint {
            raw: incoming.raw,
            ..self
        }
    }
}

/// A `LoadNetwork` payload decoded exactly once, for both the fingerprint and
/// the import.
enum ConfigPayload {
    Snapshot(Box<crate::runner::Snapshot>),
    Config(Box<NetworkConfig>),
    Invalid(String),
}

/// `std::io::Write` sink that feeds a hasher; with a `BufWriter` in front,
/// serialising a value into it hashes the canonical JSON without allocating
/// the text.
struct HashWriter(std::collections::hash_map::DefaultHasher);

impl std::io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Hash the canonical (`serde_json`) form of `value` without building it.
/// `domain` separates the kinds of fingerprint. Only compared within one
/// process, so `DefaultHasher` (fixed keys) is sufficient.
fn streaming_json_hash<T: serde::Serialize + ?Sized>(domain: &[u8], value: &T) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(domain);
    let mut writer = std::io::BufWriter::with_capacity(64 * 1024, HashWriter(hasher));
    // Serialising plain data into an infallible sink cannot fail (non-finite
    // floats are written as `null`); a failure still yields a stable hash of
    // the prefix, which can only report a change, never hide one.
    let _ = serde_json::to_writer(&mut writer, value);
    let _ = std::io::Write::flush(&mut writer);
    let (sink, _) = writer.into_parts();
    sink.0.finish()
}

/// Hash of the exact payload bytes (single pass, no allocation).
pub fn raw_payload_hash(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(b"raw:");
    hasher.write(bytes);
    hasher.finish()
}

/// Hash of a network configuration with its deployment metadata reset.
pub fn network_config_fingerprint(config: &NetworkConfig) -> u64 {
    let mut normalized = config.clone();
    normalized.deployment = DeploymentConfig::default();
    streaming_json_hash(b"config:", &normalized)
}

/// Hash of a decoded checkpoint with its owner-local fields reset.
///
/// The checkpoint is normalised in place and restored before returning:
/// cloning a multi-GB checkpoint just to normalise it would double its
/// memory for the duration of the hash.
pub fn snapshot_fingerprint(snapshot: &mut crate::runner::Snapshot) -> u64 {
    let deployment = std::mem::take(&mut snapshot.net.deployment);
    let t = std::mem::take(&mut snapshot.t);
    let t_ms = std::mem::take(&mut snapshot.t_ms);
    let layer_range = snapshot.layer_range.take();
    let runtime_state = snapshot.runtime_state.take();
    let hash = streaming_json_hash(b"snapshot:", &*snapshot);
    snapshot.net.deployment = deployment;
    snapshot.t = t;
    snapshot.t_ms = t_ms;
    snapshot.layer_range = layer_range;
    snapshot.runtime_state = runtime_state;
    hash
}

/// Decode a `LoadNetwork` payload once and fingerprint the decoded value.
///
/// The checkpoint decoder reads straight from the borrowed bytes (metadata
/// pass, then the owned checkpoint), so there is no lossy `String` copy and
/// no `serde_json::Value` tree. Peak memory is the payload plus one decoded
/// checkpoint; the caller drops the payload before importing.
fn decode_config_payload(bytes: &[u8]) -> (ConfigFingerprint, ConfigPayload) {
    let raw = raw_payload_hash(bytes);
    match crate::runner::decode_snapshot_from_reader_with_profile_backfill(
        &mut std::io::Cursor::new(bytes),
    ) {
        Ok(mut snapshot) => {
            let config = network_config_fingerprint(&snapshot.net);
            let snapshot_hash = snapshot_fingerprint(&mut snapshot);
            (
                ConfigFingerprint {
                    raw,
                    config,
                    snapshot: Some(snapshot_hash),
                },
                ConfigPayload::Snapshot(Box::new(snapshot)),
            )
        }
        Err(snapshot_error) => match serde_json::from_slice::<NetworkConfig>(bytes) {
            Ok(config) => (
                ConfigFingerprint {
                    raw,
                    config: network_config_fingerprint(&config),
                    snapshot: None,
                },
                ConfigPayload::Config(Box::new(config)),
            ),
            Err(config_error) => (
                ConfigFingerprint {
                    raw,
                    // Domain-separated from every decoded config hash.
                    config: raw,
                    snapshot: None,
                },
                ConfigPayload::Invalid(format!(
                    "not a snapshot ({snapshot_error}) and not a network config ({config_error})"
                )),
            ),
        },
    }
}

/// Fingerprint `payload` on a blocking thread and, unless its bytes match
/// `recorded`, decode it once. The payload is consumed and freed on that
/// thread as soon as it has been decoded; a multi-GB decode never runs on (or
/// stalls) an async runtime thread.
async fn fingerprint_config_payload(
    payload: Vec<u8>,
    recorded: Option<ConfigFingerprint>,
) -> Result<(ConfigFingerprint, Option<ConfigPayload>), String> {
    tokio::task::spawn_blocking(move || {
        let raw = raw_payload_hash(&payload);
        if let Some(recorded) = recorded.filter(|recorded| recorded.raw == raw) {
            return (recorded, None);
        }
        let (fingerprint, decoded) = decode_config_payload(&payload);
        drop(payload);
        (fingerprint, Some(decoded))
    })
    .await
    .map_err(|error| format!("configuration decode task failed: {error}"))
}

/// Fingerprint of a `LoadNetwork` payload (decodes it once, then drops it).
#[cfg(test)]
fn config_payload_fingerprint(bytes: &[u8]) -> ConfigFingerprint {
    decode_config_payload(bytes).0
}

/// Streams the payload of a by-reference `LoadNetwork` command from the
/// orchestrator and checks that it reproduces the command's fingerprint.
async fn fetch_load_payload(
    client: &mut DistributedNeuromorphicClient<tonic::transport::Channel>,
    node_id: &str,
    command: &NetworkCommand,
) -> Result<Vec<u8>, String> {
    let mut request = Request::new(LoadPayloadRequest {
        node_id: node_id.to_owned(),
        network_id: command.network_id.clone(),
        load_fingerprint: command.load_fingerprint,
    });
    crate::node_auth::attach_node_metadata(&mut request, node_id)?;
    let stream = client
        .fetch_load_payload(request)
        .await
        .map_err(|status| format!("orchestrator refused the fetch: {status}"))?
        .into_inner();
    let payload = crate::load_payload::assemble(
        stream,
        command.payload_bytes,
        crate::load_payload::LOAD_PAYLOAD_IDLE_TIMEOUT,
    )
    .await?;
    // Hashing a checkpoint takes about a second per gigabyte: keep it off the
    // async workers.
    let layers = command.layers.clone();
    let redundant_layers = command.redundant_layers.clone();
    let depth = command.desired_aarnn_depth;
    let neuron_model = command.neuron_model.clone();
    let learning_rule = command.learning_rule.clone();
    let (payload, fingerprint) = tokio::task::spawn_blocking(move || {
        let fingerprint = network_load_command_fingerprint(
            &payload,
            &layers,
            &redundant_layers,
            depth,
            &neuron_model,
            &learning_rule,
        );
        (payload, fingerprint)
    })
    .await
    .map_err(|error| format!("load payload check failed: {error}"))?;
    if fingerprint != command.load_fingerprint {
        return Err(format!(
            "payload fingerprint {fingerprint} does not match the command's {}",
            command.load_fingerprint
        ));
    }
    Ok(payload)
}

fn network_load_command_fingerprint(
    config_json: &[u8],
    layers: &[u32],
    redundant_layers: &[u32],
    desired_aarnn_depth: u32,
    neuron_model: &str,
    learning_rule: &str,
) -> u64 {
    network_load_command_fingerprint_from_seed(
        network_load_command_fingerprint_seed(config_json),
        layers,
        redundant_layers,
        desired_aarnn_depth,
        neuron_model,
        learning_rule,
    )
}

/// Feeds one length-prefixed component into an FNV-1a state.
fn feed_load_command_fingerprint(fingerprint: &mut u64, bytes: &[u8]) {
    for byte in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
        *fingerprint ^= u64::from(*byte);
        *fingerprint = fingerprint.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// The fingerprint state after the command's payload, which is by far its
/// largest component. A held payload keeps it (`HeldNetworkPayload`), so a
/// placement pass does not hash the same checkpoint once per worker.
fn network_load_command_fingerprint_seed(config_json: &[u8]) -> u64 {
    // Fingerprint the exact command in one streaming pass. In particular, do
    // not decode a snapshot here: checkpoint payloads can be hundreds of MiB.
    // Length prefixes keep adjacent components unambiguous.
    let mut fingerprint = 0xcbf2_9ce4_8422_2325u64;
    feed_load_command_fingerprint(&mut fingerprint, config_json);
    fingerprint
}

fn network_load_command_fingerprint_from_seed(
    seed: u64,
    layers: &[u32],
    redundant_layers: &[u32],
    desired_aarnn_depth: u32,
    neuron_model: &str,
    learning_rule: &str,
) -> u64 {
    let mut fingerprint = seed;
    let mut feed = |bytes: &[u8]| feed_load_command_fingerprint(&mut fingerprint, bytes);
    feed(
        &layers
            .iter()
            .flat_map(|layer| layer.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    feed(
        &redundant_layers
            .iter()
            .flat_map(|layer| layer.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    feed(&desired_aarnn_depth.to_le_bytes());
    feed(neuron_model.as_bytes());
    feed(learning_rule.as_bytes());
    fingerprint
}

#[cfg(feature = "replicated_durability")]
pub fn open_managed_durability(
    network_id: &str,
    node_id: &str,
    runner: &mut Runner,
) -> Option<crate::managed_durability::ManagedDurability> {
    let Some(root) = crate::managed_durability::configured_root() else {
        return None;
    };
    let warm_root = crate::managed_durability::configured_warm_root();
    let lease = match crate::managed_durability::configured_shard_lease(network_id, node_id) {
        Ok(lease) => lease,
        Err(error) => {
            nm_err!(
                "[error] Durable owner for network {} on node {} has no valid persisted lease: {}",
                network_id,
                node_id,
                error
            );
            return None;
        }
    };
    let term = lease
        .as_ref()
        .map(|lease| lease.term)
        .or_else(|| {
            std::env::var("NM_LEASE_TERM")
                .ok()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(LeaseTerm::INITIAL);
    let mut owner = match crate::managed_durability::ManagedDurability::open(
        root,
        network_id,
        node_id,
        runner,
        term,
        warm_root.as_deref(),
    ) {
        Ok(owner) => owner,
        Err(error) => {
            nm_err!(
                "[error] Durable owner for network {} on node {} could not open: {}",
                network_id,
                node_id,
                error
            );
            return None;
        }
    };
    if let Some(lease) = lease {
        if lease.fencing_token != lease.term.raw() {
            nm_err!(
                "[error] Durable owner for network {} received an invalid fencing token",
                network_id
            );
            return None;
        }
        owner.set_fencing_token(lease.fencing_token);
    }
    match crate::managed_durability::configured_replicated_authority() {
        Ok(Some((replicas, members))) => owner.bind_replicated_authority(replicas, members),
        Ok(None) => match crate::managed_durability::configured_authority() {
            Ok(Some((path, members))) => owner.bind_persisted_authority(path, members),
            Ok(None) => {}
            Err(error) => {
                nm_err!(
                    "[error] Durable owner for network {} has invalid authority configuration: {}",
                    network_id,
                    error
                );
                return None;
            }
        },
        Err(error) => {
            nm_err!(
                "[error] Durable owner for network {} has invalid authority configuration: {}",
                network_id,
                error
            );
            return None;
        }
    }
    {
        if let Ok(Some(snapshot)) = owner.recovered_snapshot() {
            if let Err(error) = runner.import_network_json(&snapshot) {
                nm_err!(
                    "[error] Durable owner for network {} recovered an invalid runner snapshot: {}",
                    network_id,
                    error
                );
                return None;
            }
        }
        Some(owner)
    }
}

struct SpikeStreamHandle {
    tx: mpsc::Sender<SpikeBatch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpikeTransportMethod {
    Mpi,
    PersistentStream,
    BurstStream,
}

impl SpikeTransportMethod {
    fn as_str(self) -> &'static str {
        match self {
            SpikeTransportMethod::Mpi => "mpi",
            SpikeTransportMethod::PersistentStream => "persistent-grpc-stream",
            SpikeTransportMethod::BurstStream => "burst-grpc-stream",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct SpikeTransportStats {
    preferred: Option<SpikeTransportMethod>,
    mpi_ewma_us: Option<f64>,
    stream_ewma_us: Option<f64>,
    burst_ewma_us: Option<f64>,
    mpi_fail_streak: u32,
    stream_fail_streak: u32,
    burst_fail_streak: u32,
}

pub struct NodeState {
    pub node_id: String,
    pub networks: HashMap<String, Arc<RwLock<ManagedNetwork>>>,
    /// Bounded input state is indexed separately so workers and clients do not
    /// need to acquire a Runner lock merely to inspect or admit sensory data.
    sensory_ingress_mailboxes: HashMap<String, ExternalSensoryIngressHandle>,
    /// Explicitly registered partial stable-shard workers. Registration is
    /// an embedding seam: discovery and placement observations never create
    /// an executor or grant it writer authority.
    pub partial_shard_runtimes: HashMap<
        String,
        Arc<tokio::sync::Mutex<crate::managed_partial_shard_runtime::ManagedPartialShardRuntime>>,
    >,
    pub workspace_bindings: HashMap<String, NetworkWorkspaceBinding>,
    pub peers: HashMap<String, String>, // node_id -> address
    pub network_peers: HashMap<String, Vec<String>>, // network_id -> node ids
    /// Orchestrator-discovered direct I/O bridge for each cluster network.
    /// The orchestrator supplies this route, while external frame payloads
    /// travel directly to the selected bridge.
    pub network_sensory_ingress_node: HashMap<String, String>,
    pub peer_last_seen: HashMap<String, std::time::Instant>,
    pub clients: HashMap<
        String,
        proto::distributed_neuromorphic_client::DistributedNeuromorphicClient<
            tonic::transport::Channel,
        >,
    >,
    pub _orchestrator_addr: Option<String>,
    pub is_orchestrator: bool,
    spike_streams: HashMap<String, SpikeStreamHandle>,
    spike_stream_backoff: HashMap<String, std::time::Instant>,
    spike_drop_counts: HashMap<String, u64>,
    /// Serialises durable outbox reservation and acknowledgement of each
    /// causal batch. A sender must not append the same peer concurrently.
    causal_send_guard: std::sync::Arc<tokio::sync::Mutex<()>>,
    spike_transport_stats: HashMap<String, SpikeTransportStats>,
    #[cfg(feature = "openmpi")]
    mpi_receiver_started: bool,

    // Cluster-wide status (only relevant if is_orchestrator)
    pub nodes: HashMap<String, NodeStatus>,
    pub network_registry: HashMap<String, NetworkStatus>,
    /// When each network's current primary (the node holding most of its
    /// layers) first appeared in its distribution. A primary that has not yet
    /// reported the network is only treated as stale after a load grace, so a
    /// newly assigned owner can finish loading before placement replans.
    primary_assigned_at: HashMap<String, (String, std::time::Instant)>,
    /// Networks that have crossed into the stable-worker profile. This marker
    /// remains after a worker disappears so the legacy layer scheduler cannot
    /// silently reacquire the brain without an explicit migration transaction.
    pub stable_network_ids: HashSet<String>,
    pub network_snapshots: NetworkSnapshots,
    /// Monotonic control-plane epochs for asynchronous consistent cuts. This
    /// is coordination metadata, not biological time.
    pub consistent_cut_epochs: HashMap<String, u64>,
    pub network_runtime_metrics: HashMap<String, HashMap<String, NetworkResources>>,
    /// Scheduler-authored fingerprint for the exact load command each
    /// distributed worker is expected to have applied. Heartbeat presence
    /// alone is not sufficient evidence for sensory ingress readiness.
    network_expected_load_fingerprints: HashMap<String, HashMap<String, u64>>,
    /// Last successfully applied legacy load command fingerprint per local
    /// network. Reported in NetworkResources so the orchestrator can avoid
    /// retransmitting an unchanged large snapshot without mistaking a changed
    /// snapshot for a ready assignment.
    pub network_load_fingerprints: HashMap<String, u64>,
    /// Networks a worker built from its own startup files before the
    /// orchestrator placed them (see [`NodeState::insert_provisional_network`]).
    /// Such a copy carries the cluster network's id but not its state or
    /// placement, so it must not answer as the owner of the sensory or output
    /// stage. Cleared once a LoadNetwork for the network has been applied.
    pub provisional_networks: HashSet<String>,
    pub last_heartbeat: HashMap<String, std::time::Instant>,
    pub pending_commands: HashMap<String, Vec<PendingCommand>>, // node_id -> commands
    /// Idempotently remembered activation results. A worker may replay a
    /// result when the heartbeat response was lost; retaining the bounded
    /// result lets the orchestrator acknowledge that replay without making
    /// the worker resurrect a completed command.
    pub stable_activation_results: HashMap<(String, String), NetworkCommandResult>,
    last_deployment_transition: HashMap<String, DeploymentTransitionRecord>,

    // Local GA status (for reporting to orchestrator)
    pub ga_running: bool,
    pub ga_generation: u32,
    pub ga_best_fitness: f64,
    pub ga_best_config_json: String,
    pub ga_evaluating: bool,
    pub ga_eval_progress: f32,
    pub ga_total_evaluations: u64,
    pub ga_active_eval_seed: u64,
    pub ga_inflight_by_peer: HashMap<String, usize>,

    /// Worker: networks whose automatic depth reduction the orchestrator's
    /// capacity policy holds, and when that list last arrived.
    pub aarnn_depth_hold: Option<DepthHold>,
    /// Orchestrator: capacity policy state (crate::autoscale).
    pub capacity: CapacityState,
    /// Orchestrator: networks whose snapshot it does not hold (too large;
    /// workers preload the file). They are placed only on workers that
    /// report them: any other worker would receive a bare configuration
    /// and build an empty network in place of the connectome.
    pub preload_only_networks: HashSet<String>,
}

/// Orchestrator-side capacity policy state.
#[derive(Default)]
pub struct CapacityState {
    pub policy: crate::autoscale::CapacityPolicy,
    /// Single-target networks the policy moved, pinned to their new node.
    pub placement_override: HashMap<String, String>,
    /// When each network last changed node.
    pub placed_at: HashMap<String, std::time::Instant>,
    /// Per (network, node): the step and cumulative compute counters at the
    /// previous policy tick, and the mean step compute since then.
    pub compute_windows: HashMap<(String, String), ComputeWindow>,
    /// The policy acts (enabled, not a dry run): every network's depth is
    /// held unless the policy permitted it to fall.
    pub hold_all: bool,
}

/// Mean step computation of one network on one node between two policy
/// ticks (cumulative compute over steps). The heartbeat's moving average is
/// sampled at random points of a spiky series (a few long morphology or
/// growth steps among short ones) and over-states the load several times;
/// the windowed mean does not.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComputeWindow {
    pub steps: u64,
    pub compute_ms_total: f64,
    pub mean_ms: Option<f32>,
}

impl ComputeWindow {
    /// Fold in new counters; a counter that went back (reload, reset)
    /// restarts the window.
    pub fn update(&mut self, steps: u64, compute_ms_total: f64) {
        if steps > self.steps && compute_ms_total >= self.compute_ms_total && self.steps > 0 {
            self.mean_ms = Some(
                ((compute_ms_total - self.compute_ms_total) / (steps - self.steps) as f64) as f32,
            );
        } else if steps < self.steps {
            self.mean_ms = None;
        }
        if steps != self.steps || steps == 0 {
            self.steps = steps;
            self.compute_ms_total = compute_ms_total;
        }
    }
}

/// A depth hold list older than this is ignored (the orchestrator is gone
/// or no longer runs the policy); the worker's controller decides again.
const AARNN_DEPTH_HOLD_TTL: Duration = Duration::from_secs(30);

/// The orchestrator's depth hold as a worker last received it.
#[derive(Clone, Debug)]
pub struct DepthHold {
    /// Networks held by name.
    pub networks: HashSet<String>,
    /// Hold every network except the permitted ones (the capacity policy is
    /// on: depth falls only when the policy permits it).
    pub all: bool,
    /// Networks whose depth the policy has permitted to fall.
    pub permitted: HashSet<String>,
    pub at: std::time::Instant,
}

/// Whether a network's automatic depth reduction must wait. A fresh hold
/// from the orchestrator decides; without one (before the first heartbeat
/// response, or after the lease ran out) the worker's default decides
/// (`NM_AARNN_DEPTH_HOLD_DEFAULT=1`: hold, so no depth falls from the first
/// step until the policy permits it).
fn depth_hold_active(hold: Option<&DepthHold>, network_id: &str, default_hold: bool) -> bool {
    match hold.filter(|hold| hold.at.elapsed() < AARNN_DEPTH_HOLD_TTL) {
        Some(hold) if hold.all => !hold.permitted.contains(network_id),
        Some(hold) => hold.networks.contains(network_id),
        None => default_hold,
    }
}

fn depth_hold_default() -> bool {
    static DEFAULT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEFAULT.get_or_init(|| env_flag("NM_AARNN_DEPTH_HOLD_DEFAULT").unwrap_or(false))
}

impl NodeState {
    /// Whether the orchestrator currently holds this network's depth.
    pub fn aarnn_depth_held(&self, network_id: &str) -> bool {
        depth_hold_active(
            self.aarnn_depth_hold.as_ref(),
            network_id,
            depth_hold_default(),
        )
    }

    /// Register a local managed brain together with its independently locked
    /// sensory ingress metadata. Callers should use this instead of inserting
    /// directly into `networks`, which would leave the dashboard and RPC
    /// bridge without the brain's sensory contract.
    pub fn insert_managed_network(&mut self, network_id: String, mut network: ManagedNetwork) {
        lock_external_sensory_ingress(&network.external_sensory_ingress)
            .sync_network_metadata(&network);
        self.sensory_ingress_mailboxes
            .insert(network_id.clone(), network.external_sensory_ingress.clone());
        self.networks
            .insert(network_id, Arc::new(RwLock::new(network)));
    }

    /// Register a network that a worker preloaded from its local startup
    /// files (`--network`/`--config`) before joining the orchestrator. The
    /// preload claims every layer so it can run while the worker waits, but
    /// it is not the cluster's network until the orchestrator's LoadNetwork
    /// is applied: a restarted worker that has not received its assignment
    /// would otherwise report its fresh startup network as the brain's
    /// output owner.
    pub fn insert_provisional_network(&mut self, network_id: String, network: ManagedNetwork) {
        self.provisional_networks.insert(network_id.clone());
        self.insert_managed_network(network_id, network);
    }

    pub fn prune_peer_maps(&mut self, now: std::time::Instant, ttl: Duration) {
        self.peer_last_seen
            .retain(|_, last| now.duration_since(*last) <= ttl);
        self.peers
            .retain(|node_id, _| self.peer_last_seen.contains_key(node_id));
        for peers in self.network_peers.values_mut() {
            peers.retain(|node_id| self.peers.contains_key(node_id) && node_id != &self.node_id);
        }
        self.network_peers.retain(|_, peers| !peers.is_empty());
    }

    fn choose_spike_transport(
        &self,
        key: &str,
        has_stream: bool,
        has_mpi: bool,
    ) -> SpikeTransportMethod {
        let mut available = vec![SpikeTransportMethod::BurstStream];
        if has_stream {
            available.push(SpikeTransportMethod::PersistentStream);
        }
        if has_mpi {
            available.push(SpikeTransportMethod::Mpi);
        }

        let Some(stats) = self.spike_transport_stats.get(key) else {
            return if has_mpi {
                SpikeTransportMethod::Mpi
            } else if has_stream {
                SpikeTransportMethod::PersistentStream
            } else {
                SpikeTransportMethod::BurstStream
            };
        };

        let fail_streak = |m: SpikeTransportMethod| -> u32 {
            match m {
                SpikeTransportMethod::Mpi => stats.mpi_fail_streak,
                SpikeTransportMethod::PersistentStream => stats.stream_fail_streak,
                SpikeTransportMethod::BurstStream => stats.burst_fail_streak,
            }
        };
        let ewma = |m: SpikeTransportMethod| -> Option<f64> {
            match m {
                SpikeTransportMethod::Mpi => stats.mpi_ewma_us,
                SpikeTransportMethod::PersistentStream => stats.stream_ewma_us,
                SpikeTransportMethod::BurstStream => stats.burst_ewma_us,
            }
        };

        let viable: Vec<SpikeTransportMethod> = available
            .iter()
            .copied()
            .filter(|m| fail_streak(*m) < SPIKE_FAILOVER_STREAK)
            .collect();
        let candidates: Vec<SpikeTransportMethod> = if viable.is_empty() {
            available.clone()
        } else {
            viable
        };

        if let Some(pref) = stats.preferred {
            if candidates.contains(&pref) && fail_streak(pref) < SPIKE_FAILOVER_STREAK {
                return pref;
            }
        }

        let mut best_method = None;
        let mut best_ewma = f64::MAX;
        for method in &candidates {
            if let Some(sample) = ewma(*method) {
                if sample < best_ewma {
                    best_ewma = sample;
                    best_method = Some(*method);
                }
            }
        }
        if let Some(best) = best_method {
            return best;
        }

        if candidates.contains(&SpikeTransportMethod::Mpi) {
            SpikeTransportMethod::Mpi
        } else if candidates.contains(&SpikeTransportMethod::PersistentStream) {
            SpikeTransportMethod::PersistentStream
        } else {
            SpikeTransportMethod::BurstStream
        }
    }

    fn record_spike_transport_success(
        &mut self,
        key: &str,
        method: SpikeTransportMethod,
        elapsed: Duration,
    ) {
        fn update_ewma(slot: &mut Option<f64>, sample_us: f64) {
            if let Some(cur) = slot {
                *cur = (*cur * (1.0 - SPIKE_LATENCY_EWMA_ALPHA))
                    + (sample_us * SPIKE_LATENCY_EWMA_ALPHA);
            } else {
                *slot = Some(sample_us);
            }
        }

        let sample_us = elapsed.as_micros() as f64;
        let stats = self
            .spike_transport_stats
            .entry(key.to_string())
            .or_default();
        let prev_pref = stats.preferred;

        match method {
            SpikeTransportMethod::Mpi => {
                stats.mpi_fail_streak = 0;
                update_ewma(&mut stats.mpi_ewma_us, sample_us);
            }
            SpikeTransportMethod::PersistentStream => {
                stats.stream_fail_streak = 0;
                update_ewma(&mut stats.stream_ewma_us, sample_us);
            }
            SpikeTransportMethod::BurstStream => {
                stats.burst_fail_streak = 0;
                update_ewma(&mut stats.burst_ewma_us, sample_us);
            }
        }

        let mut best = (
            SpikeTransportMethod::BurstStream,
            stats.burst_ewma_us.unwrap_or(f64::MAX),
        );
        let stream_ewma = stats.stream_ewma_us.unwrap_or(f64::MAX);
        if stream_ewma < best.1 {
            best = (SpikeTransportMethod::PersistentStream, stream_ewma);
        }
        let mpi_ewma = stats.mpi_ewma_us.unwrap_or(f64::MAX);
        if mpi_ewma < best.1 {
            best = (SpikeTransportMethod::Mpi, mpi_ewma);
        }
        if best.1.is_finite() {
            stats.preferred = Some(best.0);
        } else {
            stats.preferred = Some(method);
        }

        if prev_pref != stats.preferred {
            nm_log!(
                "[info] Spike transport switched for {} -> {}",
                key,
                stats.preferred.unwrap_or(method).as_str()
            );
        }
    }

    fn record_spike_transport_failure(&mut self, key: &str, method: SpikeTransportMethod) {
        let stats = self
            .spike_transport_stats
            .entry(key.to_string())
            .or_default();
        match method {
            SpikeTransportMethod::Mpi => {
                stats.mpi_fail_streak = stats.mpi_fail_streak.saturating_add(1);
                if stats.mpi_fail_streak >= SPIKE_FAILOVER_STREAK {
                    stats.preferred = Some(if stats.stream_fail_streak < SPIKE_FAILOVER_STREAK {
                        SpikeTransportMethod::PersistentStream
                    } else {
                        SpikeTransportMethod::BurstStream
                    });
                }
            }
            SpikeTransportMethod::PersistentStream => {
                stats.stream_fail_streak = stats.stream_fail_streak.saturating_add(1);
                if stats.stream_fail_streak >= SPIKE_FAILOVER_STREAK {
                    stats.preferred = Some(if stats.mpi_fail_streak < SPIKE_FAILOVER_STREAK {
                        SpikeTransportMethod::Mpi
                    } else {
                        SpikeTransportMethod::BurstStream
                    });
                }
            }
            SpikeTransportMethod::BurstStream => {
                stats.burst_fail_streak = stats.burst_fail_streak.saturating_add(1);
                if stats.burst_fail_streak >= SPIKE_FAILOVER_STREAK {
                    stats.preferred = Some(if stats.mpi_fail_streak < SPIKE_FAILOVER_STREAK {
                        SpikeTransportMethod::Mpi
                    } else {
                        SpikeTransportMethod::PersistentStream
                    });
                }
            }
        }
    }

    fn record_spike_drop(&mut self, key: &str, count: u64) {
        let entry = self.spike_drop_counts.entry(key.to_string()).or_insert(0);
        *entry = entry.saturating_add(count);
    }
}

#[derive(Clone)]
pub struct DistributedNode {
    pub state: Arc<RwLock<NodeState>>,
    pub system: Arc<RwLock<System>>,
    /// Best-effort snapshots for heartbeat reporting. A network worker holds
    /// its write lock while advancing a biological step; control-plane
    /// heartbeats must use the last completed snapshot rather than wait for
    /// that step and disappear from orchestrator membership.
    network_resource_cache: Arc<std::sync::RwLock<HashMap<String, ManagedNetworkResourceSnapshot>>>,
    /// Serializes placement passes so heartbeats can request work without
    /// stacking redundant rebalances behind a slow planner pass.
    rebalance_gate: Arc<tokio::sync::Mutex<()>>,
    /// Admits one full network snapshot export at a time per process. An
    /// export holds a complete copy of the network plus its JSON text (GBs
    /// for a connectome-scale network), and the blocking task keeps running
    /// after its client times out. The orchestrator UI retried a FAFB
    /// snapshot every ~11 s with a 10 s timeout, so exports piled up until
    /// the worker was OOM-killed (29 Nov 2026). Waiting requests stay
    /// cancellable; only the running export holds the permit.
    snapshot_export_gate: Arc<tokio::sync::Semaphore>,
    /// The orchestrator's relay queues of received spike batches, one per
    /// target node (see [`SpikeRelayTarget`]).
    spike_relay_queues: Arc<std::sync::Mutex<HashMap<String, SpikeRelayTarget>>>,
    /// Relayed batches refused by a full per-target queue.
    spike_relays_dropped: Arc<std::sync::atomic::AtomicU64>,
    /// Node-owned management dispatch registry. Keeping this handle on the
    /// node makes live-runtime registration explicit and prevents `main` from
    /// accidentally creating a registry disconnected from worker state.
    migration_executor_registry: crate::migration_executor::MigrationExecutorRegistry,
    /// Node-scoped stable-shard data-plane receivers. The registry starts
    /// empty and only an explicit bootstrap or migration handoff can add a
    /// durable receiver; network discovery and placement telemetry never do.
    stable_shard_data_plane: crate::stable_shard_transport::StableShardDataPlaneService,
    /// Control-plane metadata for explicitly bootstrapped partial workers.
    /// These maps do not own executor state or grant writer authority.
    stable_worker_networks: Arc<std::sync::RwLock<BTreeMap<crate::deterministic::BrainId, String>>>,
    stable_worker_limits:
        Arc<std::sync::RwLock<BTreeMap<crate::deterministic::BrainId, (u32, u32)>>>,
    /// Idempotency records for orchestrator-issued worker activation
    /// commands. The durable receiver remains the authority after a
    /// successful activation; this short-lived map only prevents heartbeat
    /// retries from reopening the same worker in one process.
    stable_worker_operations: Arc<std::sync::RwLock<BTreeMap<String, (u64, String)>>>,
    tracey_probe: Option<TraceyStatusProbe>,
    /// Optional orchestrator-side audit hook. It is installed by the
    /// management adapter and receives only validated worker results; the
    /// worker never receives the callback or a registry handle.
    stable_activation_result_handler: Arc<std::sync::RwLock<Option<StableActivationResultHandler>>>,
    /// Optional orchestrator-side placement evidence hook. Registrations have
    /// already passed wire-shape, identity and committed-ack validation before
    /// this callback is scheduled outside the heartbeat lock.
    stable_worker_registration_handler:
        Arc<std::sync::RwLock<Option<StableWorkerRegistrationHandler>>>,
}

/// A snapshot captured after an authoritative step commit.  The JSON is
/// owned before it enters the queue, so filesystem publication never reads a
/// live Runner or holds a network lock.
struct WorkspaceAutosaveJob {
    binding: NetworkWorkspaceBinding,
    snapshot_json: String,
    committed_step: u64,
}

struct NetworkWorkerHandles {
    network: Arc<RwLock<ManagedNetwork>>,
    sensory_ingress: ExternalSensoryIngressHandle,
    worker: tokio::task::JoinHandle<()>,
    output: tokio::task::JoinHandle<()>,
    autosave: tokio::task::JoinHandle<()>,
}

/// Exit status of a node whose network worker panicked (EX_SOFTWARE).
pub const EXIT_WORKER_PANICKED: i32 = 70;

/// Take out the workers whose task has ended. One that ended normally (its
/// network was unloaded or replaced, or its output queue closed) is started
/// again by the supervisor while its network is still hosted. Returns the
/// ones that panicked, with the panic messages.
///
/// A panicked worker cannot be resumed: the panic left its network
/// half-stepped. If the node kept heartbeating it, the orchestrator would
/// never move the network's layers and the network would stall (7 Dec 2026:
/// the shared brain on qc02 and qc03, until the nodes were restarted by
/// hand). The supervisor therefore unloads that network alone, so the
/// orchestrator sees it vanish and places it again, while co-resident
/// networks keep running. `NM_EXIT_ON_NETWORK_PANIC=1` restores the former
/// whole-node exit ([`EXIT_WORKER_PANICKED`]).
async fn reap_finished_workers(
    workers: &mut HashMap<String, NetworkWorkerHandles>,
) -> Vec<(String, String)> {
    let finished: Vec<String> = workers
        .iter()
        .filter(|(_, handles)| handles.worker.is_finished())
        .map(|(network_id, _)| network_id.clone())
        .collect();
    let mut panicked = Vec::new();
    for network_id in finished {
        let Some(handles) = workers.remove(&network_id) else {
            continue;
        };
        match handles.worker.await {
            Err(error) if error.is_panic() => {
                panicked.push((network_id, panic_message(error.into_panic())));
                handles.output.abort();
                handles.autosave.abort();
            }
            _ => {
                let _ = handles.output.await;
                let _ = handles.autosave.await;
            }
        }
    }
    panicked
}

/// Per-network compute threads (`NM_NETWORK_THREAD_POOLS=1`): each network
/// runs its step in its own Rayon pool (`NM_NETWORK_THREADS` threads, default
/// the process's CPU count) instead of the process-wide pool. In the shared
/// pool a heavy network's parallel jobs queue ahead of a light network's, so
/// the light one waits behind them many times per step (measured: a 302-cell
/// network slowed 50-fold beside a 2,032-cell one on the same worker). With
/// a pool each, the operating system shares the CPUs between the networks'
/// threads instead.
#[cfg(feature = "parallel")]
fn network_thread_pool(network_id: &str) -> Option<rayon::ThreadPool> {
    if !env_flag("NM_NETWORK_THREAD_POOLS").unwrap_or(false) {
        return None;
    }
    let threads = network_thread_count(
        &std::env::var("NM_NETWORK_THREADS").unwrap_or_default(),
        network_id,
    )
    .unwrap_or_else(rayon::current_num_threads);
    let short: String = network_id.chars().take(8).collect();
    match rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |index| format!("nm-{short}-{index}"))
        .build()
    {
        Ok(pool) => {
            nm_log!(
                "[info] Network {} computes in its own pool of {} threads",
                network_id,
                threads
            );
            Some(pool)
        }
        Err(error) => {
            nm_err!(
                "[warn] Network {} keeps the shared pool: {}",
                network_id,
                error
            );
            None
        }
    }
}

/// `NM_NETWORK_THREADS`: `N` for every network, or `id=N` entries with an
/// optional bare `N` default (`celegans=1,4`). With one thread the whole
/// step runs on the thread the Runner seeds, so parallel sections no longer
/// draw from unseeded worker-thread generators.
fn network_thread_count(spec: &str, network_id: &str) -> Option<usize> {
    let mut default = None;
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        match entry.split_once('=') {
            Some((id, n)) if id.trim() == network_id => {
                return n.trim().parse().ok().filter(|n| *n > 0);
            }
            Some(_) => {}
            None => default = entry.parse().ok().filter(|n: &usize| *n > 0),
        }
    }
    default
}

#[cfg(feature = "parallel")]
fn in_network_pool<R: Send>(
    pool: Option<&rayon::ThreadPool>,
    step: impl FnOnce() -> R + Send,
) -> R {
    match pool {
        Some(pool) => pool.install(step),
        None => step(),
    }
}

#[cfg(not(feature = "parallel"))]
enum NoPool {}

#[cfg(not(feature = "parallel"))]
fn in_network_pool<R>(_pool: Option<&NoPool>, step: impl FnOnce() -> R) -> R {
    step()
}

/// Opt-in fault injection for isolation tests: the named network's worker
/// panics when it is about to compute a step. `NM_FAULT_PANIC_AT=network:step`
/// fires at that step; `NM_FAULT_PANIC_FILE=path` fires once when that file
/// appears and holds the network id (the file is removed). Inert unless set.
fn fault_panic_due(network_id: &str, step: usize) -> bool {
    static AT: std::sync::OnceLock<Option<(String, usize)>> = std::sync::OnceLock::new();
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let at = AT.get_or_init(|| {
        let raw = std::env::var("NM_FAULT_PANIC_AT").ok()?;
        let (network, step) = raw.trim().rsplit_once(':')?;
        Some((network.trim().to_owned(), step.trim().parse().ok()?))
    });
    if at
        .as_ref()
        .is_some_and(|(network, at)| network == network_id && *at == step)
    {
        return true;
    }
    let Some(path) = FILE
        .get_or_init(|| {
            std::env::var_os("NM_FAULT_PANIC_FILE")
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from)
        })
        .as_ref()
    else {
        return false;
    };
    match std::fs::read_to_string(path) {
        Ok(content) if content.trim() == network_id => std::fs::remove_file(path).is_ok(),
        _ => false,
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

#[derive(Clone, Default)]
struct ManagedNetworkResourceSnapshot {
    network: NetworkResources,
    redundant_neurons: u64,
    current_depth: u32,
    desired_depth: u32,
    desired_dt: f64,
}

fn managed_network_resource_snapshot(
    network: &ManagedNetwork,
    load_fingerprint: u64,
) -> ManagedNetworkResourceSnapshot {
    let reported_layers =
        reported_layers_for_resources(&network.assigned_layers, &network.redundant_layers);
    let mut layer_neuron_counts = HashMap::new();
    let mut total_neurons = 0u64;
    let mut redundant_neurons = 0u64;

    for layer in reported_layers {
        let size = if (layer as usize) < network.runner.net.num_hidden_layers {
            network.runner.layer_size(layer as usize) as u64
        } else if network.runner.net.io_channels_are_biological
            && (layer as usize) == network.runner.net.num_hidden_layers
        {
            network.runner.net.num_output_neurons as u64
        } else {
            0
        };
        layer_neuron_counts.insert(layer, size);
        if network.assigned_layers.contains(&layer) {
            total_neurons += size;
            if network.redundant_layers.contains(&layer) {
                redundant_neurons += size;
            }
        }
    }

    ManagedNetworkResourceSnapshot {
        network: NetworkResources {
            num_neurons: total_neurons,
            layer_neuron_counts,
            avg_step_time_ms: network.avg_step_time_ms,
            load_fingerprint,
            compute_ms: network.capacity.compute_ewma_ms,
            current_aarnn_depth: network.runner.net.aarnn_layer_depth as u32,
            desired_aarnn_depth: network.desired_aarnn_depth,
            steps: network.runner.t as u64,
            compute_ms_total: network.capacity.compute_ms_total,
            depth_reductions: network.capacity.depth_reductions,
            depth_holds: network.capacity.depth_holds,
            playing: network.playing,
        },
        redundant_neurons,
        current_depth: network.runner.net.aarnn_layer_depth as u32,
        desired_depth: network.desired_aarnn_depth,
        desired_dt: network.runner.lif.dt,
    }
}

fn bounded_worker_queue_capacity(name: &str, default: usize, maximum: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
        .min(maximum)
}

pub type StableActivationResultHandler = Arc<dyn Fn(NetworkCommandResult) + Send + Sync>;
pub type StableWorkerRegistrationHandler =
    Arc<dyn Fn(String, StableWorkerRegistration) + Send + Sync>;

impl DistributedNode {
    pub fn new(node_id: String, is_orchestrator: bool) -> Self {
        let stable_shard_data_plane =
            crate::stable_shard_transport::StableShardDataPlaneService::empty(node_id.clone());
        Self {
            state: Arc::new(RwLock::new(NodeState {
                node_id,
                networks: HashMap::new(),
                sensory_ingress_mailboxes: HashMap::new(),
                partial_shard_runtimes: HashMap::new(),
                workspace_bindings: load_workspace_bindings_from_env(),
                peers: HashMap::new(),
                network_peers: HashMap::new(),
                network_sensory_ingress_node: HashMap::new(),
                peer_last_seen: HashMap::new(),
                clients: HashMap::new(),
                _orchestrator_addr: None,
                is_orchestrator,
                spike_streams: HashMap::new(),
                spike_stream_backoff: HashMap::new(),
                spike_drop_counts: HashMap::new(),
                causal_send_guard: std::sync::Arc::new(tokio::sync::Mutex::new(())),
                spike_transport_stats: HashMap::new(),
                #[cfg(feature = "openmpi")]
                mpi_receiver_started: false,
                nodes: HashMap::new(),
                network_registry: HashMap::new(),
                primary_assigned_at: HashMap::new(),
                stable_network_ids: HashSet::new(),
                network_snapshots: NetworkSnapshots::default(),
                consistent_cut_epochs: HashMap::new(),
                network_runtime_metrics: HashMap::new(),
                network_expected_load_fingerprints: HashMap::new(),
                network_load_fingerprints: HashMap::new(),
                provisional_networks: HashSet::new(),
                last_heartbeat: HashMap::new(),
                pending_commands: HashMap::new(),
                stable_activation_results: HashMap::new(),
                last_deployment_transition: HashMap::new(),
                ga_running: false,
                ga_generation: 0,
                ga_best_fitness: 0.0,
                ga_best_config_json: String::new(),
                ga_evaluating: false,
                ga_eval_progress: 0.0,
                ga_total_evaluations: 0,
                ga_active_eval_seed: 0,
                ga_inflight_by_peer: HashMap::new(),
                aarnn_depth_hold: None,
                capacity: CapacityState::default(),
                preload_only_networks: HashSet::new(),
            })),
            system: Arc::new(RwLock::new(System::new_with_specifics(
                RefreshKind::nothing()
                    .with_cpu(CpuRefreshKind::everything())
                    .with_memory(MemoryRefreshKind::everything()),
            ))),
            network_resource_cache: Arc::new(std::sync::RwLock::new(HashMap::new())),
            rebalance_gate: Arc::new(tokio::sync::Mutex::new(())),
            snapshot_export_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            spike_relay_queues: Arc::new(std::sync::Mutex::new(HashMap::new())),
            spike_relays_dropped: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            migration_executor_registry:
                crate::migration_executor::MigrationExecutorRegistry::default(),
            stable_shard_data_plane,
            stable_worker_networks: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            stable_worker_limits: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            stable_worker_operations: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            tracey_probe: TraceyStatusProbe::from_env(),
            stable_activation_result_handler: Arc::new(std::sync::RwLock::new(None)),
            stable_worker_registration_handler: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Return the node-owned migration registry used by the secured
    /// orchestrator management service. Cloning the handle does not clone an
    /// executor or grant authority; it only shares the registry's bounded
    /// registration/in-flight state.
    pub fn migration_executor_registry(
        &self,
    ) -> crate::migration_executor::MigrationExecutorRegistry {
        self.migration_executor_registry.clone()
    }

    /// Register the stable runtime hosted by one managed network with the
    /// node-owned migration dispatcher.
    ///
    /// This is intentionally an explicit, asynchronous operation. A network
    /// name, discovery observation, placement proposal or capability report
    /// cannot create the registration. The target plan and source node are
    /// checked before the executor enters the registry.
    #[cfg(feature = "stable_executor_live")]
    pub async fn register_stable_network_migration_executor(
        &self,
        network_id: &str,
        mut settings: crate::migration_executor::StableExecutorMigrationSettings,
    ) -> Result<crate::deterministic::BrainId, String> {
        let network = {
            let state = self.state.read().await;
            if !state.is_orchestrator {
                return Err(
                    "live migration executors may only be registered by an orchestrator node"
                        .to_owned(),
                );
            }
            if settings.source_node != state.node_id {
                return Err(
                    "migration source node does not match the hosting orchestrator node".to_owned(),
                );
            }
            state
                .networks
                .get(network_id)
                .cloned()
                .ok_or_else(|| format!("managed network {network_id} is not registered"))?
        };
        let brain_id = {
            let network = network.read().await;
            let runtime = network
                .stable_executor
                .as_ref()
                .ok_or_else(|| "managed network has no stable executor".to_owned())?;
            let brain_id = runtime.bridge().authority().brain_id();
            if settings.target_plan.brain_id != brain_id {
                return Err(
                    "migration target plan brain identity does not match the live runtime"
                        .to_owned(),
                );
            }
            brain_id
        };
        if !settings.destination_endpoints.is_empty() && settings.activation_gate.is_none() {
            settings.activation_gate = Some(self.stable_migration_activation_gate(
                Duration::from_secs(120),
                Duration::from_millis(100),
            ));
        }
        let executor = Arc::new(ManagedStableNetworkMigrationExecutor::new(
            network, settings,
        )?);
        self.migration_executor_registry
            .register(brain_id, executor)
            .map_err(|error| error.to_string())?;
        Ok(brain_id)
    }

    /// Build the default remote-migration activation barrier for this
    /// orchestrator. The migration registry invokes its synchronous executor
    /// from `spawn_blocking`; this adapter uses the node's authenticated
    /// heartbeat/session state and never opens a worker connection itself.
    ///
    /// A successful return means every target command was queued through the
    /// enrolled-node path, acknowledged by its digest-bound command result,
    /// and followed by a validated authoritative registration whose committed
    /// shard acknowledgements exactly cover that worker's active ownership.
    /// Placement publication remains the caller's next step, so any timeout or
    /// mismatch fails before destination authority is published.
    pub fn stable_migration_activation_gate(
        &self,
        timeout: Duration,
        poll_interval: Duration,
    ) -> crate::migration_executor::StableMigrationActivationGate {
        let node = self.clone();
        let timeout = timeout.max(Duration::from_millis(1));
        let poll_interval = poll_interval.max(Duration::from_millis(1));
        Arc::new(move |request| {
            let node = node.clone();
            let future = async move {
                node.await_stable_migration_activation(request, timeout, poll_interval)
                    .await
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.block_on(future)
            } else {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| {
                        format!("stable migration activation runtime creation failed: {error}")
                    })?
                    .block_on(future)
            }
        })
    }

    async fn await_stable_migration_activation(
        &self,
        request: crate::migration_executor::StableMigrationActivationRequest,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Result<(), String> {
        request
            .target_plan
            .verify()
            .map_err(|error| format!("stable migration target placement is invalid: {error}"))?;
        let expected_nodes = request
            .target_plan
            .placements
            .iter()
            .map(|placement| placement.active_node.clone())
            .collect::<BTreeSet<_>>();
        let expected_shards = request
            .target_plan
            .placements
            .iter()
            .map(|placement| placement.shard_id.raw())
            .collect::<Vec<_>>();
        if expected_nodes.is_empty()
            || request
                .checkpoint_references
                .keys()
                .cloned()
                .collect::<BTreeSet<_>>()
                != expected_nodes
            || request
                .activation_commands
                .keys()
                .cloned()
                .collect::<BTreeSet<_>>()
                != expected_nodes
        {
            return Err(
                "stable migration activation targets do not match the target placement".to_owned(),
            );
        }

        let mut network_id: Option<String> = None;
        for (node_id, command) in &request.activation_commands {
            command
                .verify()
                .map_err(|error| format!("stable worker activation is invalid: {error}"))?;
            if command.operation_id != request.operation_id
                || command.brain_id != request.brain_id.raw()
                || command.target_node != *node_id
            {
                return Err(format!(
                    "stable worker activation for {node_id} is not bound to this migration"
                ));
            }
            if command.checkpoint_transfer.as_ref() != request.checkpoint_references.get(node_id) {
                return Err(format!(
                    "stable worker activation for {node_id} is not bound to its transferred checkpoint"
                ));
            }
            match &network_id {
                Some(expected) if expected != &command.network_id => {
                    return Err(
                        "stable migration activation commands name different networks".to_owned(),
                    );
                }
                None => network_id = Some(command.network_id.clone()),
                _ => {}
            }
        }
        let network_id = network_id
            .ok_or_else(|| "stable migration activation command set is empty".to_owned())?;

        let queue_results = futures_util::future::join_all(
            request
                .activation_commands
                .values()
                .cloned()
                .map(|command| async move { self.queue_stable_worker_activation(command).await }),
        )
        .await;
        for result in queue_results {
            result.map_err(|error| format!("stable worker activation queue failed: {error}"))?;
        }

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let status = {
                let state = self.state.read().await;
                let mut failures = Vec::new();
                let mut complete = true;
                for node_id in &expected_nodes {
                    let command = &request.activation_commands[node_id];
                    let result = state
                        .stable_activation_results
                        .get(&(node_id.clone(), command.request_id.clone()));
                    match result {
                        Some(result) if !result.accepted => failures.push(format!(
                            "target {node_id} rejected activation: {}",
                            result.error
                        )),
                        Some(result)
                            if result.network_id == command.network_id
                                && result.request_id == command.request_id
                                && result.manifest_digest == command.manifest_digest
                                && result.brain_id == request.brain_id.raw() => {}
                        Some(_) => failures.push(format!(
                            "target {node_id} returned an activation result with mismatched identity"
                        )),
                        None => complete = false,
                    }

                    let registration = state.nodes.get(node_id).and_then(|node| {
                        node.stable_executors.iter().find(|registration| {
                            registration.network_id == network_id
                                && registration.brain_id == request.brain_id.raw()
                        })
                    });
                    let Some(registration) = registration else {
                        complete = false;
                        continue;
                    };
                    let registration = stable_registration_from_proto(registration);
                    if let Err(error) = registration.validate() {
                        failures.push(format!("target {node_id} registration is invalid: {error}"));
                        continue;
                    }
                    let expected_owned = request
                        .target_plan
                        .placements
                        .iter()
                        .filter(|placement| placement.active_node == *node_id)
                        .map(|placement| placement.shard_id.raw())
                        .collect::<Vec<_>>();
                    if registration.shard_ids != expected_shards
                        || registration.owned_shard_ids != expected_owned
                        || registration.topology_generation
                            != request.target_plan.topology_generation.raw()
                        || registration.partition_generation
                            != request.target_plan.partition_generation.raw()
                        || registration.lease_term != request.target_plan.lease_term.raw()
                        || registration.fencing_token != request.target_plan.fencing_token
                    {
                        failures.push(format!(
                            "target {node_id} registration does not match the target placement"
                        ));
                    }
                }
                if !failures.is_empty() {
                    Err(failures.join("; "))
                } else if complete {
                    Ok(())
                } else {
                    Err(String::new())
                }
            };
            match status {
                Ok(()) => return Ok(()),
                Err(error) if !error.is_empty() => return Err(error),
                Err(_) if tokio::time::Instant::now() >= deadline => {
                    return Err(
                        "stable migration activation timed out waiting for target evidence"
                            .to_owned(),
                    );
                }
                Err(_) => {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::time::sleep(poll_interval.min(remaining)).await;
                }
            }
        }
    }

    /// Install the management-plane outcome hook without exposing any
    /// placement-registry object to a worker or data-plane caller.
    pub fn set_stable_activation_result_handler(
        &self,
        handler: Option<StableActivationResultHandler>,
    ) -> Result<(), String> {
        *self
            .stable_activation_result_handler
            .write()
            .map_err(|_| "stable activation result handler lock is poisoned".to_owned())? = handler;
        Ok(())
    }

    /// Install the management callback that consumes validated stable-worker
    /// registration evidence. It is kept separate from command-result
    /// handling because command acceptance only proves delivery, while the
    /// registration proves durable activation and shard ownership.
    pub fn set_stable_worker_registration_handler(
        &self,
        handler: Option<StableWorkerRegistrationHandler>,
    ) -> Result<(), String> {
        *self
            .stable_worker_registration_handler
            .write()
            .map_err(|_| "stable worker registration handler lock is poisoned".to_owned())? =
            handler;
        Ok(())
    }

    /// Return the stable-shard service used by the node's gRPC listener.
    /// Cloning the service only clones its registry handles; receiver state
    /// remains shared and serialised per brain.
    pub fn stable_shard_data_plane_service(
        &self,
    ) -> crate::stable_shard_transport::StableShardDataPlaneService {
        self.stable_shard_data_plane.clone()
    }

    /// Register one durable receiver after the caller has completed the
    /// checkpoint, placement, lease and authenticated-session checks.
    pub fn register_stable_shard_receiver(
        &self,
        receiver: crate::stable_shard_transport::DurableStableShardReceiver,
    ) -> Result<(), String> {
        self.stable_shard_data_plane
            .registry()
            .register(receiver)
            .map_err(|error| error.to_string())
    }

    /// Register a receiver and bind its stable brain identity to the
    /// deployment's network name and bounded heartbeat budgets. The binding
    /// is telemetry metadata; all data-plane admission remains fenced by the
    /// receiver's durable plan and lease.
    pub fn register_stable_shard_receiver_for_network(
        &self,
        network_id: impl Into<String>,
        max_input_events: usize,
        max_steps_per_poll: usize,
        receiver: crate::stable_shard_transport::DurableStableShardReceiver,
    ) -> Result<(), String> {
        let network_id = network_id.into();
        let brain_id = receiver.brain_id();
        let limits = (
            u32::try_from(max_input_events)
                .map_err(|_| "stable worker input budget exceeds wire bounds".to_owned())?,
            u32::try_from(max_steps_per_poll)
                .map_err(|_| "stable worker step budget exceeds wire bounds".to_owned())?,
        );
        if network_id.trim().is_empty() || limits.0 == 0 || limits.1 == 0 {
            return Err("stable worker network identity or budgets are invalid".to_owned());
        }
        self.register_stable_shard_receiver(receiver)?;
        let result = (|| {
            let mut networks = self
                .stable_worker_networks
                .write()
                .map_err(|_| "stable worker network metadata lock is poisoned".to_owned())?;
            if networks.insert(brain_id, network_id).is_some() {
                return Err("stable worker network identity is already registered".to_owned());
            }
            self.stable_worker_limits
                .write()
                .map_err(|_| "stable worker limit metadata lock is poisoned".to_owned())?
                .insert(brain_id, limits);
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            let _ = self.unregister_stable_shard_receiver(brain_id);
            if let Ok(mut networks) = self.stable_worker_networks.write() {
                networks.remove(&brain_id);
            }
            if let Ok(mut limits_map) = self.stable_worker_limits.write() {
                limits_map.remove(&brain_id);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Remove a receiver only after the migration adapter has drained and
    /// fenced its source. A missing receiver is reported as a normal no-op so
    /// retry cleanup remains idempotent.
    pub fn unregister_stable_shard_receiver(
        &self,
        brain_id: crate::deterministic::BrainId,
    ) -> Result<bool, String> {
        let removed = self
            .stable_shard_data_plane
            .registry()
            .unregister(brain_id)
            .map_err(|error| error.to_string())?;
        if removed {
            if let Ok(mut networks) = self.stable_worker_networks.write() {
                networks.remove(&brain_id);
            }
            if let Ok(mut limits) = self.stable_worker_limits.write() {
                limits.remove(&brain_id);
            }
        }
        Ok(removed)
    }

    /// Bind the durable outbound queue used for generated work from a
    /// registered stable receiver. This is a separate explicit operation so
    /// receiver registration cannot accidentally grant a routing authority.
    pub fn register_stable_shard_dispatcher(
        &self,
        brain_id: crate::deterministic::BrainId,
        dispatcher: crate::stable_shard_dispatch::StableShardDispatcher,
    ) -> Result<(), String> {
        self.stable_shard_data_plane
            .register_dispatcher(brain_id, dispatcher)
            .map_err(|error| error.to_string())
    }

    pub fn unregister_stable_shard_dispatcher(
        &self,
        brain_id: crate::deterministic::BrainId,
    ) -> Result<bool, String> {
        self.stable_shard_data_plane
            .unregister_dispatcher(brain_id)
            .map_err(|error| error.to_string())
    }

    /// Queue an orchestrator-authorised stable-worker activation for one
    /// already enrolled node. Discovery, a peer address, or ordinary resource
    /// telemetry is insufficient: the target must have reported the stable
    /// executor capability for this network and brain, and it must have an
    /// active authenticated peer session. Replays of the same command are
    /// acknowledged without adding another heartbeat command; conflicting
    /// commands for the same network remain visible and are rejected.
    pub async fn queue_stable_worker_activation(
        &self,
        command: crate::stable_worker::StableWorkerActivationCommand,
    ) -> Result<bool, String> {
        command.verify().map_err(|error| error.to_string())?;
        let mut state = self.state.write().await;
        if !state.is_orchestrator {
            return Err(
                "stable worker activation can only be queued by an orchestrator".to_owned(),
            );
        }
        let target = state
            .nodes
            .get(&command.target_node)
            .ok_or_else(|| "stable worker activation target is not an enrolled node".to_owned())?;
        let capability = target
            .stable_executor_capabilities
            .iter()
            .any(|capability| {
                capability.profile == crate::stable_worker::STABLE_EXECUTOR_PROFILE
                    && capability.activation_schema_version
                        == crate::stable_worker::STABLE_WORKER_ACTIVATION_SCHEMA_VERSION
            });
        if !capability {
            return Err(
                "stable worker activation target has no enrolled stable-worker activation capability"
                    .to_owned(),
            );
        }
        let session_active = state
            .last_heartbeat
            .get(&command.target_node)
            .is_some_and(|last| last.elapsed() <= PEER_STALE_AFTER);
        if !session_active {
            return Err("stable worker activation target has no active peer session".to_owned());
        }
        let address = state
            .peers
            .get(&command.target_node)
            .or_else(|| (!target.address.trim().is_empty()).then_some(&target.address))
            .filter(|address| !address.trim().is_empty())
            .cloned()
            .ok_or_else(|| "stable worker activation target has no peer address".to_owned())?;
        let config_json = serde_json::to_vec(&command)
            .map_err(|error| format!("stable worker activation encoding failed: {error}"))?;
        let network_id = command.network_id.clone();
        let queue = state
            .pending_commands
            .entry(command.target_node.clone())
            .or_default();
        if let Some(existing) = queue.iter().find(|existing| {
            existing.network_id == network_id
                && existing.r#type
                    == proto::network_command::CommandType::ActivateStableWorker as i32
        }) {
            if existing.config_json == config_json {
                return Ok(false);
            }
            return Err(
                "a different stable worker activation is already queued for this network"
                    .to_owned(),
            );
        }
        let pending = NetworkCommand {
            r#type: proto::network_command::CommandType::ActivateStableWorker as i32,
            network_id,
            config_json,
            layers: Vec::new(),
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 0,
            neuron_model: String::new(),
            learning_rule: String::new(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        // The address is intentionally read and validated above. Keep the
        // binding in this method so a future transport adapter cannot enqueue
        // a command for a node that has silently lost its session.
        if address.trim().is_empty() {
            return Err("stable worker activation target peer address is empty".to_owned());
        }
        if queue.len() >= MAX_PENDING_COMMANDS_PER_NODE {
            return Err("stable worker activation queue capacity exceeded".to_owned());
        }
        queue.push(pending.into());
        Ok(true)
    }

    /// Activate a partial stable worker from an orchestrator-issued command.
    ///
    /// Manifest decoding, checkpoint verification and filesystem work run on
    /// a blocking worker so heartbeat command handling remains responsive.
    /// Registration happens only after the complete manifest has been
    /// verified, and a dispatcher failure rolls the receiver registration
    /// back. Replaying the same request is idempotent; reusing its request ID
    /// with different content is rejected.
    #[cfg(feature = "stable_executor_live")]
    pub async fn activate_stable_worker(
        &self,
        command: crate::stable_worker::StableWorkerActivationCommand,
    ) -> Result<(), String> {
        let expected_node_id = self.state.read().await.node_id.clone();
        let transfer_root = crate::checkpoint_transfer::StableCheckpointTransferService::from_env(
            expected_node_id.clone(),
        )?
        .root()
        .to_path_buf();
        let worker_state_root =
            crate::checkpoint_transfer::StableCheckpointTransferService::worker_state_root(
                &expected_node_id,
            )?;
        self.activate_stable_worker_with_roots(command, transfer_root, worker_state_root)
            .await
    }

    /// Activate a worker using explicit target-local durable roots.
    ///
    /// The normal process entry point obtains these roots from deployment
    /// configuration. Keeping the roots injectable makes the same activation
    /// boundary usable by embedded orchestrators and deterministic in-process
    /// fault tests without mutating process-global environment variables.
    #[cfg(feature = "stable_executor_live")]
    pub async fn activate_stable_worker_with_roots(
        &self,
        command: crate::stable_worker::StableWorkerActivationCommand,
        checkpoint_transfer_root: impl Into<std::path::PathBuf>,
        worker_state_root: impl Into<std::path::PathBuf>,
    ) -> Result<(), String> {
        command.verify().map_err(|error| error.to_string())?;
        let expected_node_id = self.state.read().await.node_id.clone();
        if command.target_node != expected_node_id {
            return Err(format!(
                "stable worker activation targets {}, local node is {}",
                command.target_node, expected_node_id
            ));
        }
        if let Some((brain_id, digest)) = self
            .stable_worker_operations
            .read()
            .map_err(|_| "stable worker operation lock is poisoned".to_owned())?
            .get(&command.request_id)
            .cloned()
        {
            if brain_id == command.brain_id && digest == command.manifest_digest {
                return Ok(());
            }
            return Err(
                "stable worker activation request ID was reused with different content".to_owned(),
            );
        }

        let expected_node_for_bootstrap = expected_node_id.clone();
        let manifest_json = command.manifest_json.clone();
        let expected_brain_id = command.brain_id;
        let checkpoint_transfer_root = checkpoint_transfer_root.into();
        let worker_state_root = worker_state_root.into();
        let bootstrap = tokio::task::spawn_blocking(move || {
            let mut manifest = serde_json::from_str::<
                crate::stable_runtime_bootstrap::StablePartialWorkerBootstrapManifest,
            >(&manifest_json)
            .map_err(|error| format!("stable worker manifest JSON is invalid: {error}"))?;
            if manifest.node_id != expected_node_for_bootstrap {
                return Err(format!(
                    "stable worker manifest targets {}, local node is {}",
                    manifest.node_id, expected_node_for_bootstrap
                ));
            }
            if manifest.runtime.brain_id.raw() != expected_brain_id
                || manifest.placement.brain_id.raw() != expected_brain_id
            {
                return Err(
                    "stable worker activation brain identity does not match manifest".to_owned(),
                );
            }
            if let Some(reference) = command.checkpoint_transfer.as_ref() {
                let transfer_service =
                    crate::checkpoint_transfer::StableCheckpointTransferService::new(
                        expected_node_for_bootstrap.clone(),
                        checkpoint_transfer_root,
                    )
                    .map_err(|error| {
                        format!("checkpoint transfer service configuration failed: {error}")
                    })?;
                transfer_service
                    .verify_activation_reference(reference)
                    .map_err(|error| {
                        format!("target-local checkpoint transfer verification failed: {error}")
                    })?;
                manifest
                    .rebase_to_transferred_checkpoint(
                        transfer_service.root().to_path_buf(),
                        worker_state_root,
                        reference,
                    )
                    .map_err(|error| {
                        format!("target-local worker path rebasing failed: {error}")
                    })?;
            }
            manifest
                .open()
                .map_err(|error| format!("stable worker manifest verification failed: {error}"))
        })
        .await
        .map_err(|error| format!("stable worker bootstrap task failed: {error}"))??;

        let brain_id = bootstrap.manifest.runtime.brain_id;
        let network_id = command.network_id.clone();
        let max_input_events = bootstrap.manifest.runtime.max_input_events;
        let max_steps_per_poll = bootstrap.manifest.runtime.max_steps_per_poll;
        self.register_stable_shard_receiver_for_network(
            network_id,
            max_input_events,
            max_steps_per_poll,
            bootstrap.receiver,
        )?;
        if let Err(error) = self.register_stable_shard_dispatcher(brain_id, bootstrap.dispatcher) {
            let _ = self.unregister_stable_shard_receiver(brain_id);
            return Err(error);
        }
        self.stable_worker_operations
            .write()
            .map_err(|_| "stable worker operation lock is poisoned".to_owned())?
            .insert(
                command.request_id,
                (command.brain_id, command.manifest_digest),
            );
        nm_log!(
            "[stable-worker] activated brain {} on node {} from orchestrator command {}",
            brain_id,
            expected_node_id,
            command.operation_id
        );
        Ok(())
    }

    /// Flush sealed stable-shard outbox records in parallel by destination.
    /// A failed destination remains durable and is retried on the next pass.
    pub async fn flush_stable_shard_outboxes(&self) -> Result<usize, String> {
        self.stable_shard_data_plane
            .dispatch_pending()
            .await
            .map_err(|error| error.to_string())
    }

    /// Register one bounded partial-shard worker for an explicitly selected
    /// network. The caller must have already validated placement, checkpoint
    /// identity and authority; this method only makes the worker reachable by
    /// the node's bounded execution adapter.
    pub async fn register_partial_shard_runtime(
        &self,
        network_id: impl Into<String>,
        runtime: crate::managed_partial_shard_runtime::ManagedPartialShardRuntime,
    ) -> Result<(), String> {
        let network_id = network_id.into();
        if network_id.trim().is_empty() {
            return Err("partial-shard runtime network identity is empty".to_owned());
        }
        let mut state = self.state.write().await;
        if state.partial_shard_runtimes.contains_key(&network_id) {
            return Err(format!(
                "partial-shard runtime for network {network_id} is already registered"
            ));
        }
        state
            .partial_shard_runtimes
            .insert(network_id, Arc::new(tokio::sync::Mutex::new(runtime)));
        Ok(())
    }

    /// Add a data-plane endpoint to an already registered partial worker.
    /// Endpoint registration is deliberately separate from runtime
    /// registration so discovery cannot silently turn a peer address into a
    /// routing grant.
    pub async fn register_partial_shard_endpoint(
        &self,
        network_id: &str,
        node_id: impl Into<String>,
        address: impl Into<String>,
    ) -> Result<(), String> {
        let runtime = {
            let state = self.state.read().await;
            state.partial_shard_runtimes.get(network_id).cloned()
        }
        .ok_or_else(|| {
            format!("partial-shard runtime for network {network_id} is not registered")
        })?;
        let runtime = runtime.lock().await;
        runtime
            .dispatcher()
            .register_endpoint(node_id, address)
            .map_err(|error| error.to_string())
    }

    /// Remove a partial worker only after its owner has been drained by the
    /// caller. The explicit removal boundary prevents node disappearance or
    /// discovery expiry from silently discarding a live worker handle.
    pub async fn unregister_partial_shard_runtime(&self, network_id: &str) -> Result<bool, String> {
        let mut state = self.state.write().await;
        Ok(state.partial_shard_runtimes.remove(network_id).is_some())
    }

    /// Poll a registered partial worker through its bounded asynchronous loop.
    /// The node state lock is released before biological work or network I/O;
    /// only the worker handle remains serialised.
    pub async fn poll_partial_shard_runtime(
        &self,
        network_id: &str,
        inputs: &[crate::shard_executor::RoutedCausalEvent],
    ) -> Result<crate::managed_partial_shard_runtime::ManagedPartialShardPoll, String> {
        let runtime = {
            let state = self.state.read().await;
            state.partial_shard_runtimes.get(network_id).cloned()
        }
        .ok_or_else(|| {
            format!("partial-shard runtime for network {network_id} is not registered")
        })?;
        runtime
            .lock()
            .await
            .poll(inputs)
            .await
            .map_err(|error| error.to_string())
    }

    /// Flush pending partial-worker streams without holding the node state
    /// lock. Failed destinations remain durable and are retried by the next
    /// explicit call or by the enclosing scheduler.
    pub async fn dispatch_partial_shard_runtime(
        &self,
        network_id: &str,
    ) -> Result<crate::stable_shard_dispatch::StableShardDispatchReport, String> {
        let runtime = {
            let state = self.state.read().await;
            state.partial_shard_runtimes.get(network_id).cloned()
        }
        .ok_or_else(|| {
            format!("partial-shard runtime for network {network_id} is not registered")
        })?;
        // The dispatcher contains its own shared outbox and endpoint handles.
        // Snapshot it under the worker lock, then release the lock before any
        // network await so a slow destination cannot stall local execution.
        let dispatcher = runtime.lock().await.dispatcher();
        dispatcher
            .dispatch_pending()
            .await
            .map_err(|error| error.to_string())
    }

    /// Service every explicitly registered partial stable worker once.
    ///
    /// Each worker is independently serialised, while workers belonging to
    /// different networks are polled and flushed concurrently. The biological
    /// poll is bounded by the runtime's configured step budget. Durable
    /// outboxes are flushed even when a poll fails, so a transient local error
    /// cannot strand records that were committed by an earlier poll.
    pub async fn service_partial_shard_runtimes_once(&self) -> usize {
        let runtimes = {
            let state = self.state.read().await;
            state
                .partial_shard_runtimes
                .iter()
                .map(|(network_id, runtime)| (network_id.clone(), runtime.clone()))
                .collect::<Vec<_>>()
        };
        let results = futures_util::future::join_all(runtimes.into_iter().map(
            |(network_id, runtime)| async move {
                let (poll_result, dispatcher) = {
                    let mut runtime = runtime.lock().await;
                    let poll_result = runtime.poll(&[]).await;
                    let dispatcher = runtime.dispatcher();
                    (poll_result, dispatcher)
                };
                if let Err(error) = poll_result {
                    nm_err!(
                        "[warn] partial stable worker {} poll deferred: {}",
                        network_id,
                        error
                    );
                }
                match dispatcher.dispatch_pending().await {
                    Ok(report) => Ok(report.acknowledged_records),
                    Err(error) => {
                        nm_err!(
                            "[warn] partial stable worker {} outbox flush deferred: {}",
                            network_id,
                            error
                        );
                        Err(error)
                    }
                }
            },
        ))
        .await;
        results.into_iter().filter_map(Result::ok).sum()
    }

    /// Run the bounded partial-worker lifecycle until the node is asked to
    /// stop. The interval is operational scheduling metadata and never enters
    /// biological logical time.
    pub async fn run_partial_shard_workers(&self, mut shutdown: watch::Receiver<bool>) {
        let interval_ms = std::env::var("NM_STABLE_PARTIAL_WORKER_INTERVAL_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(100)
            .clamp(10, 10_000);
        let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = interval.tick() => {
                    let _ = self.service_partial_shard_runtimes_once().await;
                }
            }
        }
    }

    /// Execute a generated management operation through the orchestrator's
    /// existing fenced network-update path. Workers are never addressed here;
    /// the update path enqueues commands for assigned workers and applies the
    /// local command only when this process is the orchestrator.
    pub async fn execute_management_operation(
        &self,
        network_id: &str,
        operation: crate::management::OperationKind,
    ) -> Result<(), String> {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let action = match operation {
            crate::management::OperationKind::Start => proto::control_update::Action::Start,
            crate::management::OperationKind::Stop => proto::control_update::Action::Stop,
            crate::management::OperationKind::Reset => proto::control_update::Action::Reset,
            crate::management::OperationKind::Export => {
                return Err("export requires an explicit export destination".to_owned());
            }
        };
        self.update_network(Request::new(NetworkUpdateRequest {
            network_id: network_id.to_owned(),
            update: Some(proto::network_update_request::Update::Control(
                proto::ControlUpdate {
                    action: action as i32,
                },
            )),
        }))
        .await
        .map(|_| ())
        .map_err(|status| status.to_string())
    }

    /// Return whether the selected cluster sensory I/O bridge is ready.
    /// Assigned workers become ready only after their heartbeat reports the
    /// network; `None` means the node-state lock is busy, so callers should
    /// retain their last route decision in that case.
    pub fn has_external_sensory_ingress(&self, network_id: &str) -> Option<bool> {
        let state = self.state.try_read().ok()?;
        if state.stable_network_ids.contains(network_id) {
            return Some(false);
        }
        let local_network = state.networks.contains_key(network_id);
        if !state.is_orchestrator {
            if let Some(ingress_node_id) = state.network_sensory_ingress_node.get(network_id) {
                return Some(if ingress_node_id == &state.node_id {
                    local_network
                } else {
                    state.peers.contains_key(ingress_node_id)
                });
            }
            // Older orchestrators do not publish bridge metadata. Permit a
            // standalone/local network, but never mistake an arbitrary shard
            // worker for the cluster's sensory bridge.
            return Some(
                local_network
                    && state
                        .network_peers
                        .get(network_id)
                        .is_none_or(|peers| peers.is_empty()),
            );
        }
        let Some(status) = state.network_registry.get(network_id) else {
            return Some(local_network);
        };
        if status.distribution.is_empty() {
            return Some(local_network);
        }
        let ingress_node_id = match resolve_network_sensory_ingress_owner(status) {
            Ok(Some(owner)) => owner,
            Ok(None) | Err(_) => return Some(false),
        };
        Some(sensory_ingress_owner_is_ready(
            &state,
            network_id,
            &ingress_node_id,
        ))
    }

    /// Return the cached sensory width without reading the live Runner. Runner
    /// steps may hold its lock for seconds while morphology evolves; the
    /// ingress contract is stable between explicit network-load updates.
    pub fn external_sensory_input_count(&self, network_id: &str) -> Option<usize> {
        let state = self.state.try_read().ok()?;
        if state.stable_network_ids.contains(network_id) {
            return None;
        }
        let ingress = state.sensory_ingress_mailboxes.get(network_id)?.clone();
        drop(state);
        Some(lock_external_sensory_ingress(&ingress).sensory_width)
    }

    /// Return the placement-selected sensory I/O bridge for UI route status.
    /// This exposes route metadata only; sensory payloads are sent directly to
    /// the returned node rather than through an orchestrator RPC proxy.
    pub fn external_sensory_ingress_node(&self, network_id: &str) -> Option<String> {
        let state = self.state.try_read().ok()?;
        if state.stable_network_ids.contains(network_id) {
            return None;
        }
        if state.is_orchestrator {
            let status = state.network_registry.get(network_id)?;
            if status.distribution.is_empty() {
                return state
                    .networks
                    .contains_key(network_id)
                    .then(|| state.node_id.clone());
            }
            let owner = resolve_network_sensory_ingress_owner(status)
                .ok()
                .flatten()?;
            return sensory_ingress_owner_is_ready(&state, network_id, &owner).then_some(owner);
        }
        state
            .network_sensory_ingress_node
            .get(network_id)
            .cloned()
            .or_else(|| {
                (state.networks.contains_key(network_id)
                    && state
                        .network_peers
                        .get(network_id)
                        .is_none_or(|peers| peers.is_empty()))
                .then(|| state.node_id.clone())
            })
    }

    /// Admit one bounded external sensory frame at the cluster's first-layer
    /// I/O bridge. The orchestrator resolves the bridge from placement and the
    /// workstation sends frame payloads directly to that node; the cluster's
    /// existing peer routes carry resulting neural activity onwards.
    pub async fn inject_external_sensory_spikes(
        &self,
        network_id: &str,
        step_index: i64,
        spikes: &[i8],
    ) -> Result<(), String> {
        self.inject_external_sensory_frame(
            network_id,
            "direct-input",
            step_index.max(0) as u64,
            step_index,
            spikes,
        )
        .await
    }

    pub async fn inject_external_sensory_frame(
        &self,
        network_id: &str,
        session_id: &str,
        frame_sequence: u64,
        step_index: i64,
        spikes: &[i8],
    ) -> Result<(), String> {
        let frame = proto::SensoryInputFrame {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            network_id: network_id.to_owned(),
            source_node_id: String::new(),
            session_id: session_id.to_owned(),
            frame_sequence,
            step_index,
            spikes: spikes.iter().map(|spike| *spike as u8).collect(),
            active_spike_indices: Vec::new(),
            active_spike_indices_present: false,
        };
        self.inject_external_sensory_payload(frame).await
    }

    pub async fn inject_external_sensory_indices(
        &self,
        network_id: &str,
        session_id: &str,
        frame_sequence: u64,
        step_index: i64,
        active_spike_indices: &[u32],
    ) -> Result<(), String> {
        // The orchestrator may know placement without holding a current copy
        // of the network config or sensory mailbox. Preserve the bounded sparse
        // frame through routing so the selected I/O bridge can expand and
        // validate indices against its loaded Runner's authoritative width.
        let frame = proto::SensoryInputFrame {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            network_id: network_id.to_owned(),
            source_node_id: String::new(),
            session_id: session_id.to_owned(),
            frame_sequence,
            step_index,
            spikes: Vec::new(),
            active_spike_indices: active_spike_indices.to_vec(),
            active_spike_indices_present: true,
        };
        self.inject_external_sensory_payload(frame).await
    }

    async fn inject_external_sensory_payload(
        &self,
        mut frame: proto::SensoryInputFrame,
    ) -> Result<(), String> {
        if frame.network_id.trim().is_empty() {
            return Err("external sensory injection requires a network id".to_owned());
        }
        if frame.session_id.trim().is_empty() || frame.session_id.len() > 128 {
            return Err("external sensory injection requires a bounded session id".to_owned());
        }
        if frame.step_index < 0 {
            return Err("external sensory injection requires a non-negative step".to_owned());
        }
        if frame.frame_sequence != frame.step_index as u64 {
            return Err("external sensory frame sequence must match its source step".to_owned());
        }
        if frame.spikes.len() > MAX_EXTERNAL_SENSORY_SPIKES
            || frame.active_spike_indices.len() > MAX_EXTERNAL_SENSORY_SPIKES
            || frame
                .spikes
                .iter()
                .any(|spike| !(-1..=1).contains(&(*spike as i8)))
            || (frame.active_spike_indices_present && !frame.spikes.is_empty())
            || (!frame.active_spike_indices_present && !frame.active_spike_indices.is_empty())
        {
            return Err("external sensory frame has an invalid or oversized payload".to_owned());
        }

        if live_causal_transport_enabled() {
            return Err(
                "legacy sensory ingress is disabled by the authoritative causal profile".to_owned(),
            );
        }

        let (source_node_id, local_ingress, targets) = self
            .external_sensory_participants(&frame.network_id)
            .await?;
        // The authenticated orchestrator owns source identity. Never accept a
        // client-selected source_node_id for the committed frame identity.
        frame.source_node_id = source_node_id;
        let identity = external_sensory_identity(&frame);

        // Prepare the selected bridge before commit. This two-phase boundary
        // prevents a lost acknowledgement from replacing an unconsumed input.
        if let Some(ingress) = local_ingress.as_ref() {
            self.prepare_local_sensory_frame(ingress, &frame)
                .await
                .map_err(|status| status.to_string())?;
        }
        let preparation = if let Some((node_id, address)) = targets.first() {
            self.prepare_remote_sensory_frame(node_id, address, frame.clone())
                .await
                .map_err(|error| format!("I/O bridge {node_id}: {error}"))
        } else {
            Ok(())
        };
        if let Err(error) = preparation {
            // A failed remote prepare acknowledgement is ambiguous: the
            // selected owner may have reserved this exact frame already. An
            // Abort RPC could arrive after the next same-identity retry and
            // erase its reservation before commit. Keep that bounded slot for
            // idempotent retry or the receiver's reservation expiry instead.
            return Err(format!(
                "sensory frame {} was not admitted: {error}",
                frame.frame_sequence
            ));
        }

        // Commits are idempotent, so retry an ambiguous acknowledgement once.
        // The bridge is the sole sensory owner for this frame. Keeping one
        // direct RPC avoids making the orchestrator a payload fan-out hop.
        let control = sensory_frame_id(&identity);
        let local_commit = async {
            if let Some(ingress) = local_ingress.as_ref() {
                self.commit_local_sensory_frame(ingress, &identity)
                    .await
                    .map(|_| ())
            } else {
                Ok(())
            }
        };
        let remote_commit = async {
            if let Some((node_id, address)) = targets.first() {
                let first = self
                    .commit_remote_sensory_frame(node_id, address, control.clone())
                    .await;
                if first.is_ok() {
                    first
                } else {
                    self.commit_remote_sensory_frame(node_id, address, control.clone())
                        .await
                }
            } else {
                Ok(())
            }
        };
        let (local_result, remote_result) = tokio::join!(local_commit, remote_commit);
        local_result.map_err(|error| {
            format!(
                "sensory frame {} may be partially committed; local commit failed: {error}",
                frame.frame_sequence
            )
        })?;
        if let (Some((node_id, _)), Err(error)) = (targets.first(), remote_result) {
            return Err(format!(
                "sensory frame {} may be partially committed; I/O bridge {node_id}: {error}",
                frame.frame_sequence
            ));
        }
        Ok(())
    }

    async fn external_sensory_participants(
        &self,
        network_id: &str,
    ) -> Result<
        (
            String,
            Option<ExternalSensoryIngressHandle>,
            Vec<(String, String)>,
        ),
        String,
    > {
        let state = self.state.read().await;
        if state.stable_network_ids.contains(network_id) {
            return Err(format!(
                "network {network_id} uses stable sensory ingress, which is not exposed by the legacy UI route"
            ));
        }
        let source_node_id = state.node_id.clone();
        let local_network_candidate = state.networks.get(network_id).cloned();
        let local_ingress_candidate = state.sensory_ingress_mailboxes.get(network_id).cloned();
        let mut local_ingress = None;
        let mut targets = Vec::new();
        let bridge_node_id = if state.is_orchestrator {
            match state.network_registry.get(network_id) {
                Some(status) if status.distribution.is_empty() => local_network_candidate
                    .as_ref()
                    .map(|_| source_node_id.clone()),
                Some(status) => resolve_network_sensory_ingress_owner(status)?,
                None => local_network_candidate
                    .as_ref()
                    .map(|_| source_node_id.clone()),
            }
        } else {
            state
                .network_sensory_ingress_node
                .get(network_id)
                .cloned()
                .or_else(|| {
                    state
                        .network_peers
                        .get(network_id)
                        .is_none_or(|peers| peers.is_empty())
                        .then(|| source_node_id.clone())
                })
        };
        let Some(bridge_node_id) = bridge_node_id else {
            return Err(format!(
                "network {network_id} has no published sensory I/O bridge"
            ));
        };
        if bridge_node_id == source_node_id {
            if local_network_candidate.is_none() || local_ingress_candidate.is_none() {
                return Err(format!(
                    "sensory I/O bridge {} has no local network or ingress mailbox for {network_id}",
                    source_node_id
                ));
            }
            local_ingress = local_ingress_candidate;
        } else {
            let Some(address) = state.peers.get(&bridge_node_id) else {
                return Err(format!(
                    "sensory I/O bridge {bridge_node_id} for {network_id} is disconnected"
                ));
            };
            // Only the orchestrator owns the expected load fingerprint. It
            // advertises a sensory bridge to workers only after the selected
            // owner reports that exact assignment as loaded. A worker has no
            // copy of that expectation, so rechecking it here would reject
            // every worker-origin frame. The destination still validates its
            // live mailbox, assigned target layer, playing state and width at
            // prepare time; a stale advertised route cannot admit a frame.
            if state.is_orchestrator
                && !sensory_ingress_owner_is_ready(&state, network_id, &bridge_node_id)
            {
                let expected_load_fingerprint = state
                    .network_expected_load_fingerprints
                    .get(network_id)
                    .and_then(|workers| workers.get(&bridge_node_id))
                    .copied();
                let reported_load_fingerprint = state
                    .network_runtime_metrics
                    .get(network_id)
                    .and_then(|workers| workers.get(&bridge_node_id))
                    .map(|metrics| metrics.load_fingerprint);
                nm_log!(
                    "[warn] Rejecting sensory ingress network={} owner={} expected_load_fingerprint={:?} reported_load_fingerprint={:?} peer_connected={}",
                    network_id,
                    bridge_node_id,
                    expected_load_fingerprint,
                    reported_load_fingerprint,
                    state.peers.contains_key(&bridge_node_id)
                );
                return Err(format!(
                    "sensory I/O bridge {bridge_node_id} has not reported network {network_id} as loaded"
                ));
            }
            targets.push((bridge_node_id, address.clone()));
        }
        drop(state);

        if local_ingress.is_none() && targets.is_empty() {
            return Err(format!(
                "network {network_id} has no connected sensory ingress owner"
            ));
        }
        Ok((source_node_id, local_ingress, targets))
    }

    async fn prepare_local_sensory_frame(
        &self,
        ingress: &ExternalSensoryIngressHandle,
        frame: &proto::SensoryInputFrame,
    ) -> Result<bool, Status> {
        let identity = external_sensory_identity(frame);
        let sensory_width = lock_external_sensory_ingress(ingress).sensory_width;
        let spikes = if frame.active_spike_indices_present {
            if sensory_width > MAX_EXTERNAL_SENSORY_SPIKES {
                return Err(Status::resource_exhausted(
                    "network sensory width exceeds the external input frame bound",
                ));
            }
            let mut dense = vec![0i8; sensory_width];
            for index in &frame.active_spike_indices {
                let Some(spike) = dense.get_mut(*index as usize) else {
                    return Err(Status::invalid_argument(format!(
                        "external sensory index {index} exceeds network sensory width {sensory_width}"
                    )));
                };
                *spike = 1;
            }
            dense
        } else {
            frame
                .spikes
                .iter()
                .map(|spike| *spike as i8)
                .collect::<Vec<_>>()
        };
        let wire_spikes = spikes.iter().map(|spike| *spike as u8).collect::<Vec<_>>();
        try_prepare_external_sensory_frame(ingress, &identity, &spikes, &wire_spikes)
    }

    async fn commit_local_sensory_frame(
        &self,
        ingress: &ExternalSensoryIngressHandle,
        identity: &ExternalSensoryFrameIdentity,
    ) -> Result<bool, Status> {
        let mut state = lock_external_sensory_ingress(ingress);
        if state
            .last_commit_of_session(identity)
            .is_some_and(|(last, _)| last == identity)
        {
            return Ok(true);
        }
        let Some(index) = state
            .pending
            .iter()
            .position(|pending| same_sensory_session(&pending.identity, identity))
        else {
            return Err(Status::failed_precondition(
                "sensory frame was not prepared",
            ));
        };
        if &state.pending[index].identity != identity {
            return Err(Status::failed_precondition(
                "a different sensory frame owns the prepared slot",
            ));
        }
        let pending = state.pending.remove(index);
        // Latest wins across sessions too: replace a frame no step has
        // started. Its own commit was already acknowledged.
        state.supersede_unconsumed_frame();
        let digest = external_sensory_i8_digest(&pending.spikes);
        state.record_commit(identity.clone(), digest);
        state.committed = Some(CommittedExternalSensoryFrame {
            identity: pending.identity,
            spikes: pending.spikes,
        });
        Ok(false)
    }

    async fn abort_local_sensory_frame(
        &self,
        ingress: &ExternalSensoryIngressHandle,
        identity: &ExternalSensoryFrameIdentity,
    ) {
        lock_external_sensory_ingress(ingress)
            .pending
            .retain(|pending| &pending.identity != identity);
    }

    fn local_sensory_ingress(&self, network_id: &str) -> Option<ExternalSensoryIngressHandle> {
        self.state
            .try_read()
            .ok()?
            .sensory_ingress_mailboxes
            .get(network_id)
            .cloned()
    }

    fn finish_local_sensory_step(
        &self,
        ingress: &ExternalSensoryIngressHandle,
        identity: Option<&ExternalSensoryFrameIdentity>,
    ) {
        let mut state = lock_external_sensory_ingress(ingress);
        if let Some(identity) = identity
            && state
                .committed
                .as_ref()
                .is_some_and(|frame| &frame.identity == identity)
        {
            state.committed = None;
        }
        state.in_flight = None;
    }

    /// Hand the committed frame, if any, to the step that is starting.
    fn start_committed_sensory_frame(
        ingress: &ExternalSensoryIngressHandle,
    ) -> Option<CommittedExternalSensoryFrame> {
        let mut state = lock_external_sensory_ingress(ingress);
        let frame = state.committed.clone();
        state.in_flight = frame.as_ref().map(|frame| frame.identity.clone());
        frame
    }

    async fn prepare_remote_sensory_frame(
        &self,
        node_id: &str,
        address: &str,
        frame: proto::SensoryInputFrame,
    ) -> Result<(), String> {
        let cached_client = self.state.read().await.clients.get(node_id).cloned();
        let mut client = match cached_client {
            Some(client) => client,
            None => connect_peer_with_timeout(address, EXTERNAL_SENSORY_INGRESS_TIMEOUT).await?,
        };
        let sender = self.state.read().await.node_id.clone();
        let expected_sequence = frame.frame_sequence;
        let mut retries = 0;
        let response = loop {
            let request = authenticated_request(frame.clone(), &sender)?;
            match tokio::time::timeout(
                EXTERNAL_SENSORY_INGRESS_TIMEOUT,
                client.prepare_sensory_input(request),
            )
            .await
            {
                Ok(Ok(response)) => break response.into_inner(),
                Ok(Err(status))
                    if retries + 1 < EXTERNAL_SENSORY_PREPARE_ATTEMPTS
                        && sensory_prepare_status_is_retryable(status.code()) =>
                {
                    retries += 1;
                    nm_log!(
                        "[distributed-input] retrying sensory prepare for {} frame {} after transient status {}",
                        node_id,
                        expected_sequence,
                        status.code()
                    );
                    tokio::time::sleep(EXTERNAL_SENSORY_PREPARE_RETRY_DELAY).await;
                }
                Ok(Err(status)) => {
                    return Err(format!("prepare request to {node_id} failed: {status}"));
                }
                Err(_) if retries + 1 < EXTERNAL_SENSORY_PREPARE_ATTEMPTS => {
                    retries += 1;
                    nm_log!(
                        "[distributed-input] retrying sensory prepare for {} frame {} after acknowledgement timeout",
                        node_id,
                        expected_sequence
                    );
                    tokio::time::sleep(EXTERNAL_SENSORY_PREPARE_RETRY_DELAY).await;
                }
                Err(_) => {
                    return Err(format!("prepare request to {node_id} timed out"));
                }
            }
        };
        if response.schema_version != SENSORY_INPUT_FRAME_SCHEMA_VERSION
            || !response.accepted
            || response.frame_sequence != expected_sequence
        {
            return Err(format!(
                "prepare acknowledgement from {node_id} did not match frame {expected_sequence}"
            ));
        }
        Ok(())
    }

    async fn commit_remote_sensory_frame(
        &self,
        node_id: &str,
        address: &str,
        frame_id: proto::SensoryInputFrameId,
    ) -> Result<(), String> {
        let cached_client = self.state.read().await.clients.get(node_id).cloned();
        let mut client = match cached_client {
            Some(client) => client,
            None => connect_peer_with_timeout(address, EXTERNAL_SENSORY_INGRESS_TIMEOUT).await?,
        };
        let sender = self.state.read().await.node_id.clone();
        let expected_sequence = frame_id.frame_sequence;
        let request = authenticated_request(frame_id, &sender)?;
        let response = tokio::time::timeout(
            EXTERNAL_SENSORY_INGRESS_TIMEOUT,
            client.commit_sensory_input(request),
        )
        .await
        .map_err(|_| format!("commit request to {node_id} timed out"))?
        .map_err(|status| format!("commit request to {node_id} failed: {status}"))?
        .into_inner();
        if response.schema_version != SENSORY_INPUT_FRAME_SCHEMA_VERSION
            || !response.accepted
            || response.frame_sequence != expected_sequence
        {
            return Err(format!(
                "commit acknowledgement from {node_id} did not match frame {expected_sequence}"
            ));
        }
        Ok(())
    }

    #[cfg(feature = "replicated_durability")]
    async fn admit_causal_spike_ingress(
        &self,
        envelope: &crate::causal_transport::proto::CausalEventEnvelope,
        causal: crate::data_plane::CausalEnvelope,
        ingress: CausalSpikeIngress,
    ) -> Result<(), Status> {
        if ingress.schema_version != CAUSAL_INGRESS_SCHEMA_VERSION
            || ingress.network_id.trim().is_empty()
            || ingress.spike_indices.len() > MAX_CAUSAL_INGRESS_SPIKES
            || ingress.aer_payload.len() > MAX_CAUSAL_INGRESS_BYTES
        {
            return Err(Status::invalid_argument("invalid causal ingress payload"));
        }
        if causal.brain != crate::managed_durability::managed_brain_id(&ingress.network_id) {
            return Err(Status::failed_precondition(
                "causal brain identity does not match ingress network",
            ));
        }

        let network = {
            let state = self.state.read().await;
            state.networks.get(&ingress.network_id).cloned()
        }
        .ok_or_else(|| Status::not_found("causal ingress network is not loaded"))?;

        let mut net = network.write().await;
        if causal.stage != crate::deterministic::EventStage::SpikeDecision
            || causal.kind != crate::data_plane::EnvelopeKind::Event
        {
            return Err(Status::invalid_argument(
                "causal ingress must be a spike-decision event",
            ));
        }

        let sensory_neurons = net.runner.net.num_sensory_neurons;
        let layer = (ingress.layer_index != EXTERNAL_SENSORY_LAYER_INDEX)
            .then_some(ingress.layer_index as usize);
        let layer_size = layer.map(|index| net.runner.layer_size(index)).unwrap_or(0);
        let layer_assigned = layer
            .map(|index| net.runner.is_layer_assigned(index))
            .unwrap_or(false);
        let owner = net
            .durable_owner
            .as_mut()
            .ok_or_else(|| Status::failed_precondition("network has no durable shard owner"))?;

        let mut channel: ManagedChannelState = serde_json::from_str(
            &owner
                .authoritative_channel_state()
                .map_err(|error| Status::failed_precondition(error.to_string()))?,
        )
        .map_err(|error| {
            Status::failed_precondition(format!("invalid durable channel state: {error}"))
        })?;

        let expected_size = if ingress.layer_index == EXTERNAL_SENSORY_LAYER_INDEX {
            sensory_neurons
        } else {
            layer_size
        };
        let spikes = match spikes_from_transport(
            &ingress.aer_payload,
            ingress.aer_base,
            &ingress.spike_indices,
            expected_size,
        ) {
            Ok(spikes) => spikes,
            Err(_error) if ingress.spike_indices.is_empty() => vec![0i8; expected_size],
            Err(error) => {
                return Err(Status::invalid_argument(format!(
                    "invalid causal AER payload: {error}"
                )));
            }
        };

        if ingress.layer_index == EXTERNAL_SENSORY_LAYER_INDEX {
            if spikes.len() != sensory_neurons {
                return Err(Status::invalid_argument(
                    "sensory ingress shape does not match the shard",
                ));
            }
            channel.external_sensory_spikes = Some(spikes);
        } else {
            if layer_size == 0 || layer_assigned {
                return Err(Status::failed_precondition(
                    "causal ingress is not addressed to a remote-owned layer",
                ));
            }
            if spikes.len() != layer_size {
                return Err(Status::invalid_argument(
                    "causal ingress shape does not match the layer",
                ));
            }
            let steps = if ingress.is_backward {
                &mut channel.remote_spike_steps_bwd
            } else {
                &mut channel.remote_spike_steps_fwd
            };
            if steps
                .get(&ingress.layer_index)
                .is_some_and(|previous| ingress.step_index < *previous)
            {
                return Err(Status::failed_precondition(
                    "causal ingress moves the layer frontier backwards",
                ));
            }
            steps.insert(ingress.layer_index, ingress.step_index);
            match crate::layer_shard::decode_membrane_v(&ingress.membrane_v, layer_size) {
                Some(v) => {
                    channel.remote_membrane_v.insert(ingress.layer_index, v);
                }
                None => {
                    channel.remote_membrane_v.remove(&ingress.layer_index);
                }
            }
            if ingress.is_backward {
                channel
                    .remote_spikes_bwd
                    .insert(ingress.layer_index, spikes.clone());
            } else {
                channel
                    .remote_spikes_fwd
                    .insert(ingress.layer_index, spikes.clone());
            }
        }

        let channel_json = serde_json::to_vec(&channel)
            .map_err(|error| Status::internal(format!("encode causal channel state: {error}")))?;
        let outcome = owner
            .admit_causal_event(&causal, &channel_json)
            .map_err(|error| Status::failed_precondition(error.to_string()))?;
        if matches!(
            outcome,
            crate::durability::DurableApplyOutcome::Applied { .. }
        ) {
            restore_channel_state(&mut net, channel);
        }
        let _ = envelope;
        Ok(())
    }

    #[cfg(not(feature = "replicated_durability"))]
    async fn admit_causal_spike_ingress(
        &self,
        _envelope: &crate::causal_transport::proto::CausalEventEnvelope,
        _causal: crate::data_plane::CausalEnvelope,
        _ingress: CausalSpikeIngress,
    ) -> Result<(), Status> {
        Err(Status::failed_precondition(
            "authoritative causal transport requires replicated_durability",
        ))
    }

    #[cfg(feature = "stable_executor_live")]
    async fn stable_network_for_causal_stream(
        &self,
        brain: crate::deterministic::BrainId,
        stream: crate::deterministic::StreamId,
        sender_node_id: &str,
        receiver_node_id: &str,
    ) -> Option<Arc<RwLock<ManagedNetwork>>> {
        let networks = {
            let state = self.state.read().await;
            state
                .networks
                .iter()
                .map(|(network_id, network)| (network_id.clone(), network.clone()))
                .collect::<Vec<_>>()
        };
        for (network_id, network) in networks {
            let stream_matches = crate::managed_durability::managed_link_stream_id(
                &network_id,
                sender_node_id,
                receiver_node_id,
            ) == stream;
            let brain_matches = crate::managed_durability::managed_brain_id(&network_id) == brain;
            if !stream_matches && !brain_matches {
                continue;
            }
            if network.read().await.stable_executor_registered() {
                return Some(network);
            }
        }
        None
    }

    #[cfg(feature = "stable_executor_live")]
    async fn admit_stable_causal_event(
        &self,
        network: Arc<RwLock<ManagedNetwork>>,
        causal: crate::data_plane::CausalEnvelope,
    ) -> Result<(), Status> {
        tokio::task::spawn_blocking(move || {
            let mut network = network.blocking_write();
            network
                .poll_stable_executor_envelope(&causal)
                .map(|_| ())
                .map_err(|error| Status::failed_precondition(error.to_string()))
        })
        .await
        .map_err(|error| Status::internal(format!("stable causal worker failed: {error}")))?
    }

    async fn fetch_live_network_snapshot(&self, source: &LiveSnapshotSource) -> Option<String> {
        self.fetch_live_network_snapshot_with(source, false).await
    }

    async fn fetch_live_network_snapshot_with(
        &self,
        source: &LiveSnapshotSource,
        pause_for_handoff: bool,
    ) -> Option<String> {
        if source.local {
            let net_arc = {
                let state = self.state.read().await;
                state.networks.get(&source.network_id).cloned()
            };
            if let Some(net_arc) = net_arc {
                match tokio::task::spawn_blocking(move || {
                    let net = net_arc.blocking_read();
                    local_shard_snapshot(&net).map(|(snapshot_json, _, _, _)| snapshot_json)
                })
                .await
                {
                    Ok(Ok(snapshot_json)) => return Some(snapshot_json),
                    Ok(Err(err)) => nm_err!(
                        "[warn] Failed to export live snapshot for network {}: {}",
                        source.network_id,
                        err
                    ),
                    Err(err) => nm_err!(
                        "[warn] Snapshot export task failed for network {}: {}",
                        source.network_id,
                        err
                    ),
                }
            }
        }

        let mut client = {
            let state = self.state.read().await;
            source
                .primary_node_id
                .as_ref()
                .and_then(|node_id| state.clients.get(node_id).cloned())
        };

        if client.is_none() {
            let addr = source.peer_addr.as_deref()?;
            match connect_peer_with_timeout(addr, Duration::from_millis(750)).await {
                Ok(connected) => {
                    client = Some(connected);
                }
                Err(err) => {
                    nm_err!(
                        "[warn] Failed to connect to live snapshot source for network {} at {}: {}",
                        source.network_id,
                        addr,
                        err
                    );
                    return None;
                }
            }
        }

        let mut client = client?;
        let sender_node_id = self.state.read().await.node_id.clone();
        let request = match authenticated_request(
            NetworkSnapshotRequest {
                network_id: source.network_id.clone(),
                cut_epoch: 0,
                pause_for_handoff,
            },
            &sender_node_id,
        ) {
            Ok(request) => request,
            Err(error) => {
                nm_err!(
                    "[warn] Cannot authenticate live snapshot request for network {}: {}",
                    source.network_id,
                    error
                );
                return None;
            }
        };
        let mut request = request;
        request.set_timeout(Duration::from_secs(6 * 60 * 60));
        let snapshot_result = tokio::time::timeout(
            snapshot_open_timeout(pause_for_handoff),
            client.stream_network_snapshot(request),
        )
        .await;

        match snapshot_result {
            Ok(Ok(response)) => {
                let response =
                    match crate::snapshot_transfer::collect_snapshot_stream(response.into_inner())
                        .await
                    {
                        Ok(response) => response,
                        Err(err) => {
                            nm_err!(
                                "[warn] Live snapshot stream failed for network {}: {}",
                                source.network_id,
                                err
                            );
                            return None;
                        }
                    };
                if let Some(node_id) = source.primary_node_id.as_ref() {
                    let mut state = self.state.write().await;
                    state.clients.insert(node_id.clone(), client);
                }
                Some(response.snapshot_json)
            }
            Ok(Err(err)) => {
                nm_err!(
                    "[warn] Live snapshot RPC failed for network {}{}: {}",
                    source.network_id,
                    source
                        .primary_node_id
                        .as_deref()
                        .map(|node_id| format!(" on {}", node_id))
                        .unwrap_or_default(),
                    err
                );
                None
            }
            Err(_) => {
                nm_err!(
                    "[warn] Live snapshot RPC timed out for network {}{}",
                    source.network_id,
                    source
                        .primary_node_id
                        .as_deref()
                        .map(|node_id| format!(" on {}", node_id))
                        .unwrap_or_default()
                );
                None
            }
        }
    }

    async fn resolve_autonomous_transition_payloads(
        &self,
        plans: &[AutonomousTransitionPlan],
    ) -> HashMap<String, String> {
        let mut join_set = tokio::task::JoinSet::new();
        for plan in plans.iter().cloned() {
            let node = self.clone();
            join_set.spawn(async move {
                let refreshed_payload = if let Some(source) = plan.snapshot_source.as_ref() {
                    node.fetch_live_network_snapshot(source)
                        .await
                        .and_then(|snapshot_json| {
                            payload_with_updated_deployment(&snapshot_json, &plan.next_deployment)
                        })
                } else {
                    None
                };
                let fallback_payload =
                    payload_with_updated_deployment(&plan.fallback_payload, &plan.next_deployment)
                        .unwrap_or_else(|| plan.fallback_payload.clone());
                (
                    plan.network_id,
                    refreshed_payload.unwrap_or(fallback_payload),
                )
            });
        }

        let mut payloads = HashMap::new();
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok((network_id, payload)) => {
                    payloads.insert(network_id, payload);
                }
                Err(err) => {
                    nm_err!("[warn] Autonomous deployment refresh task failed: {}", err);
                }
            }
        }
        payloads
    }

    async fn maybe_refresh_manual_transition_payload(
        &self,
        network_id: &str,
        requested_payload: &str,
    ) -> Option<String> {
        let requested_cfg = network_config_from_config_payload(requested_payload)?;
        let snapshot_source = {
            let state = self.state.read().await;
            if !state.is_orchestrator {
                return None;
            }
            let net_status = state.network_registry.get(network_id)?;
            let previous_payload = state
                .network_snapshots
                .get(network_id)
                .filter(|payload| !payload.trim().is_empty())
                .map(String::as_str)
                .unwrap_or(net_status.config_json.as_str());
            let current_cfg = network_config_from_payload(previous_payload)?;
            let previous_deployment =
                network_deployment_from_payload(previous_payload).unwrap_or_default();
            let next_deployment =
                network_deployment_from_payload(requested_payload).unwrap_or_default();
            if previous_deployment == next_deployment {
                return None;
            }
            if !network_config_shape_compatible(&current_cfg, &requested_cfg) {
                return None;
            }
            live_snapshot_source_for(&state, network_id, &net_status.distribution)
        }?;

        self.fetch_live_network_snapshot(&snapshot_source)
            .await
            .and_then(|snapshot_json| snapshot_with_network_config(&snapshot_json, &requested_cfg))
    }

    #[allow(dead_code)]
    pub fn apply_network_control(
        &self,
        network_id: &str,
        action: proto::control_update::Action,
    ) -> Result<(), String> {
        let mut state = self
            .state
            .try_write()
            .map_err(|_| "Cluster state busy".to_string())?;
        let mut cmd_type = command_type_from_action(action);
        let mut found = false;
        let mut local_busy = false;
        let mut config_payload: Option<Vec<u8>> = None;
        let mut use_distribution_layers = false;
        let mut command_model = String::new();
        let mut command_learning = String::new();

        if let Some(net_arc) = state.networks.get(network_id) {
            found = true;
            match net_arc.try_write() {
                Ok(mut net) => {
                    apply_control_to_managed_network(&mut net, action);
                    lock_external_sensory_ingress(&net.external_sensory_ingress)
                        .sync_network_metadata(&net);
                }
                Err(_) => {
                    local_busy = true;
                }
            }
        }

        let (network_registry, network_snapshots, pending_commands, last_deployment_transition) = {
            let state = &mut *state;
            (
                &mut state.network_registry,
                &mut state.network_snapshots,
                &mut state.pending_commands,
                &mut state.last_deployment_transition,
            )
        };

        if let Some(net_status) = network_registry.get_mut(network_id) {
            found = true;
            match action {
                proto::control_update::Action::Start | proto::control_update::Action::Repeat => {
                    net_status.playing = true;
                }
                proto::control_update::Action::Stop
                | proto::control_update::Action::Reset
                | proto::control_update::Action::New => {
                    net_status.playing = false;
                }
            }
            if matches!(action, proto::control_update::Action::New) {
                let model =
                    NeuronModel::from_str(&net_status.neuron_model).unwrap_or(NeuronModel::Aarnn);
                let learning =
                    Learning::from_str(&net_status.learning_rule).unwrap_or(Learning::Aarnn);
                let (fresh_cfg, fresh_json) =
                    fresh_single_neuron_snapshot(net_status.desired_aarnn_depth, model, learning)?;
                net_status.config_json = fresh_json.clone();
                net_status.num_layers = configured_execution_layer_count(&fresh_cfg);
                // `New` is an explicit biological replacement.  The monotonic
                // count retention used during ordinary placement handoff must
                // not carry the previous network's size into this new brain.
                net_status.total_neurons = configured_total_neurons(&fresh_json);
                if net_status.neuron_model.is_empty() {
                    net_status.neuron_model = model.to_str().to_string();
                }
                if net_status.learning_rule.is_empty() {
                    net_status.learning_rule = learning.to_str().to_string();
                }
                network_snapshots.insert(network_id.to_string(), fresh_json.clone());
                sync_network_status_deployment(net_status, &fresh_cfg.deployment);
                sync_network_status_transition(net_status, None);
                last_deployment_transition.remove(network_id);
                config_payload = Some(fresh_json.into_bytes());
                use_distribution_layers = true;
                cmd_type = proto::network_command::CommandType::LoadNetwork;
                command_model = net_status.neuron_model.clone();
                command_learning = net_status.learning_rule.clone();
            }
            let desired_depth = net_status.desired_aarnn_depth;
            let node_ids: Vec<String> = net_status.distribution.keys().cloned().collect();
            for node_id in node_ids {
                let (layers, redundant_layers) = if use_distribution_layers {
                    if let Some(range) = net_status.distribution.get(&node_id) {
                        let active_layers: Vec<u32> = range
                            .layers
                            .iter()
                            .copied()
                            .filter(|l| (*l as usize) < net_status.num_layers as usize)
                            .collect();
                        let redundant_layers: Vec<u32> = range
                            .backup_layers
                            .iter()
                            .copied()
                            .filter(|l| (*l as usize) < net_status.num_layers as usize)
                            .collect();
                        let layers =
                            hosted_layers_for_assignment(&active_layers, &redundant_layers);
                        (layers, redundant_layers)
                    } else {
                        (Vec::new(), Vec::new())
                    }
                } else {
                    (Vec::new(), Vec::new())
                };
                let cmd = NetworkCommand {
                    r#type: cmd_type as i32,
                    network_id: network_id.to_string(),
                    config_json: config_payload.clone().unwrap_or_default(),
                    layers,
                    redundant_layers,
                    desired_aarnn_depth: desired_depth,
                    neuron_model: if use_distribution_layers {
                        command_model.clone()
                    } else {
                        String::new()
                    },
                    learning_rule: if use_distribution_layers {
                        command_learning.clone()
                    } else {
                        String::new()
                    },
                    payload_bytes: 0,
                    load_fingerprint: 0,
                };
                enqueue_pending_command(pending_commands, node_id, cmd);
            }
        }

        if !found {
            return Err("Network not found".to_string());
        }
        if local_busy {
            return Err("Local network busy; command queued for cluster nodes".to_string());
        }
        Ok(())
    }

    /// Retry a control operation while the short-lived cluster-state lock is
    /// contended. UI callers must use this from a background task so the
    /// immediate-mode render thread never waits for distributed state.
    pub async fn apply_network_control_with_retry(
        &self,
        network_id: &str,
        action: proto::control_update::Action,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match self.apply_network_control(network_id, action) {
                Err(error) if error == "Cluster state busy" => {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        return Err(format!(
                            "timed out waiting to apply control for network {network_id}"
                        ));
                    }
                    tokio::time::sleep(
                        deadline
                            .saturating_duration_since(now)
                            .min(Duration::from_millis(10)),
                    )
                    .await;
                }
                result => return result,
            }
        }
    }

    pub async fn start_discovery_beacon(
        grpc_addr: String,
        advertise_addr: Option<String>,
        mut shutdown: watch::Receiver<bool>,
    ) -> anyhow::Result<()> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        socket.set_broadcast(true)?;

        let advertised = advertise_addr
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(grpc_addr);
        let msg = format!("NEUROMORPHIC_ORCHESTRATOR:{}", advertised.trim());
        let targets = resolve_discovery_targets().await;
        anyhow::ensure!(!targets.is_empty(), "no valid UDP discovery targets");

        nm_log!(
            "[info] Discovery beacon advertising {} to {} target(s)",
            advertised,
            targets.len()
        );

        tokio::spawn(async move {
            loop {
                if *shutdown.borrow() {
                    break;
                }
                for &target in &targets {
                    let _ = socket.send_to(msg.as_bytes(), target).await;
                }
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() { break; }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }
        });
        Ok(())
    }

    pub async fn discover_orchestrator() -> anyhow::Result<String> {
        let socket = UdpSocket::bind("0.0.0.0:50050").await?;
        nm_log!("[info] Waiting for orchestrator discovery beacon...");

        let mut buf = [0u8; 1024];
        loop {
            if let Ok((len, src_addr)) = socket.recv_from(&mut buf).await {
                let msg = String::from_utf8_lossy(&buf[..len]);
                if msg.starts_with("NEUROMORPHIC_ORCHESTRATOR:") {
                    let mut addr = msg
                        .trim_start_matches("NEUROMORPHIC_ORCHESTRATOR:")
                        .to_string();
                    if addr.starts_with("0.0.0.0") {
                        addr = addr.replace("0.0.0.0", &src_addr.ip().to_string());
                    }
                    let full_addr = if addr.starts_with("http") {
                        addr
                    } else {
                        format!("http://{}", addr)
                    };
                    nm_log!("[info] Discovered orchestrator at {}", full_addr);
                    return Ok(full_addr);
                }
            }
        }
    }

    async fn external_telemetry_snapshot(&self) -> Option<ExternalTelemetrySnapshot> {
        let Some(probe) = self.tracey_probe.as_ref() else {
            return None;
        };
        probe.snapshot().await
    }

    pub async fn get_resources(&self) -> Resources {
        let external_telemetry = self.external_telemetry_snapshot().await;

        let mut sys = self.system.write().await;
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let local_cpu_usage = sys.global_cpu_usage();
        let total_ram = sys.total_memory();
        let available_ram = sys.available_memory();

        // Never hold the node-state lock while waiting for a neural traversal
        // to release its network lock. Prepare/Commit sensory RPCs need that
        // same state lock to resolve their ingress mailbox; on a busy worker,
        // nesting these locks turns a slow heartbeat snapshot into an input
        // admission outage.
        let (networks, load_fingerprints) = {
            let state = self.state.read().await;
            (
                state
                    .networks
                    .iter()
                    .map(|(network_id, network)| (network_id.clone(), network.clone()))
                    .collect::<Vec<_>>(),
                state.network_load_fingerprints.clone(),
            )
        };
        let cached_snapshots = self
            .network_resource_cache
            .read()
            .ok()
            .map(|cache| cache.clone())
            .unwrap_or_default();
        let current_network_ids = networks
            .iter()
            .map(|(network_id, _)| network_id.clone())
            .collect::<HashSet<_>>();
        let mut refreshed_snapshots = Vec::new();
        let mut total_node_neurons = 0u64;
        let mut redundant_node_neurons = 0u64;
        let mut max_current_depth = 0u32;
        let mut max_desired_depth = 0u32;
        let mut total_desired_dt = 1.0;
        let mut total_avg_step_time = 0.0f32;
        let mut count = 0;

        for (network_id, net_arc) in networks {
            let load_fingerprint = load_fingerprints
                .get(&network_id)
                .copied()
                .unwrap_or_default();
            let snapshot = match net_arc.try_read() {
                Ok(net) => {
                    let snapshot = managed_network_resource_snapshot(&net, load_fingerprint);
                    refreshed_snapshots.push((network_id.clone(), snapshot.clone()));
                    Some(snapshot)
                }
                // A worker can receive its first heartbeat while an active
                // simulation step already owns the network lock. Do not let
                // the empty default snapshot contribute a zero desired dt;
                // report no neural sample until the next successful read.
                Err(_) => cached_snapshots.get(&network_id).cloned(),
            };
            let Some(snapshot) = snapshot else {
                continue;
            };
            total_node_neurons += snapshot.network.num_neurons;
            redundant_node_neurons += snapshot.redundant_neurons;
            max_current_depth = max_current_depth.max(snapshot.current_depth);
            max_desired_depth = max_desired_depth.max(snapshot.desired_depth);
            total_desired_dt += snapshot.desired_dt;
            total_avg_step_time += snapshot.network.avg_step_time_ms;
            count += 1;
        }
        if let Ok(mut cache) = self.network_resource_cache.write() {
            cache.retain(|network_id, _| current_network_ids.contains(network_id));
            cache.extend(refreshed_snapshots);
        }
        let desired_dt = if count > 0 {
            total_desired_dt / count as f64
        } else {
            1.0
        };

        let cpu_usage = external_telemetry
            .as_ref()
            .and_then(|snapshot| snapshot.cpu_usage_pct)
            .unwrap_or(local_cpu_usage);
        let mem_ratio = external_telemetry
            .as_ref()
            .and_then(|snapshot| snapshot.mem_used_pct)
            .map(|used_pct| (1.0 - (used_pct / 100.0)).clamp(0.0, 1.0))
            .unwrap_or_else(|| {
                if total_ram > 0 {
                    available_ram as f32 / total_ram as f32
                } else {
                    0.0
                }
            });
        // This process's own memory (cgroup-aware): a node capped below host
        // RAM offers only what its budget has left.
        let own = crate::monitor::resource_sample();
        let mem_ratio = cgroup_memory_budget(
            own.limit_bytes.unwrap_or(0),
            own.headroom_bytes.unwrap_or(0),
            total_ram,
        )
        .map_or(mem_ratio, |(limit, available)| {
            mem_ratio.min(available as f32 / limit as f32)
        });

        // Headroom counts load from everything else on the host: this
        // node's own simulation (parallel passes, idle Rayon workers
        // spinning) must not push the layers it hosts onto slower hosts.
        // `cpu_usage` itself is still reported raw for hotspot checks.
        let others_cpu_usage = crate::monitor::own_process_cpu_share_pct()
            .map_or(cpu_usage, |own| (cpu_usage - own).max(0.0));
        let mut capacity = 1.0;
        capacity += (1.0 - (others_cpu_usage / 100.0).clamp(0.0, 1.0)) * 10.0;
        capacity += mem_ratio * 10.0;
        // Bias node capacity by parallelism so stronger hosts naturally receive
        // more layer assignments during orchestrator rebalancing.
        let cpu_cores = (crate::affinity::process_parallelism() as f32).max(1.0);
        capacity += (cpu_cores / 4.0).min(8.0);
        let num_gpus = external_telemetry
            .as_ref()
            .map(|snapshot| snapshot.gpu_count)
            .unwrap_or(0);
        if num_gpus > 0 {
            capacity += (num_gpus as f32 * 2.0).min(8.0);
        }
        if let Some(snapshot) = external_telemetry.as_ref() {
            let telemetry_pressure = external_telemetry_pressure(snapshot);
            if telemetry_pressure > 0.0 {
                capacity *= (1.0 - (telemetry_pressure * 0.55)).clamp(0.35, 1.0);
            }
        }
        if let Ok(mult_raw) = std::env::var("NM_CAPACITY_MULTIPLIER") {
            if let Ok(mult) = mult_raw.parse::<f32>() {
                if mult.is_finite() && mult > 0.0 {
                    capacity *= mult;
                }
            }
        }
        // This process's own memory pressure (cgroup-aware): a node under
        // pressure attracts less work, a critical one none.
        capacity *= match own.level {
            crate::monitor::PressureLevel::Normal => 1.0,
            crate::monitor::PressureLevel::Warn => 0.35,
            crate::monitor::PressureLevel::Critical => 0.0,
        };
        let disk_free = crate::monitor::disk_free_bytes(std::path::Path::new(".")).unwrap_or(0);

        let temperature_c = {
            #[cfg(feature = "sysinfo")]
            {
                let mut components = Components::new_with_refreshed_list();
                components.refresh(false);
                let mut max_c = None;
                for component in &components {
                    if let Some(temp) = component.temperature() {
                        if temp.is_finite() {
                            max_c = Some(max_c.map_or(temp, |prev: f32| prev.max(temp)));
                        }
                    }
                }
                max_c.unwrap_or(-1.0)
            }
            #[cfg(not(feature = "sysinfo"))]
            {
                -1.0
            }
        };

        let (ga_pacing, ga_pacing_reason) = crate::ga::ga_pacing_status();
        let ga_ramp = crate::ga::ga_ramp_runtime_status();
        let ga_ramp_active = ga_ramp.is_some();
        let (
            ga_ramp_population,
            ga_ramp_worker_cap,
            ga_ramp_sim_time_ms,
            ga_ramp_eval_ms,
            ga_ramp_eval_neurons,
            ga_ramp_eval_conns,
        ) = if let Some(ramp) = ga_ramp {
            (
                ramp.population_size.min(u32::MAX as usize) as u32,
                ramp.worker_cap.min(u32::MAX as usize) as u32,
                ramp.sim_time_ms,
                ramp.eval_ms.unwrap_or(0),
                ramp.eval_neurons.unwrap_or(0).min(u64::MAX as usize) as u64,
                ramp.eval_conns.unwrap_or(0).min(u64::MAX as usize) as u64,
            )
        } else {
            (0, 0, 0.0, 0, 0, 0)
        };

        // This short snapshot is taken only after all potentially blocking
        // per-network reads have completed.
        let state = self.state.read().await;
        let (comm_protocol, peer_comm_protocols) = {
            #[cfg(feature = "openmpi")]
            let mpi_available = crate::openmpi_runtime::spike_transport_available();

            let mut protocols = HashMap::new();
            let mut counts: HashMap<String, usize> = HashMap::new();
            for peer_id in state.peers.keys() {
                let has_stream = state
                    .spike_streams
                    .get(peer_id)
                    .map(|h| !h.tx.is_closed())
                    .unwrap_or(false);
                #[cfg(feature = "openmpi")]
                let has_mpi = mpi_available && mpi_rank_from_node_id(peer_id).is_some();
                #[cfg(not(feature = "openmpi"))]
                let has_mpi = false;
                let method = state
                    .choose_spike_transport(peer_id, has_stream, has_mpi)
                    .as_str()
                    .to_string();
                *counts.entry(method.clone()).or_insert(0) += 1;
                protocols.insert(peer_id.clone(), method);
            }

            let summary = if protocols.is_empty() {
                "local-only".to_string()
            } else if counts.len() == 1 {
                counts
                    .keys()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string())
            } else {
                let mut items = counts
                    .iter()
                    .map(|(k, v)| format!("{}={}", k, v))
                    .collect::<Vec<_>>();
                items.sort();
                format!("mixed ({})", items.join(", "))
            };

            (summary, protocols)
        };

        Resources {
            cpu_usage,
            total_ram,
            available_ram,
            num_gpus,
            num_tpus: 0,
            num_fpgas: 0,
            capacity_score: capacity,
            desired_dt,
            num_neurons: total_node_neurons,
            redundant_neurons: redundant_node_neurons,
            current_aarnn_depth: max_current_depth,
            desired_aarnn_depth: max_desired_depth,
            avg_step_time_ms: total_avg_step_time,
            ga_running: state.ga_running,
            ga_generation: state.ga_generation,
            ga_best_fitness: state.ga_best_fitness,
            ga_best_config_json: state.ga_best_config_json.clone(),
            ga_evaluating: state.ga_evaluating,
            ga_eval_progress: state.ga_eval_progress,
            temperature_c,
            ga_pacing,
            ga_pacing_reason,
            ga_total_evaluations: crate::ga::ga_total_evaluations(),
            ga_active_eval_seed: state.ga_active_eval_seed,
            ga_ramp_active,
            ga_ramp_population,
            ga_ramp_worker_cap,
            ga_ramp_sim_time_ms,
            ga_ramp_eval_ms,
            ga_ramp_eval_neurons,
            ga_ramp_eval_conns,
            comm_protocol,
            peer_comm_protocols,
            telemetry_source: external_telemetry
                .as_ref()
                .map(|snapshot| snapshot.source.clone())
                .unwrap_or_default(),
            telemetry_ts_ms: external_telemetry
                .as_ref()
                .map(|snapshot| snapshot.ts_ms)
                .unwrap_or(0),
            telemetry_cpu_usage_pct: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.cpu_usage_pct)
                .unwrap_or(0.0),
            telemetry_mem_used_pct: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.mem_used_pct)
                .unwrap_or(0.0),
            telemetry_net_rx_bps: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.net_rx_bps)
                .unwrap_or(0.0),
            telemetry_net_tx_bps: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.net_tx_bps)
                .unwrap_or(0.0),
            telemetry_disk_used_pct: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.disk_used_pct)
                .unwrap_or(0.0),
            telemetry_disk_read_bps: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.disk_read_bps)
                .unwrap_or(0.0),
            telemetry_disk_write_bps: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.disk_write_bps)
                .unwrap_or(0.0),
            telemetry_gpu_util_pct: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.gpu_util_pct)
                .unwrap_or(0.0),
            telemetry_gpu_temp_c: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.gpu_temp_c)
                .unwrap_or(0.0),
            telemetry_gpu_power_w: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.gpu_power_w)
                .unwrap_or(0.0),
            telemetry_gpu_mem_used_pct: external_telemetry
                .as_ref()
                .and_then(|snapshot| snapshot.gpu_mem_used_pct)
                .unwrap_or(0.0),
            telemetry_recent_action_count: external_telemetry
                .as_ref()
                .map(|snapshot| snapshot.recent_action_count)
                .unwrap_or(0),
            process_rss_bytes: own.rss_bytes.unwrap_or(0),
            process_rss_peak_bytes: own.rss_peak_bytes.unwrap_or(0),
            memory_limit_bytes: own.limit_bytes.unwrap_or(0),
            memory_headroom_bytes: own.headroom_bytes.unwrap_or(0),
            pressure_level: own.level.as_u32(),
            psi_memory_some_avg10: own.psi_memory_some_avg10.unwrap_or(0.0),
            load1: own.load1.unwrap_or(0.0),
            threads: own.threads.unwrap_or(0),
            disk_free_bytes: disk_free,
        }
    }

    /// Convert only authenticated, currently enrolled stable-worker sessions
    /// into the placement planner's deterministic resource contract. The
    /// caller supplies the explicit compute allow-list and deployment facts
    /// that generic heartbeats cannot prove (storage, network budget and
    /// failure domain). Discovery and an unscoped telemetry observation never
    /// become placement authority through this method.
    #[cfg(feature = "stable_executor_live")]
    pub async fn get_placement_resource_observations(
        &self,
        allowed_nodes: &std::collections::BTreeSet<String>,
        failure_domains: &std::collections::BTreeMap<String, String>,
        numerical_profile: &str,
        storage_bytes_per_node: u64,
        network_bytes_per_second_per_node: u64,
    ) -> Vec<crate::placement::ResourceObservation> {
        if numerical_profile.trim().is_empty()
            || storage_bytes_per_node == 0
            || network_bytes_per_second_per_node == 0
        {
            return Vec::new();
        }
        let state = self.state.read().await;
        let now = std::time::Instant::now();
        let mut observations = Vec::new();
        for (node_id, node) in &state.nodes {
            if !allowed_nodes.contains(node_id)
                || !state
                    .last_heartbeat
                    .get(node_id)
                    .is_some_and(|last| now.duration_since(*last) <= PEER_STALE_AFTER)
                || !node.stable_executor_capabilities.iter().any(|capability| {
                    capability.profile == crate::stable_worker::STABLE_EXECUTOR_PROFILE
                        && capability.activation_schema_version
                            == crate::stable_worker::STABLE_WORKER_ACTIVATION_SCHEMA_VERSION
                })
            {
                continue;
            }
            let Some(failure_domain) = failure_domains.get(node_id) else {
                continue;
            };
            let resources = node.resources.clone().unwrap_or_default();
            let (total_ram, available_ram) = node_usable_memory(&resources);
            let capacity_units = if resources.capacity_score.is_finite() {
                (resources.capacity_score.max(0.001) * 1_000.0)
                    .round()
                    .min(u64::MAX as f32) as u64
            } else {
                0
            };
            let cpu_pct = if resources.telemetry_cpu_usage_pct.is_finite()
                && resources.telemetry_cpu_usage_pct > 0.0
            {
                resources.telemetry_cpu_usage_pct
            } else {
                resources.cpu_usage
            };
            let cpu_pressure = (cpu_pct.clamp(0.0, 100.0) * 10.0).round() as u16;
            let memory_pressure = if total_ram == 0 {
                1_000
            } else {
                1_000u64
                    .saturating_sub(available_ram.saturating_mul(1_000) / total_ram)
                    .min(1_000) as u16
            };
            let thermal_pressure =
                if resources.temperature_c.is_finite() && resources.temperature_c >= 0.0 {
                    ((resources.temperature_c - 40.0).max(0.0) * 16.6667)
                        .round()
                        .clamp(0.0, 1_000.0) as u16
                } else {
                    0
                };
            observations.push(crate::placement::ResourceObservation {
                node_id: node_id.clone(),
                device_id: format!("{node_id}-cpu"),
                healthy: true,
                enrolled: true,
                compute_authorised: true,
                failure_domain: failure_domain.clone(),
                numerical_profiles: vec![numerical_profile.to_owned()],
                capacity_units,
                reserved_capacity_units: 0,
                memory_bytes: total_ram,
                reserved_memory_bytes: total_ram.saturating_sub(available_ram),
                storage_bytes: storage_bytes_per_node,
                reserved_storage_bytes: 0,
                network_bytes_per_second: network_bytes_per_second_per_node,
                reserved_network_bytes_per_second: 0,
                cpu_pressure_milli: cpu_pressure,
                memory_pressure_milli: memory_pressure,
                network_pressure_milli: 0,
                thermal_pressure_milli: thermal_pressure,
            });
        }
        observations.sort_by(|left, right| left.node_id.cmp(&right.node_id));
        observations
    }

    /// Return a logical placement boundary observed from an authoritative
    /// stable registration. Wall-clock time is intentionally never converted
    /// into biological time. A brain without a registered stable owner starts
    /// at the zero boundary and must publish its initial plan before any
    /// movement can be considered.
    #[cfg(feature = "stable_executor_live")]
    pub async fn get_authoritative_placement_tag(
        &self,
        network_id: &str,
        brain_id: crate::deterministic::BrainId,
    ) -> LogicalTag {
        let state = self.state.read().await;
        state
            .nodes
            .values()
            .flat_map(|node| node.stable_executors.iter())
            .filter(|registration| {
                registration.network_id == network_id
                    && registration.brain_id == brain_id.raw()
                    && registration.authoritative
            })
            .map(|registration| {
                LogicalTag::new(registration.current_tick, registration.current_microstep)
            })
            .max()
            .unwrap_or(LogicalTag::ZERO)
    }

    pub async fn get_network_resources(&self) -> HashMap<String, NetworkResources> {
        let (networks, load_fingerprints) = {
            let state = self.state.read().await;
            (
                state
                    .networks
                    .iter()
                    .map(|(id, network)| (id.clone(), network.clone()))
                    .collect::<Vec<_>>(),
                state.network_load_fingerprints.clone(),
            )
        };
        let cached_snapshots = self
            .network_resource_cache
            .read()
            .ok()
            .map(|cache| cache.clone())
            .unwrap_or_default();
        let current_network_ids = networks
            .iter()
            .map(|(network_id, _)| network_id.clone())
            .collect::<HashSet<_>>();
        let mut refreshed_snapshots = Vec::new();
        let mut resources = HashMap::new();
        for (network_id, net_arc) in networks {
            let load_fingerprint = load_fingerprints
                .get(&network_id)
                .copied()
                .unwrap_or_default();
            let mut snapshot = match net_arc.try_read() {
                Ok(net) => {
                    let snapshot = managed_network_resource_snapshot(&net, load_fingerprint);
                    refreshed_snapshots.push((network_id.clone(), snapshot.clone()));
                    snapshot
                }
                Err(_) => cached_snapshots
                    .get(&network_id)
                    .cloned()
                    .unwrap_or_default(),
            };
            snapshot.network.load_fingerprint = load_fingerprint;
            resources.insert(network_id, snapshot.network);
        }
        if let Ok(mut cache) = self.network_resource_cache.write() {
            cache.retain(|network_id, _| current_network_ids.contains(network_id));
            cache.extend(refreshed_snapshots);
        }
        resources
    }

    /// Report the local stable executor capabilities for authenticated
    /// orchestrator observation. A non-stable build reports no capability and
    /// therefore cannot accidentally present a compatibility Runner as a
    /// stable shard owner.
    pub async fn get_stable_executor_registrations(&self) -> Vec<StableExecutorRegistration> {
        let mut registrations = Vec::new();
        #[cfg(feature = "stable_executor_live")]
        {
            let networks = self
                .state
                .read()
                .await
                .networks
                .iter()
                .map(|(network_id, network)| (network_id.clone(), network.clone()))
                .collect::<Vec<_>>();
            for (network_id, network) in networks {
                // A stable registration is a heartbeat observation, not an
                // operation that may delay the control plane. Omit this
                // sample while the simulation owns its network lock; the
                // next heartbeat will publish a fresh authority view.
                let Ok(network) = network.try_read() else {
                    continue;
                };
                if let Some(executor) = network.stable_executor.as_ref() {
                    registrations.push(stable_registration_to_proto(
                        executor.registration_identity(network_id),
                    ));
                }
            }
        }

        // Partial workers are registered in the stable data plane rather than
        // in `ManagedNetwork`. Publish only durable receiver observations and
        // never infer an executor from a resource or discovery report.
        let network_names = self
            .stable_worker_networks
            .read()
            .ok()
            .map(|map| map.clone());
        let limits = self.stable_worker_limits.read().ok().map(|map| map.clone());
        if let (Some(network_names), Some(limits)) = (network_names, limits) {
            if let Ok(snapshots) = self.stable_shard_data_plane.registry().snapshots() {
                for snapshot in snapshots {
                    let Some(network_id) = network_names.get(&snapshot.brain_id) else {
                        continue;
                    };
                    let Some((max_input_events, max_steps_per_poll)) =
                        limits.get(&snapshot.brain_id)
                    else {
                        continue;
                    };
                    let application_acks = snapshot
                        .checkpoints
                        .iter()
                        .map(|checkpoint| StableShardApplicationAck {
                            shard_id: checkpoint.shard_id.raw(),
                            brain_id: snapshot.brain_id.raw(),
                            topology_generation: snapshot.topology_generation.raw(),
                            partition_generation: snapshot.partition_generation.raw(),
                            plan_digest: snapshot.plan_digest.to_string(),
                            lease_term: snapshot.lease_term.raw(),
                            fencing_token: snapshot.fencing_token,
                            applied_tick: checkpoint.current_tag.tick,
                            applied_microstep: checkpoint.current_tag.microstep,
                            state_digest: checkpoint.checkpoint_digest.to_string(),
                            durable_wal_sequence: None,
                            committed: true,
                        })
                        .collect::<Vec<_>>();
                    let registration = StableWorkerRegistration {
                        schema_version:
                            crate::stable_worker::STABLE_WORKER_REGISTRATION_SCHEMA_VERSION,
                        profile: crate::stable_worker::STABLE_EXECUTOR_PROFILE.to_owned(),
                        network_id: network_id.clone(),
                        brain_id: snapshot.brain_id.raw(),
                        topology_generation: snapshot.topology_generation.raw(),
                        partition_generation: snapshot.partition_generation.raw(),
                        topology_digest: snapshot.topology_digest.to_string(),
                        plan_digest: snapshot.plan_digest.to_string(),
                        shard_ids: snapshot.shard_ids.iter().map(|id| id.raw()).collect(),
                        owned_shard_ids: snapshot
                            .owned_shard_ids
                            .iter()
                            .map(|id| id.raw())
                            .collect(),
                        application_acks,
                        lease_term: snapshot.lease_term.raw(),
                        fencing_token: snapshot.fencing_token,
                        current_tick: snapshot.current_tag.tick,
                        current_microstep: snapshot.current_tag.microstep,
                        state_digest: snapshot.state_digest.to_string(),
                        max_input_events: *max_input_events,
                        max_steps_per_poll: *max_steps_per_poll,
                        authoritative: true,
                    };
                    if registration.validate().is_ok() {
                        registrations.push(stable_registration_to_proto(registration));
                    }
                }
            }
        }
        registrations.sort_by(|left, right| left.network_id.cmp(&right.network_id));
        registrations
    }

    /// Report an idle worker's ability to accept a future, digest-bound
    /// stable-worker manifest. The capability is deliberately not inferred
    /// from resources or discovery and never grants placement authority.
    pub async fn get_stable_executor_capabilities(&self) -> Vec<proto::StableExecutorCapability> {
        #[cfg(feature = "stable_executor_live")]
        {
            let capability = StableExecutorCapabilityModel {
                schema_version: crate::stable_worker::STABLE_EXECUTOR_CAPABILITY_SCHEMA_VERSION,
                profile: crate::stable_worker::STABLE_EXECUTOR_PROFILE.to_owned(),
                activation_schema_version:
                    crate::stable_worker::STABLE_WORKER_ACTIVATION_SCHEMA_VERSION,
                max_input_events: crate::stable_worker::DEFAULT_STABLE_WORKER_MAX_INPUT_EVENTS,
                max_steps_per_poll: crate::stable_worker::DEFAULT_STABLE_WORKER_MAX_STEPS_PER_POLL,
            };
            return capability
                .validate()
                .map(|_| vec![stable_capability_to_proto(capability)])
                .unwrap_or_default();
        }
        #[cfg(not(feature = "stable_executor_live"))]
        {
            Vec::new()
        }
    }

    async fn spike_targets_for_network(
        &self,
        network_id: &str,
        exclude_node: Option<&str>,
    ) -> Vec<(String, String)> {
        let state = self.state.read().await;
        if state.is_orchestrator {
            if let Some(net) = state.network_registry.get(network_id) {
                let mut targets = Vec::new();
                for (node_id, addr) in &state.peers {
                    if Some(node_id.as_str()) == exclude_node {
                        continue;
                    }
                    if net.distribution.contains_key(node_id) {
                        targets.push((node_id.clone(), addr.clone()));
                    }
                }
                return targets;
            }
            return Vec::new();
        }
        if let Some(peers) = state.network_peers.get(network_id) {
            let mut targets = Vec::new();
            for node_id in peers {
                if node_id == &state.node_id {
                    continue;
                }
                if let Some(addr) = state.peers.get(node_id) {
                    targets.push((node_id.clone(), addr.clone()));
                }
            }
            if !targets.is_empty() {
                return targets;
            }
        }
        if let Some(addr) = state._orchestrator_addr.clone() {
            return vec![("orchestrator".to_string(), addr)];
        }
        Vec::new()
    }

    async fn send_spike_batches_burst(
        &self,
        key: &str,
        addr: &str,
        batches: Vec<SpikeBatch>,
    ) -> Result<(), String> {
        if batches.is_empty() {
            return Ok(());
        }

        let cached_client = {
            let state = self.state.read().await;
            state.clients.get(key).cloned()
        };

        let mut client = if let Some(client) = cached_client {
            client
        } else {
            connect_peer_with_timeout(addr, SPIKE_BURST_CONNECT_TIMEOUT).await?
        };

        let (tx, rx) = mpsc::channel::<SpikeBatch>(batches.len().clamp(1, 256));
        let outbound = tokio_stream::wrappers::ReceiverStream::new(rx);
        let sender_node_id = self.state.read().await.node_id.clone();
        let request = authenticated_request(outbound, &sender_node_id)?;
        let response = client
            .stream_spikes(request)
            .await
            .map_err(|e| format!("burst stream start {} failed: {}", key, e))?;
        let mut inbound = response.into_inner();
        let drain =
            tokio::spawn(async move { while let Ok(Some(_msg)) = inbound.message().await {} });

        for batch in batches {
            tx.send(batch)
                .await
                .map_err(|e| format!("burst stream send {} failed: {}", key, e))?;
        }
        drop(tx);
        let _ = tokio::time::timeout(Duration::from_millis(20), drain).await;

        let mut state = self.state.write().await;
        state.clients.insert(key.to_string(), client);
        Ok(())
    }

    async fn request_spike_stream(&self, key: String, addr: String) {
        let now = std::time::Instant::now();
        {
            let mut state = self.state.write().await;
            if let Some(next) = state.spike_stream_backoff.get(&key) {
                if *next > now {
                    return;
                }
            }
            state
                .spike_stream_backoff
                .insert(key.clone(), now + Duration::from_secs(2));
        }

        let node = self.clone();
        tokio::spawn(async move {
            let mut client = match connect_peer(&addr).await {
                Ok(c) => c,
                Err(e) => {
                    nm_err!("[warn] spike stream connect {} failed: {}", addr, e);
                    return;
                }
            };

            let (tx, rx) = mpsc::channel::<SpikeBatch>(256);
            let outbound = tokio_stream::wrappers::ReceiverStream::new(rx);
            let sender_node_id = node.state.read().await.node_id.clone();
            let request = match authenticated_request(outbound, &sender_node_id) {
                Ok(request) => request,
                Err(error) => {
                    nm_err!(
                        "[warn] spike stream authentication {} failed: {}",
                        addr,
                        error
                    );
                    return;
                }
            };
            let response = match tokio::time::timeout(
                SPIKE_STREAM_START_TIMEOUT,
                client.stream_spikes(request),
            )
            .await
            {
                Ok(response) => response,
                Err(_) => {
                    nm_err!(
                        "[warn] spike stream start {} timed out after {:?}",
                        addr,
                        SPIKE_STREAM_START_TIMEOUT
                    );
                    return;
                }
            };

            let mut inbound = match response {
                Ok(resp) => {
                    {
                        let mut state = node.state.write().await;
                        state
                            .spike_streams
                            .insert(key.clone(), SpikeStreamHandle { tx });
                    }
                    resp.into_inner()
                }
                Err(e) => {
                    nm_err!("[warn] spike stream start {} failed: {}", addr, e);
                    return;
                }
            };

            while let Ok(Some(_msg)) = inbound.message().await {}

            let mut state = node.state.write().await;
            state.spike_streams.remove(&key);
        });
    }

    /// Admit one received batch. The batch is staged in its network's ingress
    /// mailbox and applied by the network worker at its next step, so this
    /// receive path never waits for the Runner lock: a step can hold that lock
    /// for seconds, and one peer stream carries the spikes of every network.
    async fn handle_incoming_spike_batch(&self, batch: SpikeBatch, exclude_node: Option<String>) {
        let (ingress, is_orchestrator) = {
            let state_lock = self.state.read().await;
            (
                state_lock
                    .sensory_ingress_mailboxes
                    .get(&batch.network_id)
                    .cloned(),
                state_lock.is_orchestrator,
            )
        };

        let relay = is_orchestrator.then(|| batch.clone());
        if let Some(ingress) = ingress {
            stage_incoming_spike_batch(&ingress, batch);
        }

        if let Some(batch) = relay {
            self.relay_spike_batch(batch, exclude_node).await;
        }
    }

    /// Queue a received batch for the network's other shards. Each target's
    /// drain task does the sending, so the receive loop never waits on
    /// outbound transport (a burst fallback waits up to its timeout).
    async fn relay_spike_batch(&self, batch: SpikeBatch, exclude_node: Option<String>) {
        let targets = self
            .spike_targets_for_network(&batch.network_id, exclude_node.as_deref())
            .await;
        for (key, address) in targets {
            let (accepted, start_drain) = {
                let mut queues = self
                    .spike_relay_queues
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let target = queues.entry(key.clone()).or_default();
                target.address = address;
                let accepted = target
                    .networks
                    .entry(batch.network_id.clone())
                    .or_default()
                    .stage(batch.clone());
                (accepted, !std::mem::replace(&mut target.draining, true))
            };
            if !accepted {
                let dropped = self
                    .spike_relays_dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1;
                if dropped.is_power_of_two() {
                    nm_err!(
                        "[warn] dropped {} orchestrator spike relays beyond the {} channel bound of a target queue",
                        dropped,
                        MAX_STAGED_REMOTE_LAYER_CHANNELS
                    );
                }
            }
            if start_drain {
                let node = self.clone();
                tokio::spawn(async move { node.drain_spike_relay(key).await });
            }
        }
    }

    /// Send one target's queued relays, oldest first, until its queue is
    /// empty. Only this task sends relays to that target.
    async fn drain_spike_relay(&self, key: String) {
        loop {
            let (address, rounds) = {
                let mut queues = self
                    .spike_relay_queues
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(target) = queues.get_mut(&key) else {
                    return;
                };
                let rounds = target
                    .networks
                    .iter_mut()
                    .map(|(network_id, staged)| {
                        (network_id.clone(), staged.take_in_arrival_order())
                    })
                    .filter(|(_, batches)| !batches.is_empty())
                    .collect::<Vec<_>>();
                if rounds.is_empty() {
                    queues.remove(&key);
                    return;
                }
                (target.address.clone(), rounds)
            };
            for (network_id, batches) in rounds {
                self.send_spike_batches_to(
                    &network_id,
                    &batches,
                    vec![(key.clone(), address.clone())],
                )
                .await;
            }
        }
    }

    /// Send the inter-node boundary through the authoritative causal service.
    /// This path intentionally has no legacy fallback: once selected, an
    /// admission failure is visible and the event remains unsent for retry.
    #[cfg(feature = "replicated_durability")]
    async fn send_causal_batches(
        &self,
        network_id: &str,
        peer_id: &str,
        addr: &str,
        batches: &[SpikeBatch],
    ) -> Result<(), String> {
        // Keep durable outbox reservation and acknowledgement serialised from
        // the sender's point of view. If the stream fails, entries remain on
        // disk and the next attempt retransmits the same bounded prefix.
        let send_guard = {
            let state = self.state.read().await;
            state.causal_send_guard.clone()
        };
        let _send_guard = send_guard.lock().await;
        let (lease_term, partition_generation, entries) = {
            let network = {
                let state = self.state.read().await;
                state.networks.get(network_id).cloned()
            }
            .ok_or_else(|| format!("causal network {network_id} is not loaded"))?;
            let mut network = network.write().await;
            let owner = network
                .durable_owner
                .as_mut()
                .ok_or_else(|| "live causal transport requires a durable shard owner".to_owned())?;
            let durable_batches = batches
                .iter()
                .map(|batch| crate::managed_durability::DurableCausalBatch {
                    layer_index: batch.layer_index,
                    step_index: batch.step_index,
                    is_backward: batch.is_backward,
                    spike_indices: batch.spike_indices.clone(),
                    aer_payload: batch.aer_payload.clone(),
                    aer_base: batch.aer_base,
                    membrane_v: batch.membrane_v.clone(),
                })
                .collect::<Vec<_>>();
            // The managed step reserves the exact destination suffix in the
            // same durable commit as the biological state. Transmission may
            // only read that reservation; appending here would duplicate a
            // committed event every time the sender retries or forwards it.
            let entries = owner
                .pending_causal_outbox(peer_id)
                .map_err(|error| format!("causal outbox read failed: {error}"))?;
            if !durable_batches.is_empty() {
                let suffix_matches = entries.len() >= durable_batches.len()
                    && entries[entries.len() - durable_batches.len()..]
                        .iter()
                        .map(|entry| &entry.batch)
                        .eq(durable_batches.iter());
                if !suffix_matches {
                    return Err(
                        "causal batches were not present in the committed outbox suffix".to_owned(),
                    );
                }
            }
            (owner.lease_term(), owner.partition_generation(), entries)
        };
        if entries.is_empty() {
            return Ok(());
        }
        let brain = crate::managed_durability::managed_brain_id(network_id);
        let sender_node_id = {
            let state = self.state.read().await;
            state.node_id.clone()
        };
        let stream =
            crate::managed_durability::managed_link_stream_id(network_id, &sender_node_id, peer_id);
        let route = crate::managed_durability::managed_route_id(network_id);
        let mut frames = Vec::with_capacity(entries.len());
        for entry in &entries {
            let event = crate::managed_durability::managed_link_event_id(
                network_id,
                &sender_node_id,
                peer_id,
                entry.sequence,
            );
            let batch = &entry.batch;
            let ingress = CausalSpikeIngress {
                schema_version: CAUSAL_INGRESS_SCHEMA_VERSION,
                network_id: network_id.to_owned(),
                layer_index: batch.layer_index,
                step_index: batch.step_index,
                is_backward: batch.is_backward,
                spike_indices: batch.spike_indices.clone(),
                aer_payload: batch.aer_payload.clone(),
                aer_base: batch.aer_base,
                membrane_v: batch.membrane_v.clone(),
            };
            let payload = serde_json::to_vec(&ingress)
                .map_err(|error| format!("encode causal ingress: {error}"))?;
            let envelope = crate::data_plane::CausalEnvelope {
                schema_version: crate::deterministic::SchemaVersion::CURRENT,
                brain,
                stream,
                sequence: entry.sequence,
                lease_term,
                route,
                partition_generation,
                source: None,
                target: None,
                tag: crate::deterministic::LogicalTag::new(
                    u64::try_from(batch.step_index.max(0)).unwrap_or(0),
                    0,
                ),
                event,
                stage: crate::deterministic::EventStage::SpikeDecision,
                kind: crate::data_plane::EnvelopeKind::Event,
                payload,
                deferred_from_nonconvergence: false,
            };
            frames.push(crate::causal_transport::proto::CausalEventEnvelope::from(
                &envelope,
            ));
            if let Some(frame) = frames.last_mut() {
                frame.sender_node_id = sender_node_id.clone();
            }
        }

        let target = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.to_owned()
        } else {
            format!("http://{addr}")
        };
        let endpoint = crate::management::grpc_client_endpoint(&target)
            .map_err(|error| format!("causal endpoint configuration failed: {error}"))?;
        let mut client = CausalDataPlaneClient::connect(endpoint)
            .await
            .map_err(|error| format!("causal connect to {target} failed: {error}"))?
            .max_decoding_message_size(grpc_max_message_bytes())
            .max_encoding_message_size(grpc_max_message_bytes());
        let (sender, receiver) = mpsc::channel::<crate::causal_transport::proto::CausalEventEnvelope>(
            entries.len().clamp(1, 256),
        );
        let mut stream_request =
            Request::new(tokio_stream::wrappers::ReceiverStream::new(receiver));
        if live_causal_transport_enabled() {
            let token = std::env::var("NM_CAUSAL_NODE_TOKEN")
                .map_err(|_| "live causal transport requires NM_CAUSAL_NODE_TOKEN".to_owned())?;
            let node_header = tonic::metadata::MetadataValue::try_from(sender_node_id.as_str())
                .map_err(|_| "causal sender node identity is not valid metadata".to_owned())?;
            let token_header = tonic::metadata::MetadataValue::try_from(token.as_str())
                .map_err(|_| "causal sender credential is not valid metadata".to_owned())?;
            stream_request
                .metadata_mut()
                .insert("x-aarnn-node-id", node_header);
            stream_request
                .metadata_mut()
                .insert("x-aarnn-node-token", token_header);
        }
        let response =
            tokio::time::timeout(spike_burst_timeout(), client.stream_events(stream_request))
                .await
                .map_err(|_| "causal stream start timed out".to_owned())?
                .map_err(|error| format!("causal stream start failed: {error}"))?;
        let mut inbound = response.into_inner();
        for frame in &frames {
            sender
                .send(frame.clone())
                .await
                .map_err(|_| "causal stream request channel closed".to_owned())?;
        }
        drop(sender);
        let mut acknowledged = 0usize;
        while let Some(frame) = inbound
            .message()
            .await
            .map_err(|error| format!("causal acknowledgement failed: {error}"))?
        {
            let expected_frame = frames
                .get(acknowledged)
                .ok_or_else(|| "causal acknowledgement exceeded the sent batch".to_owned())?;
            if &frame != expected_frame {
                return Err(format!(
                    "causal acknowledgement mismatch at batch position {acknowledged}"
                ));
            }
            let sequence = frame.sequence;
            let expected = entries[acknowledged].sequence;
            if sequence != expected {
                return Err(format!(
                    "causal acknowledgement sequence mismatch: expected {expected}, received {sequence}"
                ));
            }
            acknowledged += 1;
        }
        if acknowledged != entries.len() {
            return Err(format!(
                "causal stream closed after {acknowledged}/{} acknowledgements",
                entries.len()
            ));
        }
        let last_sequence = entries
            .last()
            .map(|entry| entry.sequence)
            .ok_or_else(|| "causal outbox returned no entries".to_owned())?;
        let network = {
            let state = self.state.read().await;
            state.networks.get(network_id).cloned()
        }
        .ok_or_else(|| format!("causal network {network_id} is not loaded"))?;
        let mut network = network.write().await;
        let owner = network
            .durable_owner
            .as_mut()
            .ok_or_else(|| "live causal transport requires a durable shard owner".to_owned())?;
        owner
            .acknowledge_causal_outbox(peer_id, last_sequence)
            .map_err(|error| format!("causal outbox acknowledgement failed: {error}"))?;
        Ok(())
    }

    #[cfg(not(feature = "replicated_durability"))]
    async fn send_causal_batches(
        &self,
        _network_id: &str,
        _peer_id: &str,
        _addr: &str,
        _batches: &[SpikeBatch],
    ) -> Result<(), String> {
        Err("live causal transport requires replicated_durability".to_owned())
    }

    #[cfg(feature = "openmpi")]
    async fn send_spike_batches_mpi(
        &self,
        key: &str,
        dest_rank: i32,
        batches: Vec<SpikeBatch>,
    ) -> Result<(), String> {
        if batches.is_empty() {
            return Ok(());
        }
        for batch in batches {
            let payload = batch.encode_to_vec();
            crate::openmpi_runtime::send_tagged_bytes(
                dest_rank,
                crate::openmpi_runtime::SPIKE_TRANSPORT_TAG,
                &payload,
            )
            .map_err(|e| format!("MPI send to {} (rank {}) failed: {}", key, dest_rank, e))?;
        }
        Ok(())
    }

    #[cfg(not(feature = "openmpi"))]
    async fn send_spike_batches_mpi(
        &self,
        _key: &str,
        _dest_rank: i32,
        _batches: Vec<SpikeBatch>,
    ) -> Result<(), String> {
        Err("MPI transport not compiled in".to_string())
    }

    pub async fn start_optional_mpi_spike_receiver(&self) {
        // MPI carries the legacy SpikeBatch contract and therefore cannot be
        // active beside the authoritative causal profile. A transport
        // fallback here would allow one committed boundary to arrive through
        // two independent sequence/deduplication domains.
        if live_causal_transport_enabled() {
            return;
        }
        #[cfg(not(feature = "openmpi"))]
        {
            return;
        }
        #[cfg(feature = "openmpi")]
        {
            if !crate::openmpi_runtime::spike_transport_available() {
                return;
            }
            {
                let mut state = self.state.write().await;
                if state.mpi_receiver_started {
                    return;
                }
                state.mpi_receiver_started = true;
            }
            let node = self.clone();
            tokio::spawn(async move {
                nm_log!("[info] MPI spike transport receiver enabled");
                loop {
                    match crate::openmpi_runtime::try_recv_tagged_bytes(
                        crate::openmpi_runtime::SPIKE_TRANSPORT_TAG,
                    ) {
                        Ok(Some((src_rank, payload))) => {
                            let batch = match SpikeBatch::decode(payload.as_slice()) {
                                Ok(batch) => batch,
                                Err(e) => {
                                    nm_err!(
                                        "[warn] failed to decode MPI spike payload from rank {}: {}",
                                        src_rank,
                                        e
                                    );
                                    continue;
                                }
                            };
                            let exclude_node = {
                                let state = node.state.read().await;
                                peer_id_from_mpi_rank(&state, src_rank)
                            };
                            node.handle_incoming_spike_batch(batch, exclude_node).await;
                        }
                        Ok(None) => {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        Err(e) => {
                            nm_err!("[warn] MPI spike receive failed: {}", e);
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                }
            });
        }
    }

    async fn send_spike_batches(
        &self,
        network_id: &str,
        batches: &[SpikeBatch],
        exclude_node: Option<&str>,
    ) {
        if batches.is_empty() && !live_causal_transport_enabled() {
            return;
        }
        let targets = self
            .spike_targets_for_network(network_id, exclude_node)
            .await;
        self.send_spike_batches_to(network_id, batches, targets)
            .await;
    }

    async fn send_spike_batches_to(
        &self,
        network_id: &str,
        batches: &[SpikeBatch],
        targets: Vec<(String, String)>,
    ) {
        if targets.is_empty() {
            return;
        }

        // The live causal profile is an exclusive transport selection. It
        // must never send a legacy batch as a fallback after an authoritative
        // causal admission has been attempted, otherwise a retry could apply
        // the same neural boundary through two independent paths.
        if live_causal_transport_enabled() {
            let deliveries =
                futures_util::future::join_all(targets.into_iter().map(|(key, addr)| async move {
                    let result = self
                        .send_causal_batches(network_id, &key, &addr, batches)
                        .await;
                    (key, result)
                }))
                .await;
            for (key, result) in deliveries {
                if let Err(error) = result {
                    nm_err!(
                        "[warn] authoritative causal forwarding to {} failed: {}",
                        key,
                        error
                    );
                    let mut state = self.state.write().await;
                    state.record_spike_drop(&key, batches.len() as u64);
                }
            }
            return;
        }

        let mut forwarding_tasks = Vec::with_capacity(targets.len());
        for (key, addr) in targets {
            let node = self.clone();
            let batches = batches.to_vec();
            forwarding_tasks.push(tokio::spawn(async move {
                #[cfg(feature = "openmpi")]
                let mpi_rank_opt = if crate::openmpi_runtime::spike_transport_available() {
                    mpi_rank_from_node_id(&key)
                } else {
                    None
                };
                #[cfg(not(feature = "openmpi"))]
                let mpi_rank_opt: Option<i32> = None;

                let (sender_opt, preferred_transport) = {
                    let mut state = node.state.write().await;
                    let sender_opt = if let Some(handle) = state.spike_streams.get(&key) {
                        if !handle.tx.is_closed() {
                            Some(handle.tx.clone())
                        } else {
                            state.spike_streams.remove(&key);
                            None
                        }
                    } else {
                        None
                    };
                    let preferred = state.choose_spike_transport(
                        &key,
                        sender_opt.is_some(),
                        mpi_rank_opt.is_some(),
                    );
                    (sender_opt, preferred)
                };

                let mut methods = vec![preferred_transport];
                if mpi_rank_opt.is_some() && !methods.contains(&SpikeTransportMethod::Mpi) {
                    methods.push(SpikeTransportMethod::Mpi);
                }
                if preferred_transport != SpikeTransportMethod::PersistentStream
                    && sender_opt.is_some()
                {
                    methods.push(SpikeTransportMethod::PersistentStream);
                }
                if !methods.contains(&SpikeTransportMethod::BurstStream) {
                    methods.push(SpikeTransportMethod::BurstStream);
                }

                let mut remaining: Vec<SpikeBatch> = batches.to_vec();
                let mut delivered = false;

                for method in methods {
                    if remaining.is_empty() {
                        delivered = true;
                        break;
                    }

                    match method {
                        SpikeTransportMethod::Mpi => {
                            let Some(dest_rank) = mpi_rank_opt else {
                                let mut state = node.state.write().await;
                                state.record_spike_transport_failure(&key, method);
                                continue;
                            };
                            let mpi_start = std::time::Instant::now();
                            match node
                                .send_spike_batches_mpi(&key, dest_rank, remaining.clone())
                                .await
                            {
                                Ok(()) => {
                                    let mut state = node.state.write().await;
                                    state.record_spike_transport_success(
                                        &key,
                                        method,
                                        mpi_start.elapsed(),
                                    );
                                    remaining.clear();
                                    delivered = true;
                                    break;
                                }
                                Err(e) => {
                                    nm_err!("[warn] MPI spike forwarding to {} failed: {}", key, e);
                                    let mut state = node.state.write().await;
                                    state.record_spike_transport_failure(&key, method);
                                }
                            }
                        }
                        SpikeTransportMethod::PersistentStream => {
                            let Some(sender) = sender_opt.clone() else {
                                let mut state = node.state.write().await;
                                state.record_spike_transport_failure(&key, method);
                                continue;
                            };
                            let stream_start = std::time::Instant::now();
                            let mut sent_count = 0usize;
                            let mut stream_closed = false;
                            for batch in &remaining {
                                match sender.try_send(batch.clone()) {
                                    Ok(_) => sent_count += 1,
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => break,
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                        stream_closed = true;
                                        break;
                                    }
                                }
                            }

                            if sent_count == remaining.len() {
                                let mut state = node.state.write().await;
                                state.record_spike_transport_success(
                                    &key,
                                    method,
                                    stream_start.elapsed(),
                                );
                                delivered = true;
                                break;
                            }

                            remaining = remaining.split_off(sent_count);
                            let mut state = node.state.write().await;
                            state.record_spike_transport_failure(&key, method);
                            if stream_closed {
                                state.spike_streams.remove(&key);
                                state.spike_stream_backoff.insert(
                                    key.clone(),
                                    std::time::Instant::now() + Duration::from_secs(2),
                                );
                            }
                        }
                        SpikeTransportMethod::BurstStream => {
                            node.request_spike_stream(key.clone(), addr.clone()).await;
                            let burst_start = std::time::Instant::now();
                            let burst_result = tokio::time::timeout(
                                spike_burst_timeout(),
                                node.send_spike_batches_burst(&key, &addr, remaining.clone()),
                            )
                            .await;
                            match burst_result {
                                Ok(Ok(())) => {
                                    let mut state = node.state.write().await;
                                    state.record_spike_transport_success(
                                        &key,
                                        method,
                                        burst_start.elapsed(),
                                    );
                                    remaining.clear();
                                    delivered = true;
                                    break;
                                }
                                Ok(Err(e)) => {
                                    nm_err!(
                                        "[warn] burst spike forwarding to {} failed: {}",
                                        key,
                                        e
                                    );
                                    let mut state = node.state.write().await;
                                    state.record_spike_transport_failure(&key, method);
                                }
                                Err(_) => {
                                    nm_err!(
                                        "[warn] burst spike forwarding to {} timed out after {:?}",
                                        key,
                                        spike_burst_timeout()
                                    );
                                    let mut state = node.state.write().await;
                                    state.record_spike_transport_failure(&key, method);
                                }
                            }
                        }
                    }
                }

                if !delivered && !remaining.is_empty() {
                    let mut state = node.state.write().await;
                    state.record_spike_drop(&key, remaining.len() as u64);
                }
            }));
        }
        for task in forwarding_tasks {
            if let Err(error) = task.await {
                nm_err!("[warn] worker spike forwarding task failed: {}", error);
            }
        }
    }

    /// Node and network views for the capacity policy (orchestrator).
    fn refresh_compute_windows(state: &mut NodeState) {
        let mut seen = HashSet::new();
        for (net_id, per_node) in &state.network_runtime_metrics {
            for (node_id, metrics) in per_node {
                let key = (net_id.clone(), node_id.clone());
                state
                    .capacity
                    .compute_windows
                    .entry(key.clone())
                    .or_default()
                    .update(metrics.steps, metrics.compute_ms_total);
                seen.insert(key);
            }
        }
        state
            .capacity
            .compute_windows
            .retain(|key, _| seen.contains(key));
    }

    fn capacity_views(
        state: &NodeState,
    ) -> (
        Vec<crate::autoscale::NodeView>,
        Vec<crate::autoscale::NetworkView>,
    ) {
        let now = std::time::Instant::now();
        let mut node_networks: HashMap<String, Vec<String>> = state
            .nodes
            .keys()
            .map(|node_id| (node_id.clone(), Vec::new()))
            .collect();
        let mut networks = Vec::new();
        for (net_id, status) in &state.network_registry {
            if state.stable_network_ids.contains(net_id) {
                continue;
            }
            let mut owners: Vec<String> = status
                .distribution
                .iter()
                .filter(|(node_id, range)| {
                    !range.layers.is_empty() && state.nodes.contains_key(*node_id)
                })
                .map(|(node_id, _)| node_id.clone())
                .collect();
            owners.sort();
            for owner in &owners {
                node_networks
                    .entry(owner.clone())
                    .or_default()
                    .push(net_id.clone());
            }
            let metrics = state.network_runtime_metrics.get(net_id);
            let owner_metrics = || {
                owners
                    .iter()
                    .filter_map(move |owner| metrics.and_then(|m| m.get(owner)))
            };
            // Mean step compute since the previous tick (see
            // `ComputeWindow`), else the heartbeat's moving average.
            let compute_ms = owners
                .iter()
                .filter_map(|owner| {
                    state
                        .capacity
                        .compute_windows
                        .get(&(net_id.clone(), owner.clone()))
                        .and_then(|window| window.mean_ms)
                        .or_else(|| metrics.and_then(|m| m.get(owner)).map(|m| m.compute_ms))
                })
                .fold(0.0f32, f32::max);
            let current_depth = owner_metrics()
                .map(|m| m.current_aarnn_depth)
                .filter(|depth| *depth > 0)
                .min()
                .unwrap_or(status.desired_aarnn_depth);
            let desired_depth = owner_metrics()
                .map(|m| m.desired_aarnn_depth)
                .max()
                .unwrap_or(status.desired_aarnn_depth)
                .max(status.desired_aarnn_depth);
            let playing = status.playing && owner_metrics().any(|m| m.playing);
            let deployment =
                network_status_deployment(&state.network_snapshots, net_id, &status.config_json)
                    .unwrap_or_default();
            let can_shard_further = should_shard_across_nodes(&deployment)
                && status.num_layers as usize > owners.len()
                && deployment.requested_shard_count(state.nodes.len() + 1) > owners.len();
            networks.push(crate::autoscale::NetworkView {
                id: net_id.clone(),
                owners,
                compute_ms,
                current_depth,
                desired_depth,
                playing,
                can_shard_further,
                resident_for: state
                    .capacity
                    .placed_at
                    .get(net_id)
                    .map(|at| now.duration_since(*at)),
            });
        }
        networks.sort_by(|lhs, rhs| lhs.id.cmp(&rhs.id));
        let mut nodes = state
            .nodes
            .iter()
            .map(|(node_id, status)| {
                let resources = status.resources.clone().unwrap_or_default();
                let (_, available) = node_usable_memory(&resources);
                let headroom = if resources.memory_headroom_bytes > 0 {
                    resources.memory_headroom_bytes.min(available.max(1))
                } else {
                    available
                };
                crate::autoscale::NodeView {
                    id: node_id.clone(),
                    host_cpu_pct: resources.cpu_usage,
                    memory_headroom_bytes: headroom,
                    rss_bytes: resources.process_rss_bytes,
                    networks: node_networks.remove(node_id).unwrap_or_default(),
                }
            })
            .collect::<Vec<_>>();
        nodes.sort_by(|lhs, rhs| lhs.id.cmp(&rhs.id));
        (nodes, networks)
    }

    /// Capacity policy status for `GetSystemStatus`.
    fn autoscale_status(
        state: &NodeState,
        config: &crate::autoscale::AutoscaleConfig,
        provider: &str,
    ) -> proto::AutoscaleStatus {
        let policy = &state.capacity.policy;
        proto::AutoscaleStatus {
            enabled: config.enabled,
            provider: provider.to_owned(),
            nodes: state.nodes.len() as u32,
            min_nodes: config.min_nodes as u32,
            max_nodes: config.max_nodes as u32,
            overloaded_networks: policy.overloaded.iter().cloned().collect(),
            depth_hold_networks: policy.hold.iter().cloned().collect(),
            pending_tickets: policy
                .pending
                .iter()
                .map(|pending| {
                    format!(
                        "{}:{}",
                        pending.node_id,
                        pending
                            .ticket
                            .as_ref()
                            .map(|ticket| ticket.ticket.as_str())
                            .unwrap_or("-")
                    )
                })
                .collect(),
            draining_nodes: policy.draining.iter().cloned().collect(),
            provisioned_nodes: policy.provisioned.keys().cloned().collect(),
            events: policy
                .events
                .iter()
                .map(|event| proto::AutoscaleEvent {
                    ts_ms: event.ts_ms,
                    action: event.action.clone(),
                    network_id: event.network_id.clone(),
                    node_id: event.node_id.clone(),
                    reason: event.reason.clone(),
                })
                .collect(),
            cluster_utilisation: policy.utilisation,
            scale_out_requests: policy.scale_out_requests,
            scale_in_releases: policy.scale_in_releases,
            migrations: policy.migrations,
            depth_reductions_permitted: policy.depth_permits,
        }
    }

    /// Run the orchestrator capacity policy (`NM_AUTOSCALE=1`) until
    /// shutdown: evaluate every few seconds and carry out its decisions
    /// (migrate, request or release a node, permit a depth reduction).
    pub async fn run_capacity_policy(&self, mut shutdown: watch::Receiver<bool>) {
        let config = crate::autoscale::AutoscaleConfig::from_env();
        if !config.enabled || !self.state.read().await.is_orchestrator {
            return;
        }
        let provider: Option<Arc<dyn crate::autoscale::CapacityProvider>> =
            match crate::autoscale::provider_from_env() {
                Ok(provider) => provider.map(Arc::from),
                Err(error) => {
                    nm_err!("[autoscale] provider disabled: {}", error);
                    None
                }
            };
        let provider_name = provider
            .as_ref()
            .map(|p| p.name().to_owned())
            .unwrap_or_else(|| "none".to_owned());
        let offload = crate::autoscale::ModelledFpaaPool {
            units: config.fpaa_units,
        };
        let tick = Duration::from_millis(
            std::env::var("NM_AUTOSCALE_TICK_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(5_000)
                .max(250),
        );
        let advertise = std::env::var("NM_AUTOSCALE_ORCHESTRATOR_ADDR").unwrap_or_default();
        let node_prefix =
            std::env::var("NM_AUTOSCALE_NODE_PREFIX").unwrap_or_else(|_| "auto".to_owned());
        let brain_id = std::env::var("NM_BRAIN_ID").unwrap_or_default();
        let mut dry_run_logged: HashMap<String, std::time::Instant> = HashMap::new();
        // While the policy acts, no worker lowers depth on its own: depth
        // falls only for networks the policy permits (last in its order).
        self.state.write().await.capacity.hold_all = !config.dry_run;
        nm_log!(
            "[autoscale] capacity policy on: target {:.1} ms/step, sustain {} s, nodes {}..{}, provider {}, FPAA units {}, order: other node > new node > FPAA > depth{}",
            config.target_step_ms,
            config.sustain.as_secs(),
            config.min_nodes,
            config.max_nodes,
            provider_name,
            config.fpaa_units,
            if config.dry_run {
                " (dry run: proposals only)"
            } else {
                ""
            }
        );
        if let Some(addr) = config.metrics_addr.clone() {
            let node = self.clone();
            let config = config.clone();
            let provider_name = provider_name.clone();
            tokio::spawn(async move {
                node.serve_capacity_metrics(addr, config, provider_name)
                    .await;
            });
        }
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { break; }
                }
                _ = tokio::time::sleep(tick) => {}
            }
            if placement_frozen() {
                continue;
            }
            let actions = {
                let mut state = self.state.write().await;
                Self::refresh_compute_windows(&mut state);
                let (nodes, networks) = Self::capacity_views(&state);
                let now = std::time::Instant::now();
                state.capacity.policy.evaluate(
                    &config,
                    now,
                    &nodes,
                    &networks,
                    provider.is_some(),
                    &offload,
                )
            };
            if config.dry_run {
                // Log each proposal once a minute per (action, target); act
                // on nothing and send no depth hold.
                let mut state = self.state.write().await;
                state.capacity.policy.hold.clear();
                let now = std::time::Instant::now();
                for action in actions {
                    let (network, node, reason) = action.describe();
                    let key = format!("{}|{network}|{node}", action.kind());
                    if dry_run_logged
                        .get(&key)
                        .is_some_and(|at: &std::time::Instant| {
                            now.duration_since(*at) < Duration::from_secs(60)
                        })
                    {
                        continue;
                    }
                    dry_run_logged.insert(key, now);
                    let kind = format!("proposed_{}", action.kind());
                    let (network, node, reason) =
                        (network.to_owned(), node.to_owned(), reason.to_owned());
                    state
                        .capacity
                        .policy
                        .record(&kind, &network, &node, &reason);
                }
                continue;
            }
            for action in actions {
                self.apply_capacity_action(
                    action,
                    provider.clone(),
                    &advertise,
                    &node_prefix,
                    &brain_id,
                )
                .await;
            }
        }
    }

    async fn apply_capacity_action(
        &self,
        action: crate::autoscale::Action,
        provider: Option<Arc<dyn crate::autoscale::CapacityProvider>>,
        advertise: &str,
        node_prefix: &str,
        brain_id: &str,
    ) {
        use crate::autoscale::Action;
        match action {
            Action::Migrate {
                network,
                from,
                to,
                reason,
            } => {
                {
                    let mut state = self.state.write().await;
                    state.capacity.policy.migrations += 1;
                    state.capacity.policy.record(
                        "migrate",
                        &network,
                        &to,
                        &format!("from {from}: {reason}"),
                    );
                }
                let node = self.clone();
                tokio::spawn(async move {
                    node.migrate_network(network, from, to).await;
                });
            }
            Action::ScaleOut {
                network,
                min_memory_bytes,
                reason,
            } => {
                let Some(provider) = provider else {
                    return;
                };
                let (node_id, request_id) = {
                    let mut state = self.state.write().await;
                    let ids = state.capacity.policy.next_node_id(node_prefix);
                    state.capacity.policy.scale_out_requests += 1;
                    state
                        .capacity
                        .policy
                        .pending
                        .push(crate::autoscale::Pending {
                            node_id: ids.0.clone(),
                            network_id: network.clone(),
                            requested_at: std::time::Instant::now(),
                            ticket: None,
                        });
                    state
                        .capacity
                        .policy
                        .record("scale_out", &network, &ids.0, &reason);
                    ids
                };
                let request = crate::autoscale::CapacityRequest {
                    request_id,
                    node_id: node_id.clone(),
                    brain_id: brain_id.to_owned(),
                    orchestrator: advertise.to_owned(),
                    network_id: network.clone(),
                    reason,
                    min_memory_bytes,
                };
                let result = tokio::task::spawn_blocking(move || provider.request(&request)).await;
                let mut state = self.state.write().await;
                match result {
                    Ok(Ok(ticket)) => {
                        let policy = &mut state.capacity.policy;
                        if let Some(pending) =
                            policy.pending.iter_mut().find(|p| p.node_id == node_id)
                        {
                            pending.ticket = Some(ticket.clone());
                        }
                        policy
                            .provisioned
                            .insert(ticket.node_id.clone(), ticket.clone());
                        policy.record(
                            "scale_out_ticket",
                            &network,
                            &ticket.node_id,
                            &format!("{} ticket {}", ticket.provider, ticket.ticket),
                        );
                    }
                    Ok(Err(error)) => {
                        let policy = &mut state.capacity.policy;
                        policy.pending.retain(|p| p.node_id != node_id);
                        policy.record("error", &network, &node_id, &error);
                    }
                    Err(error) => {
                        let policy = &mut state.capacity.policy;
                        policy.pending.retain(|p| p.node_id != node_id);
                        policy.record("error", &network, &node_id, &error.to_string());
                    }
                }
            }
            Action::FpaaOffload { network, reason } => {
                let mut state = self.state.write().await;
                state.capacity.policy.fpaa_offloads += 1;
                state.capacity.policy.record("fpaa", &network, "", &reason);
            }
            Action::PermitDepth { network, reason } => {
                let mut state = self.state.write().await;
                state.capacity.policy.depth_permits += 1;
                state
                    .capacity
                    .policy
                    .record("depth_permit", &network, "", &reason);
            }
            Action::Drain { node, reason } => {
                // Move every single-target network off the draining node to
                // the least busy remaining node.
                let moves = {
                    let mut state = self.state.write().await;
                    state.capacity.policy.record("drain", "", &node, &reason);
                    let (nodes, networks) = Self::capacity_views(&state);
                    let draining = state.capacity.policy.draining.clone();
                    let mut load: HashMap<String, usize> = nodes
                        .iter()
                        .filter(|n| !draining.contains(&n.id))
                        .map(|n| (n.id.clone(), n.networks.len()))
                        .collect();
                    let mut moves = Vec::new();
                    for net in networks
                        .iter()
                        .filter(|net| net.owners.len() == 1 && net.owners[0] == node)
                    {
                        let Some(target) = load
                            .iter()
                            .min_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
                            .map(|(id, _)| id.clone())
                        else {
                            break;
                        };
                        *load.entry(target.clone()).or_default() += 1;
                        state
                            .capacity
                            .policy
                            .migrating
                            .insert(net.id.clone(), target.clone());
                        state.capacity.policy.migrations += 1;
                        state.capacity.policy.record(
                            "migrate",
                            &net.id,
                            &target,
                            &format!("from {node}: draining under-used node"),
                        );
                        moves.push((net.id.clone(), target));
                    }
                    moves
                };
                for (network, target) in moves {
                    let node_ref = self.clone();
                    let from = node.clone();
                    tokio::spawn(async move {
                        node_ref.migrate_network(network, from, target).await;
                    });
                }
            }
            Action::Release { node, reason } => {
                let ticket = {
                    let state = self.state.read().await;
                    state.capacity.policy.provisioned.get(&node).cloned()
                };
                let (Some(provider), Some(ticket)) = (provider, ticket) else {
                    return;
                };
                let release_ticket = ticket.clone();
                let result =
                    tokio::task::spawn_blocking(move || provider.release(&release_ticket)).await;
                let mut state = self.state.write().await;
                match result {
                    Ok(Ok(())) => {
                        let policy = &mut state.capacity.policy;
                        policy.provisioned.remove(&node);
                        policy.draining.remove(&node);
                        policy.released.insert(node.clone());
                        policy.scale_in_releases += 1;
                        policy.record(
                            "scale_in",
                            "",
                            &node,
                            &format!(
                                "{reason}; released {} ticket {}",
                                ticket.provider, ticket.ticket
                            ),
                        );
                    }
                    Ok(Err(error)) => state.capacity.policy.record("error", "", &node, &error),
                    Err(error) => {
                        state
                            .capacity
                            .policy
                            .record("error", "", &node, &error.to_string())
                    }
                }
            }
        }
    }

    /// Move a single-target network from `from` to `to` with an exact
    /// stop-copy-start handoff: the source stops the network and exports its
    /// final state, the orchestrator holds that state as the network's
    /// payload and pins the placement to `to`, and the next placement pass
    /// loads it there and unloads the source. If the export fails the source
    /// is told to resume.
    pub async fn migrate_network(&self, network: String, from: String, to: String) {
        let started = std::time::Instant::now();
        let source = {
            let state = self.state.read().await;
            connect_addr_for_node(&state, &from).map(|peer_addr| LiveSnapshotSource {
                network_id: network.clone(),
                primary_node_id: Some(from.clone()),
                peer_addr: Some(peer_addr),
                local: false,
            })
        };
        let snapshot = match source {
            Some(source) => self.fetch_live_network_snapshot_with(&source, true).await,
            None => None,
        };
        let Some(snapshot) = snapshot else {
            let mut state = self.state.write().await;
            state.capacity.policy.migrating.remove(&network);
            state.capacity.policy.record(
                "error",
                &network,
                &from,
                "migration handoff export failed; resuming the network on its node",
            );
            enqueue_pending_command(
                &mut state.pending_commands,
                from.clone(),
                NetworkCommand {
                    r#type: proto::network_command::CommandType::Start as i32,
                    network_id: network.clone(),
                    ..Default::default()
                },
            );
            return;
        };
        let bytes = snapshot.len();
        {
            let mut state = self.state.write().await;
            state.network_snapshots.insert(network.clone(), snapshot);
            // The orchestrator now holds the full state and can place it.
            state.preload_only_networks.remove(&network);
            state
                .capacity
                .placement_override
                .insert(network.clone(), to.clone());
            state
                .capacity
                .placed_at
                .insert(network.clone(), std::time::Instant::now());
            state.capacity.policy.record(
                "handoff",
                &network,
                &to,
                &format!(
                    "{} byte final state from {} after {} ms",
                    bytes,
                    from,
                    started.elapsed().as_millis()
                ),
            );
        }
        self.rebalance_networks().await;
        self.confirm_handoff_landed(network, from, to, started)
            .await;
    }

    /// Cut-over check after a handoff: the network must be reported running
    /// on its new node within `NM_HANDOFF_LAND_TIMEOUT_S` (default 180 s).
    /// Otherwise it is placed back on its old node from the state the
    /// orchestrator holds, so a failed load never leaves it stopped.
    async fn confirm_handoff_landed(
        &self,
        network: String,
        from: String,
        to: String,
        started: std::time::Instant,
    ) {
        let deadline = handoff_land_timeout();
        let waited = std::time::Instant::now();
        loop {
            // Until it lands (and for the residence time after), the network
            // counts as just placed, so the policy does not move it again.
            self.state
                .write()
                .await
                .capacity
                .placed_at
                .insert(network.clone(), std::time::Instant::now());
            {
                let state = self.state.read().await;
                let landed = state
                    .nodes
                    .get(&to)
                    .is_some_and(|node| node.active_networks.iter().any(|id| id == &network));
                if landed {
                    drop(state);
                    let mut state = self.state.write().await;
                    // The old node keeps the paused copy until told; the
                    // network now runs on its new node only.
                    if from != to {
                        enqueue_pending_command(
                            &mut state.pending_commands,
                            from.clone(),
                            NetworkCommand {
                                r#type: proto::network_command::CommandType::UnloadNetwork as i32,
                                network_id: network.clone(),
                                ..Default::default()
                            },
                        );
                    }
                    state.capacity.policy.record(
                        "landed",
                        &network,
                        &to,
                        &format!(
                            "running on {} {} ms after the handoff began",
                            to,
                            started.elapsed().as_millis()
                        ),
                    );
                    return;
                }
                if state.capacity.placement_override.get(&network) != Some(&to) {
                    return;
                }
            }
            if waited.elapsed() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        {
            let mut state = self.state.write().await;
            state
                .capacity
                .placement_override
                .insert(network.clone(), from.clone());
            state.capacity.policy.migrating.remove(&network);
            state.capacity.policy.record(
                "error",
                &network,
                &to,
                &format!(
                    "not running on {} {} s after the handoff; placing it back on {} from the held state",
                    to,
                    deadline.as_secs(),
                    from
                ),
            );
        }
        self.rebalance_networks().await;
    }

    /// Prometheus text endpoint for the capacity policy
    /// (`NM_AUTOSCALE_METRICS_ADDR`).
    async fn serve_capacity_metrics(
        &self,
        addr: String,
        config: crate::autoscale::AutoscaleConfig,
        provider: String,
    ) {
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(listener) => listener,
            Err(error) => {
                nm_err!(
                    "[autoscale] metrics endpoint {} unavailable: {}",
                    addr,
                    error
                );
                return;
            }
        };
        nm_log!("[autoscale] Prometheus metrics on http://{}/metrics", addr);
        let config = Arc::new(config);
        let provider = Arc::new(provider);
        let node = self.clone();
        let app = axum::Router::new().route(
            "/metrics",
            axum::routing::get(move || {
                let node = node.clone();
                let config = Arc::clone(&config);
                let provider = Arc::clone(&provider);
                async move {
                    let state = node.state.read().await;
                    let (nodes, networks) = Self::capacity_views(&state);
                    let body = state
                        .capacity
                        .policy
                        .prometheus(&config, &provider, &nodes, &networks);
                    (
                        [(
                            axum::http::header::CONTENT_TYPE,
                            "text/plain; version=0.0.4",
                        )],
                        body,
                    )
                }
            }),
        );
        if let Err(error) = axum::serve(listener, app).await {
            nm_err!("[autoscale] metrics endpoint stopped: {}", error);
        }
    }

    pub async fn rebalance_networks(&self) {
        let _guard = self.rebalance_gate.clone().lock_owned().await;
        self.rebalance_networks_locked().await;
    }

    /// Queue a single placement pass without putting it on the worker's
    /// heartbeat response path. The gate is acquired before spawning so
    /// repeated worker reports cannot create a backlog of full placement
    /// calculations.
    fn schedule_rebalance(&self) {
        let Ok(guard) = self.rebalance_gate.clone().try_lock_owned() else {
            return;
        };
        let node = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            node.rebalance_networks_locked().await;
        });
    }

    /// Place again once the placement quorum's wait is over, in case no
    /// further node joins to trigger it.
    fn schedule_quorum_rebalance(&self, remaining: Duration) {
        static SCHEDULED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if SCHEDULED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let node = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(remaining + Duration::from_millis(100)).await;
            node.rebalance_networks().await;
        });
    }

    async fn rebalance_networks_locked(&self) {
        let transition_now = std::time::Instant::now();
        let autonomous_transition_plans: Vec<_> = {
            let state = self.state.read().await;
            if !state.is_orchestrator {
                return;
            }
            if state.nodes.is_empty() {
                return;
            }
            collect_autonomous_transition_plans(&state, transition_now)
                .into_iter()
                .filter(|plan| !state.stable_network_ids.contains(&plan.network_id))
                .collect()
        };
        let autonomous_transition_payloads = if autonomous_transition_plans.is_empty() {
            HashMap::new()
        } else {
            self.resolve_autonomous_transition_payloads(&autonomous_transition_plans)
                .await
        };

        let mut state = self.state.write().await;
        if !state.is_orchestrator {
            return;
        }

        let node_ids: Vec<String> = state.nodes.keys().cloned().collect();
        if node_ids.is_empty() {
            return;
        }
        if let Some(remaining) = placement_quorum_wait(node_ids.len()) {
            drop(state);
            self.schedule_quorum_rebalance(remaining);
            return;
        }
        if placement_frozen() {
            // A measurement window: nothing is placed, moved or reloaded
            // until the freeze file is removed (the next pass then runs).
            return;
        }
        let ipc_node_ids = std::env::var("NM_IPC_NODE_IDS")
            .ok()
            .into_iter()
            .flat_map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|value| !value.is_empty())
            .collect::<HashSet<_>>();

        for plan in autonomous_transition_plans {
            let updated_payload = autonomous_transition_payloads
                .get(&plan.network_id)
                .cloned()
                .or_else(|| {
                    payload_with_updated_deployment(&plan.fallback_payload, &plan.next_deployment)
                })
                .unwrap_or_else(|| plan.fallback_payload.clone());
            let transition_record = DeploymentTransitionRecord {
                observed_at: transition_now,
                ts_ms: unix_timestamp_ms_now(),
                reason: plan.reason.clone(),
                source: "autonomous".to_string(),
            };

            if let Some(net_status) = state.network_registry.get_mut(&plan.network_id) {
                net_status.config_json = updated_payload.clone();
                sync_network_status_deployment(net_status, &plan.next_deployment);
                sync_network_status_transition(net_status, Some(&transition_record));
            }
            if crate::runner::decode_snapshot_with_profile_backfill(&updated_payload).is_ok() {
                state
                    .network_snapshots
                    .insert(plan.network_id.clone(), updated_payload.clone());
            } else {
                state.network_snapshots.remove(&plan.network_id);
            }
            state
                .last_deployment_transition
                .insert(plan.network_id.clone(), transition_record);
            nm_log!(
                "[info] Autonomous deployment transition for network {} -> {:?} ({})",
                plan.network_id,
                plan.next_deployment.modes,
                plan.reason
            );
        }

        // Collect per-node capacity estimates used for layer assignment.
        // Capacity is dynamic: base resource score (CPU/RAM/cores/weight multiplier)
        // scaled by measured step-latency so overloaded/slower nodes receive less work.
        let rebalance_target_step_ms = std::env::var("NM_REBALANCE_TARGET_STEP_MS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| *v > 0.0)
            .unwrap_or(10.0);
        let mut node_capacities = Vec::new();
        for node_id in &node_ids {
            let cap = state
                .nodes
                .get(node_id)
                .and_then(|n| n.resources.as_ref())
                .map(|resources| effective_capacity_score(resources, rebalance_target_step_ms))
                .unwrap_or(1.0);
            node_capacities.push((node_id.clone(), cap));
        }
        // Capacity policy (crate::autoscale): nodes being drained take no new
        // work while another node can, and moved networks stay where the
        // policy put them.
        let draining_nodes = state.capacity.policy.draining.clone();
        let placement_override = state.capacity.placement_override.clone();
        let preload_only_networks = state.preload_only_networks.clone();
        if !draining_nodes.is_empty()
            && node_capacities
                .iter()
                .any(|(node_id, _)| !draining_nodes.contains(node_id))
        {
            node_capacities.retain(|(node_id, _)| !draining_nodes.contains(node_id));
        }
        let node_capacity_map: HashMap<String, f32> = node_capacities.iter().cloned().collect();
        let mut network_affinity: HashMap<String, Vec<String>> = HashMap::new();
        for (node_id, status) in &state.nodes {
            for net_id in &status.active_networks {
                network_affinity
                    .entry(net_id.clone())
                    .or_default()
                    .push(node_id.clone());
            }
        }
        let active_network_counts: HashMap<String, usize> = state
            .nodes
            .iter()
            .map(|(node_id, status)| (node_id.clone(), status.active_networks.len()))
            .collect();
        // Networks each node will run after this pass, so a pass that places
        // several networks spreads them instead of stacking every one on the
        // node with the best score.
        let mut projected_networks: HashMap<String, usize> = active_network_counts.clone();

        let existing_primary_nodes: HashMap<String, String> = state
            .network_registry
            .iter()
            .filter_map(|(net_id, status)| {
                primary_node_for_distribution(&status.distribution)
                    .map(|node_id| (net_id.clone(), node_id))
            })
            .collect();
        // Only primaries this orchestrator assigned recently get a load grace
        // (recorded at the end of the pass that chose them). A primary found
        // already in place, for example after a restart, is judged at once.
        let primary_now = std::time::Instant::now();
        let primary_assigned_at = state.primary_assigned_at.clone();
        let primary_load_grace = primary_load_grace();
        let stable_network_ids = state.stable_network_ids.clone();
        // Parse each large checkpoint once per rebalance into a compact
        // metadata projection. The placement loop below reuses it for layer
        // counts and deployment policy instead of decoding weight matrices
        // several times from the same 100+ MiB JSON string.
        let snapshot_metadata_by_network: HashMap<_, _> = state
            .network_registry
            .iter()
            .filter(|(net_id, _)| !stable_network_ids.contains(*net_id))
            .filter_map(|(net_id, status)| {
                let metadata = match state.network_snapshots.held(net_id) {
                    Some(held) => held.snapshot_metadata(),
                    None => crate::runner::decode_snapshot_metadata_with_profile_backfill(
                        &status.config_json,
                    )
                    .ok()
                    .map(Arc::new),
                };
                metadata.map(|metadata| (net_id.clone(), metadata))
            })
            .collect();
        let deployment_by_network: HashMap<String, DeploymentConfig> = state
            .network_registry
            .iter()
            .map(|(net_id, status)| {
                let deployment = snapshot_metadata_by_network
                    .get(net_id)
                    .map(|metadata| {
                        let mut deployment = metadata.net.deployment.clone();
                        deployment.normalize();
                        deployment
                    })
                    .or_else(|| {
                        network_status_deployment(
                            &state.network_snapshots,
                            net_id,
                            &status.config_json,
                        )
                    })
                    .unwrap_or_default();
                (net_id.clone(), deployment)
            })
            .collect();

        let mut all_pending = Vec::new();
        // The registry is mutably rebuilt below.  Take a consistent snapshot of
        // the latest worker observations first so count hydration does not
        // borrow the state through two incompatible paths.
        let runtime_metrics_snapshot = state.network_runtime_metrics.clone();
        let node_statuses_snapshot = state.nodes.clone();
        let transport_stats_snapshot = state.spike_transport_stats.clone();
        let (
            network_registry,
            network_snapshots,
            pending_commands,
            network_expected_load_fingerprints,
        ) = {
            let state = &mut *state;
            (
                &mut state.network_registry,
                &mut state.network_snapshots,
                &mut state.pending_commands,
                &mut state.network_expected_load_fingerprints,
            )
        };

        for (net_id, net_status) in network_registry.iter_mut() {
            if stable_network_ids.contains(net_id) {
                network_expected_load_fingerprints.remove(net_id);
                // Stable workers own a complete virtual-shard fabric. The
                // compatibility layer scheduler must leave its placement and
                // commands untouched until an explicit migration transaction
                // changes the authority profile.
                if !net_status
                    .deployment_modes
                    .iter()
                    .any(|mode| mode == "stable-executor")
                {
                    net_status
                        .deployment_modes
                        .push("stable-executor".to_owned());
                }
                continue;
            }
            // Rebuild this table from the same load commands as placement.
            // Until each worker reports the resulting fingerprint, sensory
            // ingress remains unavailable for its desired assignment.
            network_expected_load_fingerprints.remove(net_id);
            let mut snapshot_layers: Option<u32> = None;
            // Payloads are shared, not copied: the held checkpoint is
            // hundreds of MB, and its load fingerprint is computed once.
            let mut config_payload: Option<Arc<HeldNetworkPayload>> = None;
            let mut configured_counts: Option<HashMap<u32, u64>> = None;
            let mut remove_snapshot = false;
            let mut merged_snapshot: Option<Arc<HeldNetworkPayload>> = None;

            if let Some(held_snapshot) = network_snapshots.shared(net_id) {
                let mut effective_snapshot = Arc::clone(&held_snapshot);
                // Bare NetworkConfig documents are small metadata. A large
                // config_json value is itself a checkpoint and was already
                // projected into snapshot_metadata_by_network above.
                let requested_cfg = (net_status.config_json.len() <= 1024 * 1024)
                    .then(|| network_config_from_config_payload(&net_status.config_json))
                    .flatten();
                if let Some(requested_cfg) = requested_cfg {
                    if let Some(snap) = snapshot_metadata_by_network.get(net_id) {
                        if network_config_shape_compatible(&snap.net, &requested_cfg) {
                            if snap.net != requested_cfg {
                                if let Some(merged) = snapshot_with_network_config(
                                    held_snapshot.payload(),
                                    &requested_cfg,
                                ) {
                                    let merged = Arc::new(HeldNetworkPayload::new(merged));
                                    merged_snapshot = Some(Arc::clone(&merged));
                                    effective_snapshot = merged;
                                }
                            }
                            snapshot_layers = Some(configured_execution_layer_count(&snap.net));
                            configured_counts =
                                Some(configured_layer_neuron_counts_from_metadata(snap));
                        } else {
                            // Snapshot shape conflicts with requested config (e.g. stale S/O from
                            // previous runs). Prefer config payload to keep hosted runners aligned.
                            config_payload = serde_json::to_string(&requested_cfg)
                                .ok()
                                .map(|payload| Arc::new(HeldNetworkPayload::new(payload)));
                            snapshot_layers =
                                Some(configured_execution_layer_count(&requested_cfg));
                            configured_counts =
                                Some(configured_layer_neuron_counts_from_config(&requested_cfg));
                            remove_snapshot = true;
                        }
                    }
                }
                if config_payload.is_none() {
                    config_payload = Some(effective_snapshot);
                    if let Some(snap) = snapshot_metadata_by_network.get(net_id) {
                        snapshot_layers = Some(configured_execution_layer_count(&snap.net));
                        configured_counts =
                            Some(configured_layer_neuron_counts_from_metadata(snap));
                    }
                }
            } else if !net_status.config_json.is_empty() {
                if let Some(snap) = snapshot_metadata_by_network.get(net_id) {
                    let held = Arc::new(HeldNetworkPayload::new(net_status.config_json.clone()));
                    // Decoded from this same payload above.
                    let _ = held.metadata.set(Some(Arc::clone(snap)));
                    config_payload = Some(Arc::clone(&held));
                    snapshot_layers = Some(configured_execution_layer_count(&snap.net));
                    configured_counts = Some(configured_layer_neuron_counts_from_metadata(snap));
                    network_snapshots.insert_held(net_id.clone(), held);
                }
            }
            if remove_snapshot {
                network_snapshots.remove(net_id);
            }
            if let Some(merged) = merged_snapshot {
                network_snapshots.insert_held(net_id.clone(), merged);
            }

            let total_layers = if let Some(layers) = snapshot_layers {
                net_status.num_layers = layers;
                layers
            } else if net_status.num_layers > 0 {
                net_status.num_layers
            } else {
                7
            };
            let deployment = deployment_by_network
                .get(net_id)
                .cloned()
                .unwrap_or_default();
            // A network the capacity policy moved runs whole on its new node,
            // even if its configuration would allow sharding (the default
            // when no deployment mode is set).
            let moved_to = placement_override
                .get(net_id)
                .filter(|target| node_capacity_map.contains_key(*target));
            let shard_across_nodes = should_shard_across_nodes(&deployment) && moved_to.is_none();
            let config_source = config_payload.unwrap_or_else(|| {
                Arc::new(HeldNetworkPayload::new(net_status.config_json.clone()))
            });
            let config_json = config_source.payload();
            let affinity_node_capacities: Vec<(String, f32)> = network_affinity
                .get(net_id)
                .into_iter()
                .flatten()
                .filter_map(|node_id| {
                    node_capacity_map
                        .get(node_id)
                        .copied()
                        .map(|cap| (node_id.clone(), cap))
                })
                .collect();
            let active_network_nodes = network_affinity
                .get(net_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let stale_primary_owner = primary_owner_missing_from_network_affinity(
                existing_primary_nodes.get(net_id).map(String::as_str),
                active_network_nodes,
            ) && !primary_still_loading(
                primary_assigned_at.get(net_id),
                existing_primary_nodes.get(net_id).map(String::as_str),
                primary_now,
                primary_load_grace,
            );
            // Affinity preserves placement for single-target networks, but it
            // must not prevent a sharded network from expanding onto workers
            // that joined or restarted after the initial assignment.
            let mut target_node_capacities = if shard_across_nodes {
                if stale_primary_owner {
                    let loaded_candidates = node_capacities
                        .iter()
                        .filter(|(node_id, _)| active_network_nodes.contains(node_id))
                        .cloned()
                        .collect::<Vec<_>>();
                    if loaded_candidates.is_empty() {
                        node_capacities.clone()
                    } else {
                        loaded_candidates
                    }
                } else {
                    node_capacities.clone()
                }
            } else if affinity_node_capacities.is_empty() {
                single_target_loading_node(
                    existing_primary_nodes.get(net_id).map(String::as_str),
                    primary_assigned_at.get(net_id),
                    &node_capacity_map,
                    primary_now,
                    primary_load_grace,
                )
            } else {
                affinity_node_capacities
            };
            if target_node_capacities.is_empty() {
                // A large checkpoint still participates in ordinary
                // placement/rebalance. Its byte size is handled by the
                // snapshot stream framing, not by silently starving the
                // network until a worker happens to advertise it.
                target_node_capacities = node_capacities.clone();
            }
            if preload_only_networks.contains(net_id) {
                // Only workers that preloaded the snapshot hold this
                // network's state; any other would build an empty network
                // from the bare configuration and silently replace it.
                target_node_capacities
                    .retain(|(node_id, _)| active_network_nodes.contains(node_id));
                if target_node_capacities.is_empty() {
                    nm_err!(
                        "[warn] Not placing network {}: the orchestrator holds only its configuration and no worker reports a preloaded copy",
                        net_id
                    );
                    continue;
                }
            }
            let existing_affinity_nodes: HashSet<String> = network_affinity
                .get(net_id)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            target_node_capacities = limit_target_nodes_for_deployment(
                net_id,
                &target_node_capacities,
                &deployment,
                &deployment_by_network,
                &existing_primary_nodes,
                &active_network_counts,
                &existing_affinity_nodes,
            );
            if target_node_capacities.is_empty() {
                continue;
            }
            let ipc_owner_id = format!("{net_id}_ipc");
            if ipc_node_ids.contains(&ipc_owner_id) {
                prioritize_ipc_node(
                    &mut target_node_capacities,
                    &ipc_owner_id,
                    &node_capacity_map,
                );
            }
            let mut target_capacity_sum: f32 =
                target_node_capacities.iter().map(|(_, cap)| *cap).sum();
            if target_capacity_sum <= 0.0 {
                target_capacity_sum = target_node_capacities.len() as f32;
            }

            // Preserve the last known per-layer counts to avoid a false zero while
            // commands are in flight.  Counts may be available from either the
            // published distribution or a worker heartbeat; both are observations
            // of the same layer and are merged by taking the greatest valid value.
            let previous_nodes: HashSet<String> = net_status.distribution.keys().cloned().collect();
            let previous_distribution = net_status.distribution.clone();
            let previous_total_neurons = net_status.total_neurons;

            // Keep every currently assigned worker in the candidate set while
            // its heartbeat is still healthy.  Capacity and latency telemetry
            // is deliberately noisy, so ranking the workers again on every
            // heartbeat can otherwise evict a perfectly good active or backup
            // shard for one interval.  That interval is enough for the legacy
            // LoadNetwork handoff to reload the baseline snapshot and erase
            // biological growth.  A worker that has actually left the cluster
            // is absent from node_capacity_map and is still removed here.
            if shard_across_nodes {
                for node_id in &previous_nodes {
                    if stale_primary_owner && !active_network_nodes.contains(node_id) {
                        continue;
                    }
                    if target_node_capacities
                        .iter()
                        .any(|(candidate, _)| candidate == node_id)
                    {
                        continue;
                    }
                    if let Some(capacity) = node_capacity_map.get(node_id).copied() {
                        target_node_capacities.push((node_id.clone(), capacity));
                    }
                }
            }
            let mut known_counts = known_layer_neuron_counts(
                &previous_distribution,
                runtime_metrics_snapshot.get(net_id),
            );
            // Startup status is intentionally published before workers have
            // reported their first heartbeat.  Seed the projection from the
            // immutable config/snapshot dimensions so that interval cannot be
            // rendered as a zero-neuron network.  Later runtime observations
            // may increase these values as biological growth occurs.
            let configured_counts =
                configured_counts.unwrap_or_else(|| configured_layer_neuron_counts(&config_json));
            merge_layer_neuron_counts(&mut known_counts, &configured_counts);
            let mut hierarchical_plan_telemetry = None;

            net_status.distribution.clear();

            if !shard_across_nodes {
                let node_id = if ipc_node_ids.contains(&ipc_owner_id)
                    && node_capacity_map.contains_key(&ipc_owner_id)
                {
                    ipc_owner_id.clone()
                } else if let Some(target) = placement_override
                    .get(net_id)
                    .filter(|target| node_capacity_map.contains_key(*target))
                {
                    target.clone()
                } else if let Some(node_id) = choose_single_node_target(
                    net_id,
                    &balance_single_target_candidates(
                        &target_node_capacities,
                        &projected_networks,
                        &existing_affinity_nodes,
                    ),
                    &deployment,
                    &deployment_by_network,
                    &existing_primary_nodes,
                ) {
                    node_id
                } else {
                    continue;
                };
                if !existing_affinity_nodes.contains(&node_id) {
                    *projected_networks.entry(node_id.clone()).or_default() += 1;
                }

                let layers: Vec<u32> = (0..total_layers).collect();
                let expected_load_fingerprint = config_source.load_command_fingerprint(
                    &layers,
                    &[],
                    net_status.desired_aarnn_depth,
                    &net_status.neuron_model,
                    &net_status.learning_rule,
                );
                network_expected_load_fingerprints
                    .entry(net_id.clone())
                    .or_default()
                    .insert(node_id.clone(), expected_load_fingerprint);
                net_status.distribution.insert(
                    node_id.clone(),
                    LayerRange {
                        layers: layers.clone(),
                        layer_neuron_counts: counts_for_layers(&layers, &known_counts),
                        backup_layers: Vec::new(),
                    },
                );

                let assignment_ready =
                    previous_distribution.get(&node_id).is_some_and(|previous| {
                        previous.layers == layers && previous.backup_layers.is_empty()
                    }) && runtime_metrics_snapshot
                        .get(net_id)
                        .and_then(|metrics| metrics.get(&node_id))
                        .is_some_and(|metrics| {
                            metrics.load_fingerprint == expected_load_fingerprint
                        });
                let pending_load_exists = pending_load_command_matches(
                    pending_commands,
                    &node_id,
                    net_id,
                    expected_load_fingerprint,
                );
                if !assignment_ready && !pending_load_exists {
                    let cmd = NetworkCommand {
                        r#type: proto::network_command::CommandType::LoadNetwork as i32,
                        network_id: net_id.clone(),
                        config_json: config_json.as_bytes().to_vec(),
                        layers,
                        redundant_layers: Vec::new(),
                        desired_aarnn_depth: net_status.desired_aarnn_depth,
                        neuron_model: net_status.neuron_model.clone(),
                        learning_rule: net_status.learning_rule.clone(),
                        payload_bytes: 0,
                        load_fingerprint: 0,
                    };
                    all_pending.push((
                        node_id.clone(),
                        PendingCommand::with_load_fingerprint(cmd, expected_load_fingerprint),
                    ));
                }
                let node_id_clone = node_id.clone();
                if !net_status.playing {
                    let stop_cmd = NetworkCommand {
                        r#type: proto::network_command::CommandType::Stop as i32,
                        network_id: net_id.clone(),
                        config_json: Vec::new(),
                        layers: Vec::new(),
                        redundant_layers: Vec::new(),
                        desired_aarnn_depth: net_status.desired_aarnn_depth,
                        neuron_model: String::new(),
                        learning_rule: String::new(),
                        payload_bytes: 0,
                        load_fingerprint: 0,
                    };
                    all_pending.push((node_id_clone, stop_cmd.into()));
                }
            } else {
                let eligible_nodes = target_node_capacities
                    .iter()
                    .map(|(node_id, _)| node_id.clone())
                    .collect::<HashSet<_>>();
                let preferred_ipc_node = ipc_node_ids
                    .contains(&ipc_owner_id)
                    .then_some(ipc_owner_id.as_str());
                let planner_home = existing_primary_nodes
                    .get(net_id)
                    .filter(|node_id| eligible_nodes.contains(*node_id))
                    .map(String::as_str)
                    .or(preferred_ipc_node)
                    .or_else(|| {
                        target_node_capacities
                            .first()
                            .map(|(node_id, _)| node_id.as_str())
                    })
                    .unwrap_or_default();
                // A valid published assignment is authoritative while the
                // workers report noisy capacity/latency telemetry. Running
                // the hierarchical planner first made every heartbeat able
                // to replace a healthy layer map; with warm compatibility
                // copies that alternated between one active owner and all
                // workers, racing the LoadNetwork commands and erasing the
                // biological projection. Replan only when the current map is
                // incomplete or the eligible target set has changed.
                let mut node_assignments = preserve_sharded_node_assignments(
                    &previous_distribution,
                    &eligible_nodes,
                    total_layers,
                );
                if node_assignments.is_none() {
                    if let Some((assignments, telemetry)) = plan_active_layer_assignments(
                        net_id,
                        planner_home,
                        total_layers,
                        &config_json,
                        &known_counts,
                        &target_node_capacities,
                        &node_statuses_snapshot,
                        &transport_stats_snapshot,
                    ) {
                        node_assignments = Some(assignments);
                        hierarchical_plan_telemetry = Some(telemetry);
                    }
                }
                let mut node_assignments = node_assignments.unwrap_or_else(|| {
                    build_sharded_node_assignments_preferred(
                        &target_node_capacities,
                        total_layers,
                        preferred_ipc_node,
                    )
                });
                ensure_selected_targets_represented(
                    &mut node_assignments,
                    &target_node_capacities,
                    total_layers,
                );

                for (node_id, layers, redundant) in node_assignments {
                    let hosted_layers = hosted_layers_for_assignment(&layers, &redundant);
                    let expected_load_fingerprint = config_source.load_command_fingerprint(
                        &hosted_layers,
                        &redundant,
                        net_status.desired_aarnn_depth,
                        &net_status.neuron_model,
                        &net_status.learning_rule,
                    );
                    network_expected_load_fingerprints
                        .entry(net_id.clone())
                        .or_default()
                        .insert(node_id.clone(), expected_load_fingerprint);
                    net_status.distribution.insert(
                        node_id.clone(),
                        LayerRange {
                            layers: layers.clone(),
                            layer_neuron_counts: {
                                let mut counts = counts_for_layers(&layers, &known_counts);
                                merge_layer_neuron_counts(
                                    &mut counts,
                                    &counts_for_layers(&redundant, &known_counts),
                                );
                                counts
                            },
                            backup_layers: redundant.clone(),
                        },
                    );

                    let assignment_ready =
                        previous_distribution.get(&node_id).is_some_and(|previous| {
                            previous.layers == layers && previous.backup_layers == redundant
                        }) && runtime_metrics_snapshot
                            .get(net_id)
                            .and_then(|metrics| metrics.get(&node_id))
                            .is_some_and(|metrics| {
                                metrics.load_fingerprint == expected_load_fingerprint
                            });
                    let pending_load_exists = pending_load_command_matches(
                        pending_commands,
                        &node_id,
                        net_id,
                        expected_load_fingerprint,
                    );
                    if !assignment_ready && !pending_load_exists {
                        let cmd = NetworkCommand {
                            r#type: proto::network_command::CommandType::LoadNetwork as i32,
                            network_id: net_id.clone(),
                            config_json: config_json.as_bytes().to_vec(),
                            layers: hosted_layers,
                            redundant_layers: redundant,
                            desired_aarnn_depth: net_status.desired_aarnn_depth,
                            neuron_model: net_status.neuron_model.clone(),
                            learning_rule: net_status.learning_rule.clone(),
                            payload_bytes: 0,
                            load_fingerprint: 0,
                        };
                        all_pending.push((
                            node_id.clone(),
                            PendingCommand::with_load_fingerprint(cmd, expected_load_fingerprint),
                        ));
                    }
                    let node_id_clone = node_id.clone();
                    if !net_status.playing {
                        let stop_cmd = NetworkCommand {
                            r#type: proto::network_command::CommandType::Stop as i32,
                            network_id: net_id.clone(),
                            config_json: Vec::new(),
                            layers: Vec::new(),
                            redundant_layers: Vec::new(),
                            desired_aarnn_depth: net_status.desired_aarnn_depth,
                            neuron_model: String::new(),
                            learning_rule: String::new(),
                            payload_bytes: 0,
                            load_fingerprint: 0,
                        };
                        all_pending.push((node_id_clone, stop_cmd.into()));
                    }
                }
            }

            let new_nodes: HashSet<String> = net_status.distribution.keys().cloned().collect();
            // A legacy LoadNetwork command is deliberately at-least-once and
            // has no writer lease of its own. Keep the previous source serving
            // until every newly selected replacement has appeared in a
            // heartbeat. This creates a warm-copy handoff: a lost or rejected
            // load cannot make the only serving copy disappear.
            let not_ready_replacements = new_nodes
                .difference(&previous_nodes)
                .filter(|node_id| {
                    !runtime_metrics_snapshot
                        .get(net_id)
                        .is_some_and(|metrics| metrics.contains_key(*node_id))
                })
                .collect::<Vec<_>>();
            if not_ready_replacements.is_empty() {
                for removed_node in previous_nodes.difference(&new_nodes) {
                    if ipc_node_ids.contains(removed_node) {
                        nm_log!(
                            "[info] Keeping IPC owner {} loaded while its replacement placement is active",
                            removed_node
                        );
                        continue;
                    }
                    let unload_cmd = NetworkCommand {
                        r#type: proto::network_command::CommandType::UnloadNetwork as i32,
                        network_id: net_id.clone(),
                        config_json: Vec::new(),
                        layers: Vec::new(),
                        redundant_layers: Vec::new(),
                        desired_aarnn_depth: net_status.desired_aarnn_depth,
                        neuron_model: String::new(),
                        learning_rule: String::new(),
                        payload_bytes: 0,
                        load_fingerprint: 0,
                    };
                    all_pending.push((removed_node.clone(), unload_cmd.into()));
                }
            } else {
                nm_log!(
                    "[info] Keeping legacy source nodes for {} serving while replacements report readiness: {:?}",
                    net_id,
                    not_ready_replacements
                );
            }

            // A network total must only contain that network's reports. Layers can be
            // repeated on redundant shards, so count each global layer once.
            // A newly selected node has no telemetry until it receives and
            // applies its LoadNetwork command.  Keep the previous authoritative
            // total through that interval; a partial/empty rebuild is not a
            // biological resize and must not be published as one.
            let rebuilt_total = total_neurons_from_distribution(&net_status.distribution);
            net_status.total_neurons = previous_total_neurons.max(rebuilt_total);
            let mut hierarchical_shards = hierarchical_plan_telemetry.unwrap_or_else(|| {
                hierarchical_placement_from_distribution(net_id, &net_status.distribution)
            });
            if hierarchical_shards
                .iter()
                .any(|shard| shard.source == "planner")
                && !hierarchical_shards
                    .iter()
                    .any(|shard| shard.role == "backup")
            {
                hierarchical_shards.extend(
                    hierarchical_placement_from_distribution(net_id, &net_status.distribution)
                        .into_iter()
                        .filter(|shard| shard.role == "backup"),
                );
            }
            net_status.hierarchical_shards = hierarchical_shards;
            net_status.shard_movements = build_shard_placement_movements(
                net_id,
                &previous_distribution,
                &net_status.distribution,
                net_status.autonomous_transition_enabled,
                &net_status.last_transition_reason,
                unix_timestamp_ms_now(),
            );
        }

        for (node_id, cmd) in all_pending {
            enqueue_pending_command(pending_commands, node_id, cmd);
        }

        // Remember when this pass gave a network a new primary, so the next
        // passes let it load before treating it as stale.
        let assigned_now = std::time::Instant::now();
        let new_primaries = state
            .network_registry
            .iter()
            .filter_map(|(net_id, status)| {
                primary_node_for_distribution(&status.distribution)
                    .map(|node_id| (net_id.clone(), node_id))
            })
            .collect::<HashMap<_, _>>();
        state
            .primary_assigned_at
            .retain(|net_id, (node_id, _)| new_primaries.get(net_id) == Some(node_id));
        for (net_id, primary) in new_primaries {
            if existing_primary_nodes.get(&net_id) != Some(&primary) {
                state
                    .capacity
                    .placed_at
                    .insert(net_id.clone(), assigned_now);
                state
                    .primary_assigned_at
                    .insert(net_id, (primary, assigned_now));
            }
        }
    }

    /// Completes a `LoadNetwork` command that arrived by reference, before it
    /// is applied. Runs on the worker's command task, so a long transfer never
    /// delays a heartbeat. Returns `None` when there is nothing to apply: the
    /// exact load is already applied, or the fetch failed and the
    /// orchestrator, which keeps the command queued until the worker reports
    /// it applied, will deliver it again.
    pub async fn resolve_load_by_reference(
        &self,
        client: Option<DistributedNeuromorphicClient<tonic::transport::Channel>>,
        mut command: NetworkCommand,
    ) -> Option<NetworkCommand> {
        if !crate::load_payload::needs_fetch(&command) {
            return Some(command);
        }
        let node_id = {
            let state = self.state.read().await;
            if state.network_load_fingerprints.get(&command.network_id)
                == Some(&command.load_fingerprint)
            {
                return None;
            }
            state.node_id.clone()
        };
        let Some(mut client) = client else {
            nm_err!(
                "[warn] Cannot fetch the load payload for {}: no orchestrator connection",
                command.network_id
            );
            return None;
        };
        let started = std::time::Instant::now();
        match fetch_load_payload(&mut client, &node_id, &command).await {
            Ok(payload) => {
                nm_log!(
                    "[info] Fetched the {} byte load payload for {} in {:?}",
                    payload.len(),
                    command.network_id,
                    started.elapsed()
                );
                command.config_json = payload;
                command.payload_bytes = 0;
                command.load_fingerprint = 0;
                Some(command)
            }
            Err(error) => {
                nm_err!(
                    "[warn] Load payload fetch for {} failed after {:?}: {}",
                    command.network_id,
                    started.elapsed(),
                    error
                );
                None
            }
        }
    }

    pub async fn handle_command(&self, cmd: NetworkCommand) {
        use proto::network_command::CommandType;
        let cmd_type = CommandType::try_from(cmd.r#type).unwrap_or(CommandType::Stop);
        if cmd_type == CommandType::LoadNetwork && crate::load_payload::needs_fetch(&cmd) {
            // Applying it would treat a missing checkpoint as an empty
            // configuration. The payload must be fetched first
            // (resolve_load_by_reference).
            nm_err!(
                "[error] Refusing a by-reference load of {} whose payload was not fetched",
                cmd.network_id
            );
            return;
        }
        if cmd_type == CommandType::ActivateStableWorker {
            #[cfg(feature = "stable_executor_live")]
            {
                let command = match serde_json::from_str::<
                    crate::stable_worker::StableWorkerActivationCommand,
                >(&String::from_utf8_lossy(&cmd.config_json))
                {
                    Ok(command) => command,
                    Err(error) => {
                        nm_err!(
                            "[error] rejecting stable worker activation command for {}: invalid command JSON: {}",
                            cmd.network_id,
                            error
                        );
                        return;
                    }
                };
                if let Err(error) = self.activate_stable_worker(command).await {
                    nm_err!(
                        "[error] stable worker activation failed for {}: {}",
                        cmd.network_id,
                        error
                    );
                }
            }
            #[cfg(not(feature = "stable_executor_live"))]
            nm_err!(
                "[error] stable worker activation requested for {} but this node binary lacks stable_executor_live",
                cmd.network_id
            );
            return;
        }
        let state = self.state.read().await;
        match cmd_type {
            CommandType::LoadNetwork => {
                // Snapshot map and node metadata while holding the cluster
                // lock briefly. Loading or updating a network can wait for a
                // simulation step and must not hold up status/heartbeat RPCs.
                let (existing_network, _node_id, workspace_binding) = (
                    state.networks.get(&cmd.network_id).cloned(),
                    state.node_id.clone(),
                    state.workspace_bindings.get(&cmd.network_id).cloned(),
                );
                drop(state);
                let mut cmd = cmd;
                let load_fingerprint = network_load_command_fingerprint(
                    &cmd.config_json,
                    &cmd.layers,
                    &cmd.redundant_layers,
                    cmd.desired_aarnn_depth,
                    &cmd.neuron_model,
                    &cmd.learning_rule,
                );
                // Own the payload so it can be freed as soon as it has been
                // decoded, before any runner state is rebuilt.
                let payload = std::mem::take(&mut cmd.config_json);
                if let Some(net_arc) = existing_network {
                    // Decide under a read lock and decode without any network
                    // lock. LoadNetwork commands are applied one at a time by
                    // the node's command worker (main.rs), so the recorded
                    // fingerprint read here cannot change before the write
                    // below. The previous version decoded and fingerprinted
                    // the payload while holding the write lock, which stalled
                    // the simulation and every later command, Start included.
                    let (
                        recorded_fingerprint,
                        layers_changed,
                        depth_changed,
                        model_changed,
                        learning_changed,
                        active_layers,
                    ) = {
                        let net = net_arc.read().await;
                        #[cfg(feature = "stable_executor_live")]
                        if net.stable_executor_registered() {
                            nm_err!(
                                "[warn] Ignoring legacy layer load for stable network {}",
                                cmd.network_id
                            );
                            return;
                        }
                        let active_layers = cmd
                            .layers
                            .iter()
                            .copied()
                            .filter(|layer| !cmd.redundant_layers.contains(layer))
                            .collect::<Vec<_>>();
                        let layers_changed = net.assigned_layers != active_layers
                            || net.redundant_layers != cmd.redundant_layers;
                        let depth_changed = net.desired_aarnn_depth != cmd.desired_aarnn_depth;
                        let model_changed = (!cmd.neuron_model.is_empty())
                            .then(|| NeuronModel::from_str(&cmd.neuron_model))
                            .flatten()
                            .is_some_and(|m| net.runner.neuron_model != m);
                        let learning_changed = (!cmd.learning_rule.is_empty())
                            .then(|| Learning::from_str(&cmd.learning_rule))
                            .flatten()
                            .is_some_and(|l| net.runner.learning != l);
                        (
                            net.last_config_fingerprint,
                            layers_changed,
                            depth_changed,
                            model_changed,
                            learning_changed,
                            active_layers,
                        )
                    };

                    // Identical bytes need no decode at all. Otherwise decode
                    // once: the decoded value is both fingerprinted and, if
                    // the biology really changed, imported.
                    let (incoming_fingerprint, mut decoded) = if payload.is_empty() {
                        (None, None)
                    } else {
                        match fingerprint_config_payload(payload, recorded_fingerprint).await {
                            Ok((fingerprint, decoded)) => (Some(fingerprint), decoded),
                            Err(error) => {
                                nm_err!(
                                    "[error] LoadNetwork for {} not applied: {}",
                                    cmd.network_id,
                                    error
                                );
                                return;
                            }
                        }
                    };
                    let config_changed = incoming_fingerprint.is_some_and(|incoming| {
                        !recorded_fingerprint
                            .is_some_and(|recorded| recorded.is_unchanged_by(&incoming))
                    });

                    if !layers_changed
                        && !depth_changed
                        && !config_changed
                        && !model_changed
                        && !learning_changed
                    {
                        if let (Some(recorded), Some(incoming)) =
                            (recorded_fingerprint, incoming_fingerprint)
                        {
                            if recorded.raw != incoming.raw {
                                // Same biology in different bytes (for example
                                // a deployment-only rewrite): remember the new
                                // bytes so a repeat takes the no-decode path.
                                drop(decoded.take());
                                net_arc.write().await.last_config_fingerprint =
                                    Some(recorded.with_raw_of(&incoming));
                            }
                        }
                        let mut state = self.state.write().await;
                        state
                            .network_load_fingerprints
                            .insert(cmd.network_id.clone(), load_fingerprint);
                        state.provisional_networks.remove(&cmd.network_id);
                        return;
                    }
                    if !config_changed {
                        // Placement-only change: the decoded copy is not
                        // needed and must not stay alive while we hold the
                        // network lock.
                        drop(decoded.take());
                    }

                    let mut net = net_arc.write().await;
                    if !config_changed {
                        if let (Some(recorded), Some(incoming)) =
                            (recorded_fingerprint, incoming_fingerprint)
                        {
                            net.last_config_fingerprint = Some(recorded.with_raw_of(&incoming));
                        }
                    }
                    nm_log!(
                        "[info] Updating network {} layers to {:?} (redundant: {:?}){}",
                        cmd.network_id,
                        cmd.layers,
                        cmd.redundant_layers,
                        if config_changed {
                            " [config changed]"
                        } else {
                            ""
                        }
                    );
                    // `cmd.layers` is the hosted union used to transfer a
                    // warm copy. Keep the worker's biological ownership
                    // projection separate from that placement union.
                    net.assigned_layers = active_layers;
                    net.redundant_layers = std::mem::take(&mut cmd.redundant_layers);
                    net.desired_aarnn_depth = cmd.desired_aarnn_depth;
                    net.remote_spikes_fwd.clear();
                    net.remote_spikes_bwd.clear();
                    net.remote_spike_steps_fwd.clear();
                    net.remote_spike_steps_bwd.clear();
                    net.remote_membrane_v.clear();
                    discard_staged_remote_layers(&net.external_sensory_ingress);
                    net.shard_lockstep_origin = None;

                    // Peak memory of a real change: the payload bytes were
                    // dropped above, so while the write lock is held this
                    // process holds the old runner plus one decoded
                    // checkpoint, whose matrices are moved (not copied) into
                    // the runner; each old matrix is freed as it is replaced.
                    // Before, it held the payload, a lossy String copy, the
                    // decoded `_snap`, a second decode inside
                    // `import_network_json` and the old runner at once. A
                    // fresh Runner built outside the lock and swapped in was
                    // rejected: it would hold two complete runner states and
                    // re-run accelerator initialisation.
                    let mut config_applied = !config_changed;
                    let mut loaded_config = None;
                    if config_changed {
                        match decoded.take() {
                            Some(ConfigPayload::Snapshot(snapshot)) => {
                                loaded_config = Some(snapshot.net.clone());
                                #[cfg(feature = "growth3d")]
                                let has_snapshot_topo = snapshot.topo.is_some();
                                match net.runner.import_snapshot(*snapshot) {
                                    Ok(()) => {
                                        config_applied = true;
                                        net.last_config_fingerprint = incoming_fingerprint;
                                    }
                                    Err(e) => nm_err!(
                                        "[warn] Failed to import snapshot for {}: {}",
                                        cmd.network_id,
                                        e
                                    ),
                                }
                                #[cfg(feature = "superdense_executor")]
                                if config_applied {
                                    net.superdense.reset();
                                }
                                if !net.assigned_layers.is_empty() {
                                    if let (Some(min), Some(max)) = (
                                        net.assigned_layers.iter().min(),
                                        net.assigned_layers.iter().max(),
                                    ) {
                                        net.runner.layer_range =
                                            layer_range_for_active_layers(&[*min, *max]);
                                        #[cfg(feature = "growth3d")]
                                        if !has_snapshot_topo {
                                            net.runner.rebuild_default_topology();
                                        }
                                    }
                                }
                            }
                            Some(ConfigPayload::Config(new_cfg)) => {
                                loaded_config = Some((*new_cfg).clone());
                                net.runner.apply_config(*new_cfg);
                                #[cfg(feature = "superdense_executor")]
                                net.superdense.reset();
                                net.last_config_fingerprint = incoming_fingerprint;
                                config_applied = true;
                            }
                            Some(ConfigPayload::Invalid(error)) => nm_err!(
                                "[warn] Ignoring unreadable configuration payload for {}: {}",
                                cmd.network_id,
                                error
                            ),
                            None => nm_err!(
                                "[warn] Configuration payload for {} changed but was not decoded",
                                cmd.network_id
                            ),
                        }
                    }
                    if config_applied {
                        if let Some(config) = loaded_config.as_ref() {
                            let network_id = net.id.clone();
                            restore_configured_io_dimensions(&mut net.runner, config, &network_id);
                            // Store the effective dimensions after snapshot
                            // matrix reconciliation so Reset recreates the
                            // same externally visible I/O contract.
                            net.initial_config = net.runner.net.clone();
                        }
                    }
                    if layers_changed && !cmd.layers.is_empty() {
                        let range_layers = if net.assigned_layers.is_empty() {
                            &cmd.layers
                        } else {
                            &net.assigned_layers
                        };
                        net.runner.layer_range = layer_range_for_active_layers(range_layers);
                    }
                    if !cmd.neuron_model.is_empty() {
                        if let Some(m) = NeuronModel::from_str(&cmd.neuron_model) {
                            if net.runner.neuron_model != m {
                                net.runner.set_model(m);
                                #[cfg(feature = "superdense_executor")]
                                net.superdense.reset();
                            }
                        }
                    }
                    if !cmd.learning_rule.is_empty() {
                        if let Some(l) = Learning::from_str(&cmd.learning_rule) {
                            if net.runner.learning != l {
                                net.runner.set_learning(l);
                                #[cfg(feature = "superdense_executor")]
                                net.superdense.reset();
                            }
                        }
                    }
                    lock_external_sensory_ingress(&net.external_sensory_ingress)
                        .sync_network_metadata(&net);
                    drop(net);
                    if config_applied {
                        let mut state = self.state.write().await;
                        state
                            .network_load_fingerprints
                            .insert(cmd.network_id.clone(), load_fingerprint);
                        state.provisional_networks.remove(&cmd.network_id);
                    }
                } else {
                    nm_log!(
                        "[info] Loading network {} with layers {:?} (redundant: {:?}, depth: {}, model: {}, learning: {})",
                        cmd.network_id,
                        cmd.layers,
                        cmd.redundant_layers,
                        cmd.desired_aarnn_depth,
                        cmd.neuron_model,
                        cmd.learning_rule
                    );

                    // Decode the payload once (no lossy String copy) and
                    // fingerprint the decoded value; the same checkpoint is
                    // imported below, after the payload bytes are dropped.
                    let mut snapshot: Option<Box<crate::runner::Snapshot>> = None;
                    #[cfg(feature = "growth3d")]
                    let mut snapshot_has_topo = false;
                    let mut config_payload_valid = payload.is_empty();
                    let mut last_config_fingerprint = None;
                    let mut net_cfg = if !payload.is_empty() {
                        let (fingerprint, decoded) =
                            match fingerprint_config_payload(payload, None).await {
                                Ok((fingerprint, Some(decoded))) => (fingerprint, decoded),
                                // Without a recorded fingerprint the payload is always decoded.
                                Ok((fingerprint, None)) => (
                                    fingerprint,
                                    ConfigPayload::Invalid("payload was not decoded".to_owned()),
                                ),
                                Err(error) => {
                                    nm_err!(
                                        "[error] LoadNetwork for {} not applied: {}",
                                        cmd.network_id,
                                        error
                                    );
                                    return;
                                }
                            };
                        last_config_fingerprint = Some(fingerprint);
                        match decoded {
                            ConfigPayload::Snapshot(snap) => {
                                config_payload_valid = true;
                                #[cfg(feature = "growth3d")]
                                {
                                    snapshot_has_topo = snap.topo.is_some();
                                }
                                let net = snap.net.clone();
                                snapshot = Some(snap);
                                net
                            }
                            ConfigPayload::Config(config) => {
                                config_payload_valid = true;
                                *config
                            }
                            ConfigPayload::Invalid(e) => {
                                nm_err!(
                                    "[error] Failed to parse config JSON in LoadNetwork: {}",
                                    e
                                );
                                NetworkConfig::default()
                            }
                        }
                    } else {
                        let mut cfg = NetworkConfig::default();
                        cfg.aarnn_layer_depth = cmd.desired_aarnn_depth as usize;
                        cfg
                    };
                    // Default distributed networks to full AARNN mode if not specified.
                    if cmd.neuron_model.is_empty() || cmd.neuron_model == "aarnn" {
                        net_cfg.growth_enabled = true;
                        net_cfg.use_morphology = true;
                        net_cfg.use_aarnn_delays = true;
                        net_cfg.morpho_growth_enabled = true;
                        net_cfg.aarnn_layer_depth = cmd.desired_aarnn_depth as usize;
                        if net_cfg.aarnn_velocity <= 0.0 {
                            net_cfg.aarnn_velocity = 10.0;
                        }
                    }

                    let model = if !cmd.neuron_model.is_empty() {
                        NeuronModel::from_str(&cmd.neuron_model).unwrap_or(NeuronModel::Aarnn)
                    } else {
                        NeuronModel::Aarnn
                    };
                    let learning = if !cmd.learning_rule.is_empty() {
                        Learning::from_str(&cmd.learning_rule).unwrap_or(Learning::Aarnn)
                    } else {
                        Learning::Aarnn
                    };

                    let desired_depth = cmd.desired_aarnn_depth;
                    let lif = LIFParams::default();
                    let stdp = STDPParams::default();
                    let mut runner =
                        Runner::new(lif.clone(), stdp.clone(), net_cfg.clone(), model, learning);

                    if let Some(snapshot) = snapshot {
                        if let Err(e) = runner.import_snapshot(*snapshot) {
                            config_payload_valid = false;
                            nm_err!(
                                "[error] Failed to import snapshot JSON in LoadNetwork: {}",
                                e
                            );
                        }
                    }
                    restore_configured_io_dimensions(&mut runner, &net_cfg, &cmd.network_id);

                    let active_layers = cmd
                        .layers
                        .iter()
                        .copied()
                        .filter(|layer| !cmd.redundant_layers.contains(layer))
                        .collect::<Vec<_>>();
                    if !cmd.layers.is_empty() {
                        // A warm-only compatibility copy has no active
                        // layers, but still needs the hosted range for a
                        // future promotion. Active owners must exclude warm
                        // backup layers from their biological runner range.
                        let range_layers = if active_layers.is_empty() {
                            &cmd.layers
                        } else {
                            &active_layers
                        };
                        runner.layer_range = layer_range_for_active_layers(range_layers);
                        #[cfg(feature = "growth3d")]
                        if !snapshot_has_topo {
                            runner.rebuild_default_topology();
                        }
                    }

                    let network_id = cmd.network_id.clone();
                    let initial_config = runner.net.clone();
                    #[cfg(feature = "replicated_durability")]
                    let durable_owner =
                        open_managed_durability(&network_id, &_node_id, &mut runner);
                    #[cfg(feature = "replicated_durability")]
                    if crate::managed_durability::configured_root().is_some()
                        && durable_owner.is_none()
                    {
                        // Once the durable profile is explicitly configured,
                        // falling back to the mutable Runner would turn a
                        // storage, lease or recovery failure into an
                        // unadvertised loss of the commit boundary.
                        nm_err!(
                            "[error] Refusing to load network {} without its configured durable owner",
                            network_id
                        );
                        return;
                    }

                    let recovered_channel = {
                        #[cfg(feature = "replicated_durability")]
                        let recovered_channel = if let Some(owner) = durable_owner.as_ref() {
                            match owner.authoritative_channel_state().and_then(|state| {
                                serde_json::from_str::<ManagedChannelState>(&state).map_err(
                                    |error| {
                                        crate::durability::DurabilityError::Corrupt(
                                            error.to_string(),
                                        )
                                    },
                                )
                            }) {
                                Ok(channel) => channel,
                                Err(error) => {
                                    nm_err!(
                                        "[error] Refusing to load network {} with invalid durable channel state: {}",
                                        network_id,
                                        error
                                    );
                                    return;
                                }
                            }
                        } else {
                            ManagedChannelState::default()
                        };
                        #[cfg(not(feature = "replicated_durability"))]
                        let recovered_channel = ManagedChannelState::default();
                        recovered_channel
                    };

                    // A durable managed owner can enter the stable-shard
                    // runtime gate immediately. The compatibility Runner is
                    // still only a projection until this evidence and its
                    // single-owner placement generation have been adopted.
                    #[cfg(feature = "replicated_durability")]
                    let shard_runtime = durable_owner.as_ref().and_then(|owner| {
                        let shard_state = owner.authoritative_state().ok()?;
                        let evidence = crate::managed_shard_runtime::RuntimeShardEvidence {
                            shard_id: crate::managed_durability::managed_shard_id(&network_id),
                            brain_id: crate::managed_durability::managed_brain_id(&network_id),
                            node_id: _node_id.clone(),
                            device_id: "cpu".to_owned(),
                            topology_generation: owner.topology_generation(),
                            partition_generation: owner.partition_generation(),
                            lease_term: owner.lease_term(),
                            fencing_token: owner.fencing_token(),
                            authoritative_state_digest: shard_state.state_digest,
                        };
                        let mut runtime =
                            crate::managed_shard_runtime::ManagedShardRuntime::new(evidence)
                                .ok()?;
                        let plan =
                            crate::managed_shard_runtime::ManagedShardRuntime::single_owner_plan(
                                &runtime.evidence,
                                shard_state.committed_tag,
                            )
                            .ok()?;
                        runtime.adopt_generation(&plan, 0).ok()?;
                        Some(runtime)
                    });
                    #[cfg(not(feature = "replicated_durability"))]
                    let shard_runtime = None;

                    let playing = distributed_autostart_enabled();
                    let sensory_ingress =
                        Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
                            runner.net.num_sensory_neurons,
                            runner.net.sensory_target_layer.unwrap_or(0) as u32,
                            active_layers.clone(),
                            playing,
                        )));
                    let mut state = self.state.write().await;
                    state
                        .sensory_ingress_mailboxes
                        .insert(network_id.clone(), sensory_ingress.clone());
                    state.networks.insert(
                        network_id.clone(),
                        Arc::new(RwLock::new(ManagedNetwork {
                            id: network_id,
                            runner,
                            shard_runtime,
                            #[cfg(feature = "stable_executor_live")]
                            stable_executor: None,
                            #[cfg(feature = "replicated_durability")]
                            durable_owner,
                            #[cfg(feature = "superdense_executor")]
                            superdense: SuperdenseController::new(),
                            assigned_layers: active_layers,
                            redundant_layers: cmd.redundant_layers,
                            remote_spikes_fwd: recovered_channel
                                .remote_spikes_fwd
                                .into_iter()
                                .collect(),
                            remote_spikes_bwd: recovered_channel
                                .remote_spikes_bwd
                                .into_iter()
                                .collect(),
                            remote_spike_steps_fwd: recovered_channel
                                .remote_spike_steps_fwd
                                .into_iter()
                                .collect(),
                            remote_spike_steps_bwd: recovered_channel
                                .remote_spike_steps_bwd
                                .into_iter()
                                .collect(),
                            remote_membrane_v: recovered_channel
                                .remote_membrane_v
                                .into_iter()
                                .collect(),
                            shard_lockstep_origin: None,
                            external_sensory_spikes: recovered_channel.external_sensory_spikes,
                            external_sensory_ingress: sensory_ingress,
                            display_activity: DisplayActivityHistory::default(),
                            avg_step_time_ms: 0.0,
                            desired_aarnn_depth: desired_depth,
                            playing,
                            resource_paused: false,
                            initial_config,
                            initial_model: model,
                            initial_learning: learning,
                            initial_lif: lif,
                            initial_stdp: stdp,
                            last_config_fingerprint,
                            workspace_binding,
                            fpaa_link: FpaaLinkState::default(),
                            capacity: NetworkCapacityStats::default(),
                        })),
                    );
                    if config_payload_valid {
                        state
                            .network_load_fingerprints
                            .insert(cmd.network_id.clone(), load_fingerprint);
                        state.provisional_networks.remove(&cmd.network_id);
                    }
                }
            }
            CommandType::UnloadNetwork => {
                #[cfg(feature = "stable_executor_live")]
                let net_arc = state.networks.get(&cmd.network_id).cloned();
                drop(state);
                #[cfg(feature = "stable_executor_live")]
                if let Some(net_arc) = net_arc {
                    if net_arc.read().await.stable_executor_registered() {
                        nm_err!(
                            "[warn] Ignoring legacy unload for stable network {}",
                            cmd.network_id
                        );
                        return;
                    }
                }
                let mut state = self.state.write().await;
                if state.networks.remove(&cmd.network_id).is_some() {
                    state.sensory_ingress_mailboxes.remove(&cmd.network_id);
                    nm_log!("[info] Unloaded network {} from local node", cmd.network_id);
                }
                state.network_load_fingerprints.remove(&cmd.network_id);
                state.provisional_networks.remove(&cmd.network_id);
            }
            CommandType::Start | CommandType::Stop | CommandType::Repeat | CommandType::Reset => {
                let net_arc = state.networks.get(&cmd.network_id).cloned();
                drop(state);
                if let Some(net_arc) = net_arc {
                    let mut net = net_arc.write().await;
                    if let Some(action) = control_action_from_command(cmd_type) {
                        apply_control_to_managed_network(&mut net, action);
                        lock_external_sensory_ingress(&net.external_sensory_ingress)
                            .sync_network_metadata(&net);
                        if cmd_type == CommandType::Start {
                            nm_log!(
                                "[distributed] simulator network {} armed (playing={})",
                                net.id,
                                net.playing
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Apply one command and, for stable-worker activation, return a bounded
    /// digest-bound result suitable for the next orchestrator heartbeat.
    /// Legacy commands retain their historical fire-and-forget contract until
    /// their own versioned acknowledgement protocol exists.
    pub async fn handle_command_with_result(
        &self,
        cmd: NetworkCommand,
    ) -> Option<NetworkCommandResult> {
        use proto::network_command::CommandType;
        if CommandType::try_from(cmd.r#type).ok() != Some(CommandType::ActivateStableWorker) {
            self.handle_command(cmd).await;
            return None;
        }

        let activation = match serde_json::from_slice::<
            crate::stable_worker::StableWorkerActivationCommand,
        >(&cmd.config_json)
        {
            Ok(command) => command,
            Err(error) => {
                nm_err!(
                    "[error] cannot acknowledge malformed stable activation for {}: {}",
                    cmd.network_id,
                    error
                );
                return None;
            }
        };
        let mut result = NetworkCommandResult {
            command_type: CommandType::ActivateStableWorker as i32,
            network_id: activation.network_id.clone(),
            request_id: activation.request_id.clone(),
            manifest_digest: activation.manifest_digest.clone(),
            accepted: false,
            error: String::new(),
            brain_id: activation.brain_id,
            placement_idempotency_key: activation.placement_idempotency_key.clone(),
        };

        #[cfg(feature = "stable_executor_live")]
        {
            match self.activate_stable_worker(activation).await {
                Ok(()) => result.accepted = true,
                Err(error) => result.error = error,
            }
        }
        #[cfg(not(feature = "stable_executor_live"))]
        {
            result.error = "stable worker activation requires stable_executor_live".to_owned();
        }
        Some(result)
    }

    pub async fn run_simulation(&self, mut shutdown: watch::Receiver<bool>) {
        let node_id = self.state.read().await.node_id.clone();
        let output_capacity =
            bounded_worker_queue_capacity("NM_NETWORK_OUTPUT_QUEUE_CAPACITY", 8, 1024);
        let autosave_capacity =
            bounded_worker_queue_capacity("NM_WORKSPACE_AUTOSAVE_QUEUE_CAPACITY", 2, 64);
        let mut workers: HashMap<String, NetworkWorkerHandles> = HashMap::new();
        nm_log!(
            "[info] Node {} simulation supervisor started (output_queue={}, autosave_queue={})",
            node_id,
            output_capacity,
            autosave_capacity
        );

        loop {
            if *shutdown.borrow() {
                break;
            }

            // A panicked worker leaves its network half-stepped and silent
            // while this node still heartbeats. Exit: the service manager
            // (systemd Restart=always, a pod's restart policy) starts a fresh
            // process that rejoins and is given load again, and if it stays
            // away past PEER_STALE_AFTER the orchestrator fails its networks
            // over and rebalances. No final snapshot is written, so the
            // half-stepped state is never persisted.
            let panicked = reap_finished_workers(&mut workers).await;
            if !panicked.is_empty() && env_flag("NM_EXIT_ON_NETWORK_PANIC").unwrap_or(false) {
                let (network_id, reason) = &panicked[0];
                nm_err!(
                    "[fatal] Node {} network {} worker panicked ({}); exiting with status {} so \
                     the network fails over and a fresh node rejoins and is rebalanced",
                    node_id,
                    network_id,
                    reason,
                    EXIT_WORKER_PANICKED
                );
                crate::obs::flush_log();
                std::process::exit(EXIT_WORKER_PANICKED);
            }
            if !panicked.is_empty() {
                let mut state = self.state.write().await;
                for (network_id, reason) in &panicked {
                    // Unload this network only: its half-stepped state is
                    // discarded, the orchestrator sees it vanish from this
                    // node's heartbeat and places it again, and co-resident
                    // networks keep stepping.
                    state.networks.remove(network_id);
                    state.sensory_ingress_mailboxes.remove(network_id);
                    state.network_load_fingerprints.remove(network_id);
                    state.provisional_networks.remove(network_id);
                    nm_err!(
                        "[error] Node {} network {} worker panicked ({}); unloaded that network \
                         only, co-resident networks continue and the orchestrator places it again",
                        node_id,
                        network_id,
                        reason
                    );
                }
            }

            let networks = {
                let state = self.state.read().await;
                state
                    .networks
                    .iter()
                    .filter_map(|(network_id, network)| {
                        Some((
                            network_id.clone(),
                            (
                                network.clone(),
                                state.sensory_ingress_mailboxes.get(network_id)?.clone(),
                            ),
                        ))
                    })
                    .collect::<HashMap<_, _>>()
            };

            for (network_id, (net_arc, sensory_ingress)) in &networks {
                if let Some(existing) = workers.get(network_id) {
                    if Arc::ptr_eq(&existing.network, net_arc)
                        && Arc::ptr_eq(&existing.sensory_ingress, sensory_ingress)
                    {
                        continue;
                    }
                    // The map entry was replaced at a topology/workspace
                    // boundary. Drain the old worker's committed queues
                    // before starting the replacement for the same ID.
                    if let Some(handles) = workers.remove(network_id) {
                        let _ = handles.worker.await;
                        let _ = handles.output.await;
                        let _ = handles.autosave.await;
                    }
                }
                let (output_tx, mut output_rx) = mpsc::channel::<Vec<SpikeBatch>>(output_capacity);
                let (autosave_tx, autosave_rx) =
                    mpsc::channel::<WorkspaceAutosaveJob>(autosave_capacity);
                let output_node = self.clone();
                let output_network_id = network_id.clone();
                let output_task = tokio::spawn(async move {
                    while let Some(batches) = output_rx.recv().await {
                        if batches.is_empty() {
                            continue;
                        }
                        output_node
                            .send_spike_batches(&output_network_id, &batches, None)
                            .await;
                    }
                });
                let autosave_task = tokio::spawn(run_workspace_autosave_writer(
                    network_id.clone(),
                    autosave_rx,
                ));
                let worker_node = self.clone();
                let worker_network_id = network_id.clone();
                let worker_network = net_arc.clone();
                let worker_sensory_ingress = sensory_ingress.clone();
                let worker_shutdown = shutdown.clone();
                let worker_task = tokio::spawn(async move {
                    worker_node
                        .run_network_worker(
                            worker_network_id,
                            worker_network,
                            worker_sensory_ingress,
                            autosave_tx,
                            output_tx,
                            worker_shutdown,
                        )
                        .await;
                });
                workers.insert(
                    network_id.clone(),
                    NetworkWorkerHandles {
                        network: net_arc.clone(),
                        sensory_ingress: sensory_ingress.clone(),
                        worker: worker_task,
                        output: output_task,
                        autosave: autosave_task,
                    },
                );
                nm_log!(
                    "[info] Started independent simulation worker for network {}",
                    network_id
                );
            }

            // A network replacement or unload is a worker lifecycle event. Let
            // its bounded output and autosave queues drain before retiring the
            // tasks, so committed output is never discarded for responsiveness.
            let retired = workers
                .keys()
                .filter(|network_id| !networks.contains_key(*network_id))
                .cloned()
                .collect::<Vec<_>>();
            for network_id in retired {
                if let Some(handles) = workers.remove(&network_id) {
                    let _ = handles.worker.await;
                    let _ = handles.output.await;
                    let _ = handles.autosave.await;
                    nm_log!(
                        "[info] Retired simulation worker for network {}",
                        network_id
                    );
                }
            }

            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { break; }
                }
                _ = tokio::time::sleep(Duration::from_millis(if workers.is_empty() { 100 } else { 20 })) => {}
            }
        }

        for (network_id, handles) in workers {
            let _ = handles.worker.await;
            let _ = handles.output.await;
            let _ = handles.autosave.await;
            nm_log!(
                "[info] Stopped simulation worker for network {}",
                network_id
            );
        }
        nm_log!("[info] Node {} simulation supervisor stopped", node_id);
        crate::obs::note_simulation_supervisor_stopped();
    }

    async fn run_network_worker(
        &self,
        network_id: String,
        net_arc: Arc<RwLock<ManagedNetwork>>,
        sensory_ingress: ExternalSensoryIngressHandle,
        autosave_tx: mpsc::Sender<WorkspaceAutosaveJob>,
        output_tx: mpsc::Sender<Vec<SpikeBatch>>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let node_id = self.state.read().await.node_id.clone();
        nm_log!(
            "[info] Network {} worker started on node {}",
            network_id,
            node_id
        );
        // Resource pacing for this network on this node (see monitor::Pacer).
        let mut pacer = crate::monitor::Pacer::new(format!("node {node_id} network {network_id}"));
        let depth_config = aarnn_depth_controller_config();
        let mut depth_controller = AarnnDepthController::default();
        #[cfg(feature = "parallel")]
        let network_pool = network_thread_pool(&network_id);
        #[cfg(not(feature = "parallel"))]
        let network_pool: Option<NoPool> = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            match pacer.tick() {
                crate::monitor::PaceAction::Continue => {}
                crate::monitor::PaceAction::Delay(pause) => {
                    tokio::select! {
                        _ = shutdown.changed() => {}
                        _ = tokio::time::sleep(pause) => {}
                    }
                }
                crate::monitor::PaceAction::Hold(pause) => {
                    // Commands can change a held network; keep readers
                    // current without waiting for the Runner lock.
                    if let Ok(net) = net_arc.try_read() {
                        net.publish_activity();
                    }
                    tokio::select! {
                        _ = shutdown.changed() => {}
                        _ = tokio::time::sleep(pause) => {}
                    }
                    continue;
                }
                crate::monitor::PaceAction::Pause(reason) => {
                    let mut net = net_arc.write().await;
                    pause_for_resources(&mut net, &reason);
                    net.publish_activity();
                    continue;
                }
                crate::monitor::PaceAction::Resume(reason) => {
                    let mut net = net_arc.write().await;
                    resume_after_resources(&mut net, &reason);
                }
            }
            let (current, depth_hold) = {
                let state = self.state.read().await;
                (
                    state.networks.get(&network_id).cloned(),
                    state.aarnn_depth_held(&network_id),
                )
            };
            if current
                .as_ref()
                .map(|network| Arc::ptr_eq(network, &net_arc))
                != Some(true)
            {
                break;
            }

            observe_time!("distributed/node_step");
            let step_start = std::time::Instant::now();
            #[cfg(feature = "replicated_durability")]
            let live_outbox_peers = if live_causal_transport_enabled() {
                let network_id = net_arc.read().await.id.clone();
                self.spike_targets_for_network(&network_id, None)
                    .await
                    .into_iter()
                    .map(|(node_id, _)| node_id)
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let mut net = net_arc.write().await;
            if !net.playing {
                // Commands can change a paused network; keep readers current.
                net.publish_activity();
                drop(net);
                tokio::select! {
                    _ = shutdown.changed() => {}
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
                continue;
            }
            net.admit_staged_ingress();
            if let Err(error) = net.admit_shard_step() {
                nm_err!(
                    "[warn] Refusing network {} step because shard ownership evidence is stale: {}",
                    net.id,
                    error
                );
                continue;
            }

            #[cfg(feature = "stable_executor_live")]
            if net.stable_executor_registered() {
                // The stable manifest profile currently owns every virtual
                // shard in this process. Receiving a legacy layer batch
                // would otherwise be silently ignored, so stop at the
                // safety boundary until physical stable-shard routing is
                // available.
                if !net.remote_spikes_fwd.is_empty() || !net.remote_spikes_bwd.is_empty() {
                    net.playing = false;
                    lock_external_sensory_ingress(&sensory_ingress).sync_network_metadata(&net);
                    nm_err!(
                        "[error] Pausing stable network {} because it received work outside its local stable-shard profile",
                        net.id
                    );
                    continue;
                }
                let external_sensory = net.external_sensory_spikes.take();
                let stable_start = std::time::Instant::now();
                let poll = match net.poll_stable_executor_sensory(external_sensory.as_deref()) {
                    Ok(poll) => poll,
                    Err(error) => {
                        net.playing = false;
                        lock_external_sensory_ingress(&sensory_ingress).sync_network_metadata(&net);
                        nm_err!(
                            "[error] Pausing stable network {} after authoritative poll failure: {}",
                            net.id,
                            error
                        );
                        continue;
                    }
                };
                self.finish_local_sensory_step(&sensory_ingress, None);
                let elapsed = stable_start.elapsed().as_secs_f32() * 1000.0;
                if net.avg_step_time_ms == 0.0 {
                    net.avg_step_time_ms = elapsed;
                } else {
                    net.avg_step_time_ms = 0.9 * net.avg_step_time_ms + 0.1 * elapsed;
                }
                net.publish_activity();
                if poll.budget_exhausted {
                    nm_log!(
                        "[info] Stable network {} retained {} bounded causal events for the next poll",
                        net.id,
                        poll.pending_after
                    );
                }
                // All shards in this explicitly local profile share the
                // same durable executor. Emitted events are either
                // consumed by the bounded drain or retained in its
                // immutable pending checkpoint; no transport output is
                // fabricated or discarded here.
                drop(net);
                continue;
            }

            // Opt-in lock-step layer sharding (`NM_SHARD_LOCKSTEP=1`): step
            // only once every remote layer has delivered the state the
            // single-node kernel would read (upstream: this step, downstream:
            // the previous one), so a sharded network computes the same
            // transition sequence as one node. The default free-running
            // loop admits whatever boundary state has arrived.
            if shard_lockstep_enabled()
                && !net.assigned_layers.is_empty()
                && let Some(range) = net.runner.layer_range.clone()
            {
                let t = net.runner.t as i64;
                let origin = *net.shard_lockstep_origin.get_or_insert(t);
                let hidden = net.runner.net.num_hidden_layers;
                let ready =
                    crate::layer_shard::lockstep_boundary_ready(&range, hidden, t, origin, |l| {
                        let key = l as u32;
                        net.remote_spike_steps_fwd
                            .get(&key)
                            .copied()
                            .max(net.remote_spike_steps_bwd.get(&key).copied())
                    });
                if !ready {
                    drop(net);
                    tokio::select! {
                        _ = shutdown.changed() => {}
                        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                    }
                    continue;
                }
            }

            if fault_panic_due(&net.id, net.runner.t) {
                panic!(
                    "fault injection: NM_FAULT_PANIC_AT reached step {} of network {}",
                    net.runner.t, net.id
                );
            }

            // The depth controller measures the step's own work, not the
            // waits for the Runner lock above.
            let compute_start = std::time::Instant::now();

            // The input queues are drained into the compatibility kernel
            // before the step. Keep an owned pre-step image so a failed
            // durable publication can retry the exact same admission
            // without silently losing queued causal input.
            let queued_sensory = if net.external_sensory_spikes.is_none() {
                Self::start_committed_sensory_frame(&sensory_ingress)
            } else {
                None
            };
            let consumed_sensory_identity =
                queued_sensory.as_ref().map(|frame| frame.identity.clone());
            if let Some(frame) = queued_sensory {
                net.external_sensory_spikes = Some(frame.spikes);
            }
            #[cfg(any(feature = "superdense_executor", feature = "replicated_durability"))]
            let previous_channel_state = capture_channel_state(&net);

            // Admit the newest state received for layers owned by other
            // shards. A layer shard stages it (spikes plus graded-cell
            // voltages) for the kernel to replay where single-node execution
            // evaluates that layer: downstream layers before the step,
            // upstream layers at their position (`layer_shard`). A warm copy
            // of a layer this runner itself evaluates keeps the legacy
            // mirror of the active owner's spike vector.
            let fwd_spikes = std::mem::take(&mut net.remote_spikes_fwd);
            let bwd_spikes = std::mem::take(&mut net.remote_spikes_bwd);
            let remote_membrane_v = std::mem::take(&mut net.remote_membrane_v);
            for (l, spikes) in fwd_spikes.into_iter().chain(bwd_spikes) {
                let li = l as usize;
                if li >= net.runner.last_spk_h.len() {
                    continue;
                }
                if !net.runner.is_layer_assigned(li) {
                    let membrane_v = remote_membrane_v.get(&l).map(Vec::as_slice);
                    net.runner.stage_remote_layer(li, &spikes, membrane_v);
                    continue;
                }
                let sz = net.runner.layer_size(li);
                if let Some(dst) = net.runner.last_spk_h[li].as_slice_mut() {
                    // Topology mismatch copies the common prefix (rare path).
                    let n = sz.min(spikes.len()).min(dst.len());
                    dst[..n].copy_from_slice(&spikes[..n]);
                    for v in dst[n..].iter_mut() {
                        *v = 0;
                    }
                }
            }

            let external_sensory = net.external_sensory_spikes.take().or_else(|| {
                probe_stimulus_frame(&net.id, net.runner.t, net.runner.net.num_sensory_neurons)
            });
            let input_digest = external_sensory.as_deref().map_or(0, |frame| {
                spike_digest(0, frame.iter().copied().enumerate()) | 1
            });
            #[cfg(feature = "replicated_durability")]
            let (_out, durable_batches) = match in_network_pool(network_pool.as_ref(), || {
                net.step_and_commit_durable_with_outbox(
                    external_sensory.as_deref(),
                    previous_channel_state.clone(),
                    &live_outbox_peers,
                    consumed_sensory_identity.as_ref(),
                )
            }) {
                Ok(result) => result,
                Err(error) => {
                    nm_err!(
                        "[warn] Durable managed step for network {} deferred for retry: {}",
                        net.id,
                        error
                    );
                    continue;
                }
            };
            #[cfg(not(feature = "replicated_durability"))]
            #[cfg(feature = "superdense_executor")]
            let out = match in_network_pool(network_pool.as_ref(), || {
                net.step_with_superdense(external_sensory.as_deref())
            }) {
                Ok(out) => out,
                Err(error) => {
                    restore_channel_state(&mut net, previous_channel_state.clone());
                    nm_err!(
                        "[warn] Superdense step for network {} deferred for retry: {}",
                        net.id,
                        error
                    );
                    continue;
                }
            };
            #[cfg(all(
                not(feature = "replicated_durability"),
                not(feature = "superdense_executor")
            ))]
            let out = {
                if net.runner.neuromod_trace_label.is_none() {
                    net.runner.neuromod_trace_label = Some(net.id.clone());
                }
                in_network_pool(network_pool.as_ref(), || {
                    net.runner.step(external_sensory.as_deref())
                })
            };

            // Complete admission only after the biological state transition
            // (and durable publication where enabled) has succeeded. Until
            // then the same committed frame remains available for retry.
            self.finish_local_sensory_step(&sensory_ingress, consumed_sensory_identity.as_ref());

            #[cfg(not(feature = "replicated_durability"))]
            let step_index = out.t as i64;
            let net_id = net.id.clone();
            #[cfg(feature = "replicated_durability")]
            let batches = durable_batches;
            #[cfg(not(feature = "replicated_durability"))]
            let batches = managed_spike_batches(&net, step_index);

            #[cfg(feature = "replicated_durability")]
            if let Some(owner) = net.durable_owner.as_ref() {
                match owner.authoritative_state() {
                    Ok(state) => {
                        if let Err(error) =
                            net.commit_shard_step(state.committed_tag, state.state_digest)
                        {
                            nm_err!(
                                "[error] Refusing network {} output after shard commit evidence failed: {}",
                                net.id,
                                error
                            );
                            continue;
                        }
                    }
                    Err(error) => {
                        nm_err!(
                            "[error] Refusing network {} output because durable shard state cannot be read: {}",
                            net.id,
                            error
                        );
                        continue;
                    }
                }
            }

            // The step and its commit end here; the display projection and
            // workspace export below are not part of the compute budget.
            let compute_ms = compute_start.elapsed().as_secs_f32() * 1000.0;

            // Capture a bounded display projection after the managed step and
            // any durable commit gate succeed. This never feeds the Runner or
            // extends its biological delay buffers.
            let (sensory_frame, output_frame) =
                DisplayActivityHistory::runner_step_frames(&net.runner);
            net.display_activity.record(sensory_frame, output_frame);
            let mut digest = runner_step_digest(&net.runner);
            digest.input_digest = input_digest;
            {
                let stats = &mut net.capacity;
                if stats
                    .step_digests
                    .front()
                    .is_some_and(|previous| previous.step.checked_add(1) != Some(digest.step))
                {
                    stats.step_digests.clear();
                }
                stats.step_digests.push_front(digest);
                stats.step_digests.truncate(DISPLAY_ACTIVITY_HISTORY_STEPS);
                stats.compute_ms_total += f64::from(compute_ms);
                stats.compute_ewma_ms = if stats.compute_ewma_ms == 0.0 {
                    compute_ms
                } else {
                    0.9 * stats.compute_ewma_ms + 0.1 * compute_ms
                };
            }
            net.publish_activity();

            if let (Some(identity), Some(sensory)) = (
                consumed_sensory_identity.as_ref(),
                external_sensory.as_ref(),
            ) {
                nm_log!(
                    "[info] consumed AER sensory frame network={} sequence={} input_spikes={} runner_step={}",
                    net.id,
                    identity.sequence,
                    sensory.iter().filter(|&&spike| spike != 0).count(),
                    net.runner.t
                );
            }

            let elapsed = step_start.elapsed().as_secs_f32() * 1000.0;
            if net.avg_step_time_ms == 0.0 {
                net.avg_step_time_ms = elapsed;
            } else {
                net.avg_step_time_ms = 0.9 * net.avg_step_time_ms + 0.1 * elapsed;
            }

            let autosave_job = if let Some(binding) = net.workspace_binding.as_ref() {
                let autosave_steps = binding.autosave_steps.max(1) as usize;
                if autosave_steps == 1 || net.runner.t % autosave_steps == 0 {
                    match local_shard_snapshot(&net) {
                        Ok((snapshot_json, _, committed_step, _)) => Some(WorkspaceAutosaveJob {
                            binding: binding.clone(),
                            snapshot_json,
                            committed_step,
                        }),
                        Err(err) => {
                            nm_err!(
                                "[warn] Failed to export workspace snapshot for network {}: {}",
                                net.id,
                                err
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

            // Auto-adjust AARNN depth while lagging. Can be disabled to
            // preserve the configured bio depth exactly.
            if let Some((depth, compute_ewma_ms)) = depth_controller.observe(
                depth_config,
                compute_ms,
                net.runner.t,
                net.runner.net.aarnn_layer_depth,
                net.desired_aarnn_depth as usize,
                std::time::Instant::now(),
            ) {
                let lowering = depth < net.runner.net.aarnn_layer_depth;
                if lowering && depth_hold {
                    // The orchestrator's capacity policy is adding compute
                    // (another node, the FPAA pool); biology is lowered only
                    // once it has none left (see crate::autoscale).
                    net.capacity.depth_holds += 1;
                    let log_due = net
                        .capacity
                        .last_hold_log
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(30));
                    if log_due {
                        net.capacity.last_hold_log = Some(std::time::Instant::now());
                        nm_log!(
                            "[autoscale] Node {} holding AARNN depth {} for network {} (step compute {:.1} ms average, target {:.1} ms): the orchestrator is adding compute first ({} hold(s) so far)",
                            node_id,
                            net.runner.net.aarnn_layer_depth,
                            net.id,
                            compute_ewma_ms,
                            depth_config.target_ms,
                            net.capacity.depth_holds
                        );
                    }
                } else {
                    nm_log!(
                        "[info] Node {} auto-adjusting AARNN depth {} to {} for network {} (step compute {:.1} ms average, target {:.1} ms)",
                        node_id,
                        if lowering { "down" } else { "up" },
                        depth,
                        net.id,
                        compute_ewma_ms,
                        depth_config.target_ms
                    );
                    if lowering {
                        net.capacity.depth_reductions += 1;
                    }
                    net.runner.net.aarnn_layer_depth = depth;
                }
            }

            drop(net);
            if let Some(job) = autosave_job {
                if autosave_tx.send(job).await.is_err() {
                    nm_err!(
                        "[warn] Workspace autosave writer closed for network {}; committed snapshot was not published",
                        net_id
                    );
                }
            }
            if !batches.is_empty() {
                if output_tx.send(batches).await.is_err() {
                    nm_err!(
                        "[warn] Output queue closed for network {}; committed output was not forwarded",
                        net_id
                    );
                    break;
                }
            }
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { break; }
                }
                _ = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        }
        nm_log!(
            "[info] Network {} worker stopped on node {}",
            network_id,
            node_id
        );
    }
}

#[tonic::async_trait]
impl crate::causal_transport::proto::causal_data_plane_server::CausalDataPlane for DistributedNode {
    type StreamEventsStream = tokio_stream::wrappers::ReceiverStream<
        Result<crate::causal_transport::proto::CausalEventEnvelope, Status>,
    >;

    async fn stream_events(
        &self,
        request: Request<tonic::Streaming<crate::causal_transport::proto::CausalEventEnvelope>>,
    ) -> Result<Response<Self::StreamEventsStream>, Status> {
        let live_authentication = live_causal_transport_enabled();
        let request_metadata = request.metadata().clone();
        let peer_certificate_sha256 = request.peer_certs().and_then(|certificates| {
            certificates
                .first()
                .map(|certificate| certificate_sha256_der(certificate.as_ref()))
        });
        let mut inbound = request.into_inner();
        let (sender, receiver) = mpsc::channel(128);
        while let Some(frame) = inbound.message().await? {
            let causal =
                crate::data_plane::CausalEnvelope::try_from(frame.clone()).map_err(|error| {
                    Status::invalid_argument(format!("invalid authoritative causal frame: {error}"))
                })?;
            let sender_node_id = frame.sender_node_id.trim();
            if sender_node_id.is_empty() {
                return Err(Status::unauthenticated(
                    "causal transport sender identity is required",
                ));
            }
            if live_authentication {
                validate_causal_peer_metadata(
                    &request_metadata,
                    sender_node_id,
                    peer_certificate_sha256.as_deref(),
                )?;
            }
            let receiver_node_id = {
                let state = self.state.read().await;
                state.node_id.clone()
            };
            let known_sender = {
                let state = self.state.read().await;
                state.node_id == sender_node_id
                    || state.peers.contains_key(sender_node_id)
                    || state.nodes.contains_key(sender_node_id)
            };
            if !known_sender {
                return Err(Status::permission_denied(
                    "causal sender is not enrolled with this node",
                ));
            }
            // Keep the stable executor adapter entirely behind its feature
            // gate.  The local/reference profile must compile and retain its
            // established JSON ingress path without linking or naming the
            // durable stable executor methods.
            #[cfg(feature = "stable_executor_live")]
            {
                if let Some(network) = self
                    .stable_network_for_causal_stream(
                        causal.brain,
                        causal.stream,
                        sender_node_id,
                        &receiver_node_id,
                    )
                    .await
                {
                    self.admit_stable_causal_event(network, causal).await?;
                    sender
                        .send(Ok(frame))
                        .await
                        .map_err(|_| Status::cancelled("causal response stream closed"))?;
                    continue;
                }
            }
            let ingress: CausalSpikeIngress =
                serde_json::from_slice(&causal.payload).map_err(|error| {
                    Status::invalid_argument(format!("invalid causal ingress: {error}"))
                })?;
            let expected_stream = crate::managed_durability::managed_link_stream_id(
                &ingress.network_id,
                sender_node_id,
                &receiver_node_id,
            );
            if causal.stream != expected_stream {
                return Err(Status::permission_denied(
                    "causal stream is not bound to the declared sender",
                ));
            }
            self.admit_causal_spike_ingress(&frame, causal, ingress)
                .await?;
            sender
                .send(Ok(frame))
                .await
                .map_err(|_| Status::cancelled("causal response stream closed"))?;
        }
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }
}

#[tonic::async_trait]
impl DistributedNeuromorphic for DistributedNode {
    async fn join(&self, request: Request<JoinRequest>) -> Result<Response<JoinResponse>, Status> {
        let remote_addr = request.remote_addr();
        let request_metadata = request.metadata().clone();
        let peer_certificate_sha256 = request.peer_certs().and_then(|certificates| {
            certificates
                .first()
                .map(|certificate| certificate_sha256_der(certificate.as_ref()))
        });
        let req = request.into_inner();
        if live_causal_transport_enabled() {
            validate_causal_peer_metadata(
                &request_metadata,
                &req.node_id,
                peer_certificate_sha256.as_deref(),
            )?;
        }
        let (display_addr, connect_addr) = normalize_peer_address(&req.address, remote_addr);
        let node_id = req.node_id.clone();

        let mut state = self.state.write().await;
        if !state.is_orchestrator {
            return Err(Status::permission_denied("Not an orchestrator"));
        }
        // The reply needs nothing else from the state; taking the lock again
        // after scheduling placement would wait behind that placement pass.
        let manager_id = state.node_id.clone();

        let stable_registrations = validate_stable_registration_admission(
            &state,
            &node_id,
            &req.network_resources,
            &req.stable_executors,
        )?;
        let stable_capabilities =
            validate_stable_capability_admission(&req.stable_executor_capabilities)?;
        let stable_executors = stable_registrations
            .iter()
            .cloned()
            .map(stable_registration_to_proto)
            .collect::<Vec<_>>();
        let stable_executor_capabilities = stable_capabilities
            .iter()
            .cloned()
            .map(stable_capability_to_proto)
            .collect::<Vec<_>>();

        let active_networks: Vec<String> = req.network_resources.keys().cloned().collect();
        let node_status = NodeStatus {
            node_id: node_id.clone(),
            address: display_addr.clone(),
            resources: req.resources,
            active_networks,
            stable_executors: stable_executors.clone(),
            stable_executor_capabilities: stable_executor_capabilities.clone(),
            ..Default::default()
        };

        state.nodes.insert(node_id.clone(), node_status);
        for registration in &stable_registrations {
            state
                .stable_network_ids
                .insert(registration.network_id.clone());
        }
        state.peers.insert(node_id.clone(), connect_addr.clone());
        // A process may rejoin with the same stable node id after a restart.
        // Refresh its heartbeat here so another node's concurrent heartbeat
        // cannot evict the new session using the previous process timestamp.
        state
            .last_heartbeat
            .insert(node_id.clone(), std::time::Instant::now());
        for (net_id, net_res) in req.network_resources {
            // Auto-register networks reported by the joining worker that the
            // orchestrator does not already know about (e.g. the worker was
            // configured via NM_BRAINS but the orchestrator was not given a
            // matching NM_ORCHESTRATOR_NETWORK_SPECS entry).
            if !state.network_registry.contains_key(&net_id) {
                let num_layers = (net_res.layer_neuron_counts.len() as u32).max(1);
                state.network_registry.insert(
                    net_id.clone(),
                    proto::NetworkStatus {
                        network_id: net_id.clone(),
                        num_layers,
                        total_neurons: net_res.num_neurons,
                        playing: true,
                        ..Default::default()
                    },
                );
            }
            state
                .network_runtime_metrics
                .entry(net_id)
                .or_default()
                .insert(node_id.clone(), net_res);
        }

        // Registration callbacks run after releasing the state lock because
        // they may persist management evidence and must never delay another
        // heartbeat.
        let registration_observations = stable_registrations.clone();
        let registration_handler = self
            .stable_worker_registration_handler
            .read()
            .ok()
            .and_then(|handler| handler.clone());
        drop(state);
        if let Some(handler) = registration_handler {
            for registration in registration_observations {
                let handler = Arc::clone(&handler);
                let node_id = node_id.clone();
                tokio::task::spawn_blocking(move || handler(node_id, registration));
            }
        }
        let node_clone = self.clone();
        let node_id_clone = node_id.clone();
        tokio::spawn(async move {
            match connect_peer(&connect_addr).await {
                Ok(client) => {
                    let mut state = node_clone.state.write().await;
                    state.clients.insert(node_id_clone, client);
                }
                Err(e) => {
                    nm_err!(
                        "[warn] Failed to connect to peer {} at {}: {}",
                        node_id_clone,
                        connect_addr,
                        e
                    );
                }
            }
        });
        // Place the new node off the RPC path, as heartbeats do. A placement
        // pass over a held multi-hundred-MB checkpoint takes seconds, and
        // passes are serialised; awaiting one here made every Join outlive
        // the worker's RPC timeout once the shared brain's snapshot grew
        // (404 MB, 10-14 s per Join against an 8 s timeout). Restarted
        // workers then retried Join for hours, never heartbeated, never
        // received their LoadNetwork and kept serving the network they had
        // built from their own startup config. The node is registered above,
        // so its LoadNetwork is queued by this pass, or by the orchestrator's
        // periodic pass if another pass holds the gate, and is delivered by
        // the worker's next heartbeat.
        self.schedule_rebalance();

        Ok(Response::new(JoinResponse {
            success: true,
            manager_id,
            initial_assignments: Vec::new(),
        }))
    }

    async fn heartbeat(
        &self,
        request: Request<HeartbeatRequest>,
    ) -> Result<Response<HeartbeatResponse>, Status> {
        let remote_addr = request.remote_addr();
        let request_metadata = request.metadata().clone();
        let peer_certificate_sha256 = request.peer_certs().and_then(|certificates| {
            certificates
                .first()
                .map(|certificate| certificate_sha256_der(certificate.as_ref()))
        });
        let mut state = self.state.write().await;
        let req = request.into_inner();
        if live_causal_transport_enabled() {
            validate_causal_peer_metadata(
                &request_metadata,
                &req.node_id,
                peer_certificate_sha256.as_deref(),
            )?;
        }
        let now = std::time::Instant::now();
        let reported_load_fingerprints = req
            .network_resources
            .iter()
            .map(|(network_id, resources)| (network_id.clone(), resources.load_fingerprint))
            .collect::<HashMap<_, _>>();

        // A worker can outlive its orchestrator membership record when a slow
        // startup heartbeat is pruned.  Do not acknowledge that worker forever:
        // returning an error makes its connection manager perform Join again,
        // which restores the advertised peer address and resource record.
        if state.is_orchestrator && !state.nodes.contains_key(&req.node_id) {
            return Err(Status::not_found(format!(
                "Node {} is not registered; rejoin required",
                req.node_id
            )));
        }

        let stable_registrations = validate_stable_registration_admission(
            &state,
            &req.node_id,
            &req.network_resources,
            &req.stable_executors,
        )?;
        let stable_capabilities =
            validate_stable_capability_admission(&req.stable_executor_capabilities)?;
        let stable_executors = stable_registrations
            .iter()
            .cloned()
            .map(stable_registration_to_proto)
            .collect::<Vec<_>>();
        let stable_executor_capabilities = stable_capabilities
            .iter()
            .cloned()
            .map(stable_capability_to_proto)
            .collect::<Vec<_>>();
        for registration in &stable_registrations {
            state
                .stable_network_ids
                .insert(registration.network_id.clone());
        }

        state.last_heartbeat.insert(req.node_id.clone(), now);

        let mut commands = Vec::new();
        let mut connect_target: Option<String> = None;
        let mut peer_map = HashMap::new();
        let mut network_peers = HashMap::new();
        let mut needs_rebalance = false;
        let mut new_activation_results = Vec::new();
        if state.is_orchestrator {
            // Stable activation commands use an at-least-once delivery
            // contract. Validate and consume only a matching result; a
            // worker cannot acknowledge another network, request or manifest
            // digest by guessing a request ID. Replayed identical results are
            // harmless after the command has already been consumed.
            for result in &req.command_results {
                validate_command_result(result)?;
                let result_key = (req.node_id.clone(), result.request_id.clone());
                if let Some(previous) = state.stable_activation_results.get(&result_key) {
                    if previous != result {
                        return Err(Status::failed_precondition(
                            "stable activation result conflicts with a previous acknowledgement",
                        ));
                    }
                    continue;
                }
                let Some(queue) = state.pending_commands.get_mut(&req.node_id) else {
                    return Err(Status::failed_precondition(
                        "stable activation result has no pending command",
                    ));
                };
                let matching = queue.iter().position(|command| {
                    stable_activation_command_identity(command).is_some_and(
                        |(network_id, request_id, manifest_digest, placement_idempotency_key)| {
                            network_id == result.network_id
                                && request_id == result.request_id
                                && manifest_digest == result.manifest_digest
                                && placement_idempotency_key == result.placement_idempotency_key
                        },
                    )
                });
                let Some(index) = matching else {
                    return Err(Status::failed_precondition(
                        "stable activation result does not match a pending command",
                    ));
                };
                queue.remove(index);
                if state.stable_activation_results.len() >= MAX_PENDING_COMMANDS_PER_NODE {
                    if let Some(oldest) = state.stable_activation_results.keys().next().cloned() {
                        state.stable_activation_results.remove(&oldest);
                    }
                }
                state
                    .stable_activation_results
                    .insert(result_key, result.clone());
                new_activation_results.push(result.clone());
            }

            let stale_nodes: Vec<String> = state
                .last_heartbeat
                .iter()
                .filter_map(|(node_id, last)| {
                    (now.duration_since(*last) > PEER_STALE_AFTER).then_some(node_id.clone())
                })
                .collect();
            if !stale_nodes.is_empty() {
                needs_rebalance = true;
                for node_id in stale_nodes {
                    state.last_heartbeat.remove(&node_id);
                    state.nodes.remove(&node_id);
                    state.peers.remove(&node_id);
                    state.clients.remove(&node_id);
                    state.pending_commands.remove(&node_id);
                    state
                        .stable_activation_results
                        .retain(|(worker, _), _| worker != &node_id);
                    state.ga_inflight_by_peer.remove(&node_id);
                    for metrics in state.network_runtime_metrics.values_mut() {
                        metrics.remove(&node_id);
                    }
                    state
                        .network_runtime_metrics
                        .retain(|_, metrics| !metrics.is_empty());
                    for net in state.network_registry.values_mut() {
                        net.distribution.remove(&node_id);
                    }
                }
            }

            let reported_network_ids: HashSet<String> =
                req.network_resources.keys().cloned().collect();
            // A network this worker ran and still owns layers of, but no
            // longer reports, was lost there (for example its worker
            // panicked and the node unloaded it): place it again.
            if let Some(node) = state.nodes.get(&req.node_id) {
                let vanished = node
                    .active_networks
                    .iter()
                    .filter(|net_id| !reported_network_ids.contains(*net_id))
                    .filter(|net_id| {
                        state
                            .network_registry
                            .get(*net_id)
                            .and_then(|status| status.distribution.get(&req.node_id))
                            .is_some_and(|range| !range.layers.is_empty())
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for net_id in vanished {
                    nm_err!(
                        "[warn] Node {} no longer reports assigned network {}; placing it again",
                        req.node_id,
                        net_id
                    );
                    needs_rebalance = true;
                }
            }
            // A copy of a whole-network placement (one node, no backup
            // layers) running on another node is left over: the network was
            // placed again while this node was still loading it, or it moved
            // away. Once the assigned node runs it, unload the copy here, so
            // a network never steps twice.
            for net_id in leftover_network_copies(&state, &req.node_id, &reported_network_ids) {
                let queue = state
                    .pending_commands
                    .entry(req.node_id.clone())
                    .or_default();
                let unload = proto::network_command::CommandType::UnloadNetwork as i32;
                let load = proto::network_command::CommandType::LoadNetwork as i32;
                queue.retain(|pending| !(pending.network_id == net_id && pending.r#type == load));
                if queue
                    .iter()
                    .any(|pending| pending.network_id == net_id && pending.r#type == unload)
                {
                    continue;
                }
                nm_err!(
                    "[warn] Node {} runs a copy of network {} that is placed elsewhere; unloading the copy",
                    req.node_id,
                    net_id
                );
                enqueue_pending_command(
                    &mut state.pending_commands,
                    req.node_id.clone(),
                    NetworkCommand {
                        r#type: unload,
                        network_id: net_id,
                        ..Default::default()
                    },
                );
            }
            if let Some(node) = state.nodes.get_mut(&req.node_id) {
                node.resources = req.resources;
                node.active_networks = req.network_resources.keys().cloned().collect();
                node.network_resources = req.network_resources.clone();
                node.stable_executors = stable_executors;
                node.stable_executor_capabilities = stable_executor_capabilities;

                let (display_addr, connect_addr) =
                    normalize_peer_address(&node.address, remote_addr);
                if display_addr != node.address {
                    node.address = display_addr;
                }
                state
                    .peers
                    .insert(req.node_id.clone(), connect_addr.clone());
                if !state.clients.contains_key(&req.node_id) {
                    connect_target = Some(connect_addr);
                }
            }

            for metrics in state.network_runtime_metrics.values_mut() {
                metrics.remove(&req.node_id);
            }
            // Update network distribution info with current neuron counts.
            // Also auto-register any networks the worker reports that the
            // orchestrator has not seen yet (handles workers that started
            // before NM_ORCHESTRATOR_NETWORK_SPECS was populated).
            for (net_id, net_res) in req.network_resources {
                if !state.network_registry.contains_key(&net_id) {
                    let num_layers = (net_res.layer_neuron_counts.len() as u32).max(1);
                    state.network_registry.insert(
                        net_id.clone(),
                        proto::NetworkStatus {
                            network_id: net_id.clone(),
                            num_layers,
                            total_neurons: net_res.num_neurons,
                            playing: true,
                            ..Default::default()
                        },
                    );
                    needs_rebalance = true;
                }
                state
                    .network_runtime_metrics
                    .entry(net_id.clone())
                    .or_default()
                    .insert(req.node_id.clone(), net_res.clone());
                if let Some(net_status) = state.network_registry.get_mut(&net_id) {
                    if let Some(range) = net_status.distribution.get_mut(&req.node_id) {
                        // A normal heartbeat must not trigger a fresh capacity
                        // placement. Capacity includes noisy measured latency,
                        // and rebuilding here caused shard oscillation and
                        // repeated UnloadNetwork/LoadNetwork cycles. Rebalance
                        // only when the worker reports a new hosted layer.
                        needs_rebalance |= network_resource_topology_changed(range, &net_res);
                        // Heartbeats can briefly observe a worker between an
                        // unload and its replacement LoadNetwork command.  An
                        // empty report is therefore an unknown observation,
                        // not evidence that the assigned shard has zero
                        // neurons.  Valid reports merge monotonically so a
                        // later heartbeat cannot erase a known count.
                        merge_layer_neuron_counts(
                            &mut range.layer_neuron_counts,
                            &net_res.layer_neuron_counts,
                        );
                        let reported_total =
                            total_neurons_from_distribution(&net_status.distribution);
                        net_status.total_neurons = net_status.total_neurons.max(reported_total);
                        // A worker heartbeat reports legacy executable layer
                        // ranges. Preserve the last successful hierarchical
                        // planner result until the next rebalance refreshes
                        // it; otherwise ordinary heartbeats erase area and
                        // sub-shard telemetry from both placement UIs.
                        if !net_status
                            .hierarchical_shards
                            .iter()
                            .any(|shard| shard.source == "planner")
                        {
                            net_status.hierarchical_shards =
                                hierarchical_placement_from_distribution(
                                    &net_id,
                                    &net_status.distribution,
                                );
                        }
                    }
                }
            }
            state.network_runtime_metrics.retain(|net_id, metrics| {
                !metrics.is_empty() || reported_network_ids.contains(net_id)
            });
            state
                .network_runtime_metrics
                .retain(|_, metrics| !metrics.is_empty());

            if let Some(pending) = state.pending_commands.get_mut(&req.node_id) {
                // Legacy control commands retain their existing one-shot
                // heartbeat behaviour. Load commands are idempotent and stay
                // queued until a worker heartbeat proves the exact assignment
                // was applied; this closes the loss window between command
                // delivery and an asynchronous worker load. Stable activation
                // commands retain their digest-bound result contract.
                //
                // A load command's fingerprint was cached when it was queued,
                // and a large payload goes by reference to a worker that can
                // fetch it: the heartbeat neither hashes nor copies a
                // checkpoint under this lock, and its response stays small
                // enough to meet the worker's deadline.
                let worker_fetches_payloads = req.load_payload_fetch;
                let mut retained = Vec::new();
                for mut command in std::mem::take(pending) {
                    if command.r#type == proto::network_command::CommandType::LoadNetwork as i32 {
                        let applied = command.load_fingerprint().is_some_and(|expected| {
                            reported_load_fingerprints.get(&command.network_id) == Some(&expected)
                        });
                        if applied {
                            continue;
                        }
                        if let Some(delivery) =
                            pending_load_delivery(&command, worker_fetches_payloads, now)
                        {
                            if !delivery.config_json.is_empty() {
                                command.last_inline_delivery = Some(now);
                            }
                            commands.push(delivery);
                        }
                        retained.push(command);
                    } else if stable_activation_command_identity(&command).is_some() {
                        commands.push(command.command().clone());
                        retained.push(command);
                    } else {
                        commands.push(command.into_command());
                    }
                }
                *pending = retained;
            }

            for (node_id, addr) in &state.peers {
                let fresh = state
                    .last_heartbeat
                    .get(node_id)
                    .map(|t| now.duration_since(*t) <= PEER_STALE_AFTER)
                    .unwrap_or(false);
                if fresh {
                    peer_map.insert(node_id.clone(), addr.clone());
                }
            }
            for (net_id, net) in &state.network_registry {
                let nodes = net
                    .distribution
                    .keys()
                    .filter(|node_id| peer_map.contains_key(*node_id))
                    .cloned()
                    .collect::<Vec<_>>();
                let sensory_ingress_node_id = resolve_network_sensory_ingress_owner(net)
                    .ok()
                    .flatten()
                    .filter(|owner| sensory_ingress_owner_is_ready(&state, net_id, owner))
                    .unwrap_or_default();
                network_peers.insert(
                    net_id.clone(),
                    proto::NetworkPeerList {
                        node_ids: nodes,
                        sensory_ingress_node_id,
                    },
                );
            }
        }

        let node_id = req.node_id.clone();
        if let Some(addr) = connect_target {
            let node_clone = self.clone();
            tokio::spawn(async move {
                match connect_peer(&addr).await {
                    Ok(client) => {
                        let mut state = node_clone.state.write().await;
                        state.clients.insert(node_id, client);
                    }
                    Err(e) => {
                        nm_err!("[warn] Failed to refresh peer client at {}: {}", addr, e);
                    }
                }
            });
        }

        let registration_observations = stable_registrations.clone();
        let registration_handler = self
            .stable_worker_registration_handler
            .read()
            .ok()
            .and_then(|handler| handler.clone());
        let registration_node_id = req.node_id.clone();
        let aarnn_depth_hold_networks = state.capacity.policy.hold.iter().cloned().collect();
        let aarnn_depth_hold_all = state.capacity.hold_all;
        let aarnn_depth_permit_networks = if aarnn_depth_hold_all {
            state.capacity.policy.permitted.iter().cloned().collect()
        } else {
            Vec::new()
        };
        let response = Ok(Response::new(HeartbeatResponse {
            acknowledged: true,
            commands,
            peers: peer_map,
            network_peers,
            aarnn_depth_hold_networks,
            aarnn_depth_hold_all,
            aarnn_depth_permit_networks,
        }));
        drop(state);
        if let Some(handler) = registration_handler {
            for registration in registration_observations {
                let handler = Arc::clone(&handler);
                let node_id = registration_node_id.clone();
                // Management persistence is intentionally outside the
                // heartbeat lock and response path. A slow disk must not
                // block unrelated node heartbeats.
                tokio::task::spawn_blocking(move || handler(node_id, registration));
            }
        }
        if !new_activation_results.is_empty() {
            let handler = self
                .stable_activation_result_handler
                .read()
                .ok()
                .and_then(|handler| handler.clone());
            if let Some(handler) = handler {
                for result in new_activation_results {
                    let handler = Arc::clone(&handler);
                    // Registry persistence may involve filesystem I/O. Keep
                    // it outside the heartbeat state lock and RPC response
                    // path so a slow disk cannot block another node's join.
                    tokio::task::spawn_blocking(move || handler(result));
                }
            }
        }
        if needs_rebalance {
            self.schedule_rebalance();
        }
        response
    }

    type StreamSpikesStream = tokio_stream::wrappers::ReceiverStream<Result<SpikeBatch, Status>>;
    type StreamNetworkSnapshotStream =
        tokio_stream::wrappers::ReceiverStream<Result<NetworkSnapshotChunk, Status>>;
    type FetchLoadPayloadStream =
        tokio_stream::wrappers::ReceiverStream<Result<LoadPayloadChunk, Status>>;

    async fn fetch_load_payload(
        &self,
        request: Request<LoadPayloadRequest>,
    ) -> Result<Response<Self::FetchLoadPayloadStream>, Status> {
        let request_metadata = request.metadata().clone();
        let peer_certificate_sha256 = request.peer_certs().and_then(|certificates| {
            certificates
                .first()
                .map(|certificate| certificate_sha256_der(certificate.as_ref()))
        });
        let req = request.into_inner();
        if live_causal_transport_enabled() {
            validate_causal_peer_metadata(
                &request_metadata,
                &req.node_id,
                peer_certificate_sha256.as_deref(),
            )?;
        }
        // Serve only the exact command still queued for this worker. A
        // superseded assignment is not found, so the worker drops it and
        // takes the replacement from a later heartbeat.
        let command = {
            let state = self.state.read().await;
            state
                .pending_commands
                .get(&req.node_id)
                .into_iter()
                .flatten()
                .find(|pending| {
                    pending.r#type == proto::network_command::CommandType::LoadNetwork as i32
                        && pending.network_id == req.network_id
                        && pending.load_fingerprint() == Some(req.load_fingerprint)
                })
                .map(PendingCommand::shared)
        }
        .ok_or_else(|| {
            Status::not_found(format!(
                "no pending load of network {} with fingerprint {} for node {}",
                req.network_id, req.load_fingerprint, req.node_id
            ))
        })?;
        let (sender, receiver) = mpsc::channel(4);
        tokio::spawn(async move {
            for chunk in crate::load_payload::chunks(command) {
                if sender.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }

    async fn inject_external_sensory_frame(
        &self,
        request: Request<proto::SensoryInputFrame>,
    ) -> Result<Response<proto::SensoryInputFrameAck>, Status> {
        validate_external_sensory_gateway_request(&request)?;
        let frame = request.into_inner();
        if !self.state.read().await.is_orchestrator {
            return Err(Status::permission_denied(
                "external sensory frames must be admitted by the cluster orchestrator",
            ));
        }
        let result = if frame.active_spike_indices_present {
            DistributedNode::inject_external_sensory_indices(
                self,
                &frame.network_id,
                &frame.session_id,
                frame.frame_sequence,
                frame.step_index,
                &frame.active_spike_indices,
            )
            .await
        } else {
            let spikes = frame
                .spikes
                .iter()
                .map(|spike| *spike as i8)
                .collect::<Vec<_>>();
            DistributedNode::inject_external_sensory_frame(
                self,
                &frame.network_id,
                &frame.session_id,
                frame.frame_sequence,
                frame.step_index,
                &spikes,
            )
            .await
        };
        result.map_err(Status::unavailable)?;
        Ok(Response::new(proto::SensoryInputFrameAck {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            accepted: true,
            already_applied: false,
            frame_sequence: frame.frame_sequence,
        }))
    }

    async fn prepare_sensory_input(
        &self,
        request: Request<proto::SensoryInputFrame>,
    ) -> Result<Response<proto::SensoryInputFrameAck>, Status> {
        let frame = request.get_ref();
        validate_sensory_rpc_source(&request, &frame.source_node_id)?;
        if live_causal_transport_enabled() {
            return Err(Status::failed_precondition(
                "legacy sensory ingress is disabled by the authoritative causal profile",
            ));
        }
        if frame.schema_version != SENSORY_INPUT_FRAME_SCHEMA_VERSION
            || frame.network_id.trim().is_empty()
            || frame.session_id.trim().is_empty()
            || frame.session_id.len() > 128
            || frame.step_index < 0
            || frame.frame_sequence != frame.step_index as u64
            || frame.spikes.len() > MAX_EXTERNAL_SENSORY_SPIKES
            || frame.active_spike_indices.len() > MAX_EXTERNAL_SENSORY_SPIKES
            || (frame.active_spike_indices_present && !frame.spikes.is_empty())
            || (!frame.active_spike_indices_present && !frame.active_spike_indices.is_empty())
            || frame
                .spikes
                .iter()
                .any(|spike| !(-1..=1).contains(&(*spike as i8)))
        {
            return Err(Status::invalid_argument("invalid bounded sensory frame"));
        }
        {
            let state = self.state.read().await;
            if state.is_orchestrator {
                return Err(Status::permission_denied(
                    "sensory frames must be admitted by an assigned executor worker",
                ));
            }
            if state.stable_network_ids.contains(&frame.network_id) {
                return Err(Status::failed_precondition(
                    "stable networks require the authoritative sensory data plane",
                ));
            }
        }
        let ingress = {
            let state = self.state.read().await;
            state
                .sensory_ingress_mailboxes
                .get(&frame.network_id)
                .cloned()
        }
        .ok_or_else(|| Status::not_found("sensory network is not loaded on this worker"))?;
        let already_applied = self.prepare_local_sensory_frame(&ingress, frame).await?;
        Ok(Response::new(proto::SensoryInputFrameAck {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            accepted: true,
            already_applied,
            frame_sequence: frame.frame_sequence,
        }))
    }

    async fn commit_sensory_input(
        &self,
        request: Request<proto::SensoryInputFrameId>,
    ) -> Result<Response<proto::SensoryInputFrameAck>, Status> {
        let frame_id = request.get_ref();
        validate_sensory_frame_id(frame_id)?;
        validate_sensory_rpc_source(&request, &frame_id.source_node_id)?;
        if live_causal_transport_enabled() {
            return Err(Status::failed_precondition(
                "legacy sensory ingress is disabled by the authoritative causal profile",
            ));
        }
        {
            let state = self.state.read().await;
            if state.is_orchestrator {
                return Err(Status::permission_denied(
                    "sensory frames must be committed by an assigned executor worker",
                ));
            }
        }
        let identity = ExternalSensoryFrameIdentity {
            network_id: frame_id.network_id.clone(),
            source_node_id: frame_id.source_node_id.clone(),
            session_id: frame_id.session_id.clone(),
            sequence: frame_id.frame_sequence,
        };
        let ingress = {
            let state = self.state.read().await;
            state
                .sensory_ingress_mailboxes
                .get(&identity.network_id)
                .cloned()
        }
        .ok_or_else(|| Status::not_found("sensory network is not loaded on this worker"))?;
        let already_applied = self.commit_local_sensory_frame(&ingress, &identity).await?;
        Ok(Response::new(proto::SensoryInputFrameAck {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            accepted: true,
            already_applied,
            frame_sequence: frame_id.frame_sequence,
        }))
    }

    async fn abort_sensory_input(
        &self,
        request: Request<proto::SensoryInputFrameId>,
    ) -> Result<Response<proto::SensoryInputFrameAck>, Status> {
        let frame_id = request.get_ref();
        validate_sensory_frame_id(frame_id)?;
        validate_sensory_rpc_source(&request, &frame_id.source_node_id)?;
        if live_causal_transport_enabled() {
            return Err(Status::failed_precondition(
                "legacy sensory ingress is disabled by the authoritative causal profile",
            ));
        }
        {
            let state = self.state.read().await;
            if state.is_orchestrator {
                return Err(Status::permission_denied(
                    "sensory frame reservations are worker-owned",
                ));
            }
        }
        let identity = ExternalSensoryFrameIdentity {
            network_id: frame_id.network_id.clone(),
            source_node_id: frame_id.source_node_id.clone(),
            session_id: frame_id.session_id.clone(),
            sequence: frame_id.frame_sequence,
        };
        let ingress = {
            let state = self.state.read().await;
            state
                .sensory_ingress_mailboxes
                .get(&identity.network_id)
                .cloned()
        }
        .ok_or_else(|| Status::not_found("sensory network is not loaded on this worker"))?;
        self.abort_local_sensory_frame(&ingress, &identity).await;
        Ok(Response::new(proto::SensoryInputFrameAck {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            accepted: true,
            already_applied: false,
            frame_sequence: frame_id.frame_sequence,
        }))
    }

    async fn stream_spikes(
        &self,
        request: Request<tonic::Streaming<SpikeBatch>>,
    ) -> Result<Response<Self::StreamSpikesStream>, Status> {
        if live_causal_transport_enabled() {
            return Err(Status::failed_precondition(
                "legacy SpikeBatch transport is disabled by the authoritative causal profile",
            ));
        }
        let remote_addr = request.remote_addr();
        let mut stream = request.into_inner();
        let node = self.clone();

        let (response_keepalive, rx) = mpsc::channel(128);

        tokio::spawn(async move {
            // Keep the response side open for as long as the request stream is
            // alive. Dropping this sender when the RPC handler returned made
            // every nominally persistent stream observe EOF immediately, so
            // peers fell back to short-lived burst streams and eventually hit
            // HTTP/2 ENHANCE_YOUR_CALM/too_many_resets failures.
            let response_keepalive = response_keepalive;
            while let Some(batch) = stream.message().await.unwrap_or(None) {
                let exclude_node = {
                    let state_lock = node.state.read().await;
                    if state_lock.is_orchestrator {
                        peer_id_from_remote_addr(&state_lock, remote_addr)
                    } else {
                        None
                    }
                };
                node.handle_incoming_spike_batch(batch, exclude_node).await;
            }
            drop(response_keepalive);
        });

        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            rx,
        )))
    }

    async fn update_network(
        &self,
        request: Request<NetworkUpdateRequest>,
    ) -> Result<Response<NetworkUpdateResponse>, Status> {
        let req = request.into_inner();
        let network_id = req.network_id.clone();
        let refreshed_transition_payload =
            if let Some(proto::network_update_request::Update::Config(config_update)) =
                req.update.as_ref()
            {
                if config_update.config_json.is_empty() {
                    None
                } else {
                    let requested_payload =
                        String::from_utf8_lossy(&config_update.config_json).to_string();
                    self.maybe_refresh_manual_transition_payload(&network_id, &requested_payload)
                        .await
                }
            } else {
                None
            };
        let mut state = self.state.write().await;

        if !state.is_orchestrator {
            // Workers have no management authority. Commands must be
            // authorised and recorded by the orchestrator, then delivered
            // through the existing fenced heartbeat command queue. This
            // closes the direct worker mutation bypass during management
            // cutover and prevents a forged worker address from controlling a
            // local shard.
            return Err(Status::permission_denied(
                "management mutations are orchestrator-only",
            ));
        }

        let mut commands_to_send = Vec::new();
        let mut local_control: Option<proto::control_update::Action> = None;
        let mut local_net_arc: Option<Arc<RwLock<ManagedNetwork>>> = None;
        let mut needs_rebalance = false;
        let local_net_arc_candidate = state.networks.get(&network_id).cloned();

        let response = {
            let (network_registry, network_snapshots, pending_commands, last_deployment_transition) = {
                let state = &mut *state;
                (
                    &mut state.network_registry,
                    &mut state.network_snapshots,
                    &mut state.pending_commands,
                    &mut state.last_deployment_transition,
                )
            };
            if let Some(net_status) = network_registry.get_mut(&network_id) {
                if let Some(update) = req.update {
                    match update {
                        proto::network_update_request::Update::Config(c) => {
                            let mut effective_cfg_bytes = c.config_json.clone();
                            if !c.config_json.is_empty() {
                                let effective_cfg_json =
                                    refreshed_transition_payload.clone().unwrap_or_else(|| {
                                        String::from_utf8_lossy(&c.config_json).to_string()
                                    });
                                effective_cfg_bytes = effective_cfg_json.as_bytes().to_vec();
                                let previous_payload = network_snapshots
                                    .get(&network_id)
                                    .filter(|payload| !payload.trim().is_empty())
                                    .map(String::as_str)
                                    .unwrap_or(net_status.config_json.as_str());
                                let previous_deployment =
                                    network_deployment_from_payload(previous_payload)
                                        .unwrap_or_default();
                                let next_deployment =
                                    network_deployment_from_payload(&effective_cfg_json)
                                        .unwrap_or_default();
                                let live_transition_requested =
                                    previous_deployment != next_deployment;
                                let network_is_live = local_net_arc_candidate.is_some()
                                    || !net_status.distribution.is_empty();
                                let manual_transition_allowed = previous_deployment
                                    .allows_live_transition()
                                    || next_deployment.allows_live_transition();
                                if live_transition_requested
                                    && network_is_live
                                    && !manual_transition_allowed
                                {
                                    return Err(Status::failed_precondition(format!(
                                        "live deployment transition for '{}' requires deployment.transition_policy.allow_live_transition=true",
                                        network_id
                                    )));
                                }
                                net_status.config_json = effective_cfg_json.clone();
                                sync_network_status_deployment(net_status, &next_deployment);
                                if let Ok(snap) =
                                    crate::runner::decode_snapshot_with_profile_backfill(
                                        &effective_cfg_json,
                                    )
                                {
                                    network_snapshots
                                        .insert(network_id.clone(), effective_cfg_json.clone());
                                    net_status.num_layers =
                                        configured_execution_layer_count(&snap.net);
                                    // Snapshot imports should be redistributed across all active nodes.
                                    needs_rebalance = true;
                                } else if let Ok(net_cfg) =
                                    serde_json::from_str::<NetworkConfig>(&net_status.config_json)
                                {
                                    // Keep layer metadata in sync for config-only updates too.
                                    let updated_layers = configured_execution_layer_count(&net_cfg);
                                    if updated_layers > 0 && updated_layers != net_status.num_layers
                                    {
                                        net_status.num_layers = updated_layers;
                                        needs_rebalance = true;
                                    }
                                    // Avoid stale snapshot reuse after switching to config-only payloads.
                                    network_snapshots.remove(&network_id);
                                } else {
                                    // Unknown payload shape: clear stale snapshots to avoid replaying old topology.
                                    network_snapshots.remove(&network_id);
                                }
                                if live_transition_requested {
                                    needs_rebalance = true;
                                    let transition_record = DeploymentTransitionRecord {
                                        observed_at: std::time::Instant::now(),
                                        ts_ms: unix_timestamp_ms_now(),
                                        reason: format!(
                                            "manual deployment transition: {} -> {}",
                                            deployment_modes_label(&previous_deployment),
                                            deployment_modes_label(&next_deployment)
                                        ),
                                        source: "manual".to_string(),
                                    };
                                    sync_network_status_transition(
                                        net_status,
                                        Some(&transition_record),
                                    );
                                    last_deployment_transition
                                        .insert(network_id.clone(), transition_record);
                                }
                            }
                            if !c.neuron_model.is_empty() {
                                net_status.neuron_model = c.neuron_model.clone();
                            }
                            if !c.learning_rule.is_empty() {
                                net_status.learning_rule = c.learning_rule.clone();
                            }

                            // Prepare commands for all nodes in the distribution
                            for (node_id, range) in &net_status.distribution {
                                let redundant = range.backup_layers.clone();

                                let cmd = NetworkCommand {
                                    r#type: proto::network_command::CommandType::LoadNetwork as i32,
                                    network_id: network_id.clone(),
                                    config_json: effective_cfg_bytes.clone(),
                                    layers: hosted_layers_for_assignment(&range.layers, &redundant),
                                    redundant_layers: redundant,
                                    desired_aarnn_depth: net_status.desired_aarnn_depth,
                                    neuron_model: c.neuron_model.clone(),
                                    learning_rule: c.learning_rule.clone(),
                                    payload_bytes: 0,
                                    load_fingerprint: 0,
                                };
                                commands_to_send.push((node_id.clone(), cmd));
                            }
                        }
                        proto::network_update_request::Update::Control(c) => {
                            let action = proto::control_update::Action::try_from(c.action)
                                .map_err(|_| Status::invalid_argument("invalid control action"))?;
                            let cmd_type = command_type_from_action(action);

                            match action {
                                proto::control_update::Action::Start
                                | proto::control_update::Action::Repeat => {
                                    net_status.playing = true;
                                }
                                proto::control_update::Action::Stop
                                | proto::control_update::Action::Reset
                                | proto::control_update::Action::New => {
                                    net_status.playing = false;
                                }
                            }

                            local_control = Some(action);
                            local_net_arc = local_net_arc_candidate.clone();

                            if matches!(action, proto::control_update::Action::New) {
                                let model = NeuronModel::from_str(&net_status.neuron_model)
                                    .unwrap_or(NeuronModel::Aarnn);
                                let learning = Learning::from_str(&net_status.learning_rule)
                                    .unwrap_or(Learning::Aarnn);
                                let (fresh_cfg, fresh_json) = fresh_single_neuron_snapshot(
                                    net_status.desired_aarnn_depth,
                                    model,
                                    learning,
                                )
                                .map_err(|e| {
                                    Status::internal(format!("new network failed: {}", e))
                                })?;
                                net_status.config_json = fresh_json.clone();
                                net_status.num_layers =
                                    configured_execution_layer_count(&fresh_cfg);
                                // `New` replaces the biological state, so
                                // reset its published dimension together with
                                // the fresh snapshot. Rebalance will preserve
                                // this value across the subsequent worker
                                // command/heartbeat interval.
                                net_status.total_neurons = configured_total_neurons(&fresh_json);
                                if net_status.neuron_model.is_empty() {
                                    net_status.neuron_model = model.to_str().to_string();
                                }
                                if net_status.learning_rule.is_empty() {
                                    net_status.learning_rule = learning.to_str().to_string();
                                }
                                network_snapshots.insert(network_id.clone(), fresh_json);
                                sync_network_status_deployment(net_status, &fresh_cfg.deployment);
                                sync_network_status_transition(net_status, None);
                                last_deployment_transition.remove(&network_id);
                                needs_rebalance = true;
                            } else {
                                for (node_id, _range) in &net_status.distribution {
                                    let cmd = NetworkCommand {
                                        r#type: cmd_type as i32,
                                        network_id: network_id.clone(),
                                        config_json: Vec::new(),
                                        layers: Vec::new(),
                                        redundant_layers: Vec::new(),
                                        desired_aarnn_depth: net_status.desired_aarnn_depth,
                                        neuron_model: String::new(),
                                        learning_rule: String::new(),
                                        payload_bytes: 0,
                                        load_fingerprint: 0,
                                    };
                                    commands_to_send.push((node_id.clone(), cmd));
                                }
                            }
                        }
                        _ => {
                            nm_log!("[warn] Unsupported network update type");
                        }
                    }
                }

                // Apply all pending commands
                for (node_id, cmd) in commands_to_send {
                    enqueue_pending_command(pending_commands, node_id, cmd);
                }

                Ok(Response::new(NetworkUpdateResponse { success: true }))
            } else {
                Err(Status::not_found("Network not found"))
            }
        };
        drop(state);

        if let (Some(net_arc), Some(action)) = (local_net_arc, local_control) {
            let mut net = net_arc.write().await;
            apply_control_to_managed_network(&mut net, action);
            lock_external_sensory_ingress(&net.external_sensory_ingress)
                .sync_network_metadata(&net);
        }
        if needs_rebalance {
            self.rebalance_networks().await;
        }

        response
    }

    async fn get_system_status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<StatusResponse>, Status> {
        let state = self.state.read().await;
        let mut networks = state.network_registry.values().cloned().collect::<Vec<_>>();
        for status in &mut networks {
            // The held checkpoint's deployment is parsed once per checkpoint,
            // not once per status call (see `HeldNetworkPayload`).
            let deployment = network_status_deployment(
                &state.network_snapshots,
                &status.network_id,
                &status.config_json,
            )
            .unwrap_or_default();
            sync_network_status_deployment(status, &deployment);
            sync_network_status_transition(
                status,
                state.last_deployment_transition.get(&status.network_id),
            );
        }
        let autoscale_config = crate::autoscale::AutoscaleConfig::from_env();
        let autoscale = autoscale_config.enabled.then(|| {
            let provider = std::env::var("NM_AUTOSCALE_PROVIDER")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "none".to_owned());
            Self::autoscale_status(&state, &autoscale_config, &provider)
        });
        Ok(Response::new(StatusResponse {
            nodes: state.nodes.values().cloned().collect(),
            networks,
            autoscale,
        }))
    }

    async fn run_ga_evaluation(
        &self,
        request: Request<GaEvaluationRequest>,
    ) -> Result<Response<GaEvaluationResponse>, Status> {
        if live_causal_transport_enabled() {
            validate_live_request(&request)?;
        }
        let req = request.into_inner();
        let req_json = req.config_json;
        let config: crate::config::NetworkConfig = serde_json::from_str(&req_json)
            .map_err(|e| Status::invalid_argument(format!("Invalid config JSON: {}", e)))?;

        let sim_time_ms = req.sim_time_ms;
        let seed = req.seed;

        let mut tried_peers: HashSet<String> = HashSet::new();
        let eval_timeout = crate::ga::ga_remote_eval_timeout();
        loop {
            let forward_target: Option<(
                String,
                DistributedNeuromorphicClient<tonic::transport::Channel>,
            )> = {
                let mut state = self.state.write().await;
                if state.is_orchestrator && !state.clients.is_empty() {
                    let mut best: Option<(
                        String,
                        f32,
                        DistributedNeuromorphicClient<tonic::transport::Channel>,
                    )> = None;
                    let mut fallback: Option<(
                        String,
                        f32,
                        DistributedNeuromorphicClient<tonic::transport::Channel>,
                    )> = None;
                    for (peer_id, client) in state.clients.iter() {
                        if tried_peers.contains(peer_id) {
                            continue;
                        }
                        let res = state.nodes.get(peer_id).and_then(|n| n.resources.as_ref());
                        let capacity = res.map(|r| r.capacity_score.max(0.1)).unwrap_or(1.0);
                        let busy = res.map(|r| r.ga_evaluating).unwrap_or(false);
                        let pacing = res.map(|r| r.ga_pacing).unwrap_or(false);
                        let inflight = *state.ga_inflight_by_peer.get(peer_id).unwrap_or(&0);
                        if inflight >= 1 {
                            continue;
                        }
                        let score = capacity / (1.0 + inflight as f32);
                        if !busy
                            && !pacing
                            && best.as_ref().map(|(_, s, _)| score > *s).unwrap_or(true)
                        {
                            best = Some((peer_id.clone(), score, client.clone()));
                        }
                        if fallback
                            .as_ref()
                            .map(|(_, s, _)| score > *s)
                            .unwrap_or(true)
                        {
                            fallback = Some((peer_id.clone(), score, client.clone()));
                        }
                    }

                    let pick = if best.is_none() { fallback } else { best };
                    if let Some((peer_id, _score, client)) = pick {
                        *state
                            .ga_inflight_by_peer
                            .entry(peer_id.clone())
                            .or_insert(0) += 1;
                        Some((peer_id, client))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            let Some((peer_id, mut client)) = forward_target else {
                break;
            };
            let req_fwd = GaEvaluationRequest {
                config_json: req_json.clone(),
                sim_time_ms,
                seed,
            };
            let sender_node_id = self.state.read().await.node_id.clone();
            let req_fwd = authenticated_request(req_fwd, &sender_node_id).map_err(|error| {
                Status::failed_precondition(format!(
                    "cannot authenticate GA evaluation forwarding request: {error}"
                ))
            })?;
            let resp = tokio::time::timeout(eval_timeout, client.run_ga_evaluation(req_fwd)).await;
            {
                let mut state = self.state.write().await;
                if let Some(count) = state.ga_inflight_by_peer.get_mut(&peer_id) {
                    *count = count.saturating_sub(1);
                }
            }
            match resp {
                Ok(Ok(resp)) => return Ok(resp),
                Ok(Err(e)) => {
                    nm_err!("[warn] GA eval forward to {} failed: {}", peer_id, e);
                }
                Err(_) => {
                    nm_err!(
                        "[warn] GA eval forward to {} timed out after {:?}.",
                        peer_id,
                        eval_timeout
                    );
                }
            }

            {
                let mut state = self.state.write().await;
                state.clients.remove(&peer_id);
            }
            tried_peers.insert(peer_id);
        }
        if !tried_peers.is_empty() {
            nm_err!("[warn] GA eval forwarding failed; falling back to local eval.");
        }

        let _permit = crate::ga::acquire_evaluation_permit().await;

        {
            let mut state = self.state.write().await;
            state.ga_evaluating = true;
            state.ga_eval_progress = 0.0;
            state.ga_active_eval_seed = seed;
        }

        // Run simulation in a blocking task to avoid stalling the executor
        let fitness = tokio::task::spawn_blocking(move || {
            crate::ga::GASearch::evaluate_individual(&config, sim_time_ms, seed)
        })
        .await
        .map_err(|e| {
            nm_err!("[error] Simulation task failed: {}", e);
            Status::internal(format!("Simulation task failed: {}", e))
        })?;

        {
            let mut state = self.state.write().await;
            state.ga_evaluating = false;
            state.ga_eval_progress = 1.0;
            state.ga_total_evaluations += 1;
        }

        Ok(Response::new(GaEvaluationResponse { fitness }))
    }

    async fn get_network_snapshot(
        &self,
        request: Request<NetworkSnapshotRequest>,
    ) -> Result<Response<NetworkSnapshotResponse>, Status> {
        if live_causal_transport_enabled() {
            validate_live_request(&request)?;
        }
        let req = request.into_inner();
        let net_id = req.network_id.clone();
        let cut_epoch = req.cut_epoch;
        let net_id_for_cut = net_id.clone();
        let net_arc = {
            let state = self.state.read().await;
            state.networks.get(&req.network_id).cloned()
        };

        let Some(net_arc) = net_arc else {
            return Err(Status::not_found("network not hosted on this node"));
        };
        let local_node_id = self.state.read().await.node_id.clone();
        if req.pause_for_handoff {
            // Migration handoff: stop here first, so the export is the
            // network's final state on this node and the new owner resumes
            // from exactly that step (no lost or repeated steps).
            let mut net = net_arc.write().await;
            if net.playing {
                net.playing = false;
                lock_external_sensory_ingress(&net.external_sensory_ingress)
                    .sync_network_metadata(&net);
            }
            nm_log!(
                "[autoscale] Network {} paused at step {} on node {} for a migration handoff",
                net.id,
                net.runner.t,
                local_node_id
            );
        }

        let (
            snapshot_json,
            channel_state_json,
            authoritative_state_json,
            step,
            sim_time_ms_bits,
            cut_evidence,
        ) = {
            let export_permit = self
                .snapshot_export_gate
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| Status::unavailable("snapshot export gate closed"))?;
            tokio::task::spawn_blocking(move || {
                // Held until the blocking export finishes, even if the client
                // has gone away and this handler was dropped.
                let _export_permit = export_permit;
                // Copy under the read lock, serialise after releasing it.
                let (captured, authoritative_state_json) = {
                    let net = net_arc.blocking_read();
                    (
                        capture_local_shard_snapshot(&net)?,
                        local_authoritative_state_json(&net)?,
                    )
                };
                let (snapshot_json, channel_state_json, step, sim_time_ms_bits) =
                    captured.into_json()?;
                let cut_evidence = if cut_epoch == 0 {
                    None
                } else {
                    Some(local_cut_evidence(
                        &net_id_for_cut,
                        &local_node_id,
                        cut_epoch,
                        &snapshot_json,
                        &channel_state_json,
                    )?)
                };
                Ok::<_, String>((
                    snapshot_json,
                    channel_state_json,
                    authoritative_state_json,
                    step,
                    sim_time_ms_bits,
                    cut_evidence,
                ))
            })
            .await
            .map_err(|e| Status::internal(format!("snapshot task failed: {}", e)))?
            .map_err(|e| Status::internal(format!("snapshot export failed: {}", e)))?
        };

        let (participant_json, channel_marker_json) = match cut_evidence {
            Some((participant, marker)) => (
                serde_json::to_string(&participant)
                    .map_err(|error| Status::internal(error.to_string()))?,
                serde_json::to_string(&marker)
                    .map_err(|error| Status::internal(error.to_string()))?,
            ),
            None => (String::new(), String::new()),
        };
        Ok(Response::new(NetworkSnapshotResponse {
            network_id: net_id,
            snapshot_json,
            step,
            sim_time_ms_bits,
            channel_state_json,
            authoritative_state_json,
            cut_epoch,
            participant_json,
            channel_marker_json,
        }))
    }

    async fn stream_network_snapshot(
        &self,
        request: Request<NetworkSnapshotRequest>,
    ) -> Result<Response<Self::StreamNetworkSnapshotStream>, Status> {
        let response =
            <Self as proto::distributed_neuromorphic_server::DistributedNeuromorphic>::get_network_snapshot(
                self, request,
            )
            .await?
            .into_inner();
        let chunks = crate::snapshot_transfer::SnapshotChunkEncoder::new(response);
        let (sender, receiver) = mpsc::channel(2);
        tokio::spawn(async move {
            for chunk in chunks {
                if sender.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }

    async fn get_display_projection(
        &self,
        request: Request<DisplayProjectionRequest>,
    ) -> Result<Response<DisplayProjectionResponse>, Status> {
        if live_causal_transport_enabled() {
            validate_live_request(&request)?;
        }
        let request = request.into_inner();
        let network_id = request.network_id;
        let max_nodes = (request.max_nodes as usize).clamp(1, 4096);
        let max_edges = (request.max_edges as usize).clamp(1, 32_768);
        let region = request
            .region
            .map(|region| crate::morphology_contract::AxisAlignedBox {
                min: crate::morphology_contract::Vec3 {
                    x: region.min_x_mm,
                    y: region.min_y_mm,
                    z: region.min_z_mm,
                },
                max: crate::morphology_contract::Vec3 {
                    x: region.max_x_mm,
                    y: region.max_y_mm,
                    z: region.max_z_mm,
                },
            });
        if let Some(region) = region {
            region.validate().map_err(|error| {
                Status::invalid_argument(format!("invalid display tile: {error}"))
            })?;
        }
        let view_modes: Vec<(&'static str, crate::morphology_contract::DisplayMode)> =
            match request.display_mode.as_str() {
                "" => vec![
                    (
                        "synthetic_columns",
                        crate::morphology_contract::DisplayMode::SyntheticColumns,
                    ),
                    (
                        "anatomical",
                        crate::morphology_contract::DisplayMode::Anatomical,
                    ),
                ],
                "synthetic_columns" => vec![(
                    "synthetic_columns",
                    crate::morphology_contract::DisplayMode::SyntheticColumns,
                )],
                "anatomical" => vec![(
                    "anatomical",
                    crate::morphology_contract::DisplayMode::Anatomical,
                )],
                _ => return Err(Status::invalid_argument("unsupported display mode")),
            };
        let network = {
            let state = self.state.read().await;
            state.networks.get(&network_id).cloned()
        }
        .ok_or_else(|| Status::not_found("network not hosted on this node"))?;

        let (step, sim_time_ms_bits, network_summary_json, display_snapshots_json) =
            tokio::task::spawn_blocking(move || {
                let network = network.blocking_read();
                let runner = &network.runner;
                let step = runner.t.max(0) as u64;
                let sim_time_ms_bits = runner.t_ms.max(0.0).to_bits();
                let network_summary_json = serde_json::to_string(&runner.net)
                    .map_err(|error| format!("network summary encoding failed: {error}"))?;
                let mut display_snapshots = BTreeMap::new();
                for (key, mode) in view_modes {
                    let display_snapshot =
                        crate::engine::RunnerEngine::display_snapshot_for_runner_in_region(
                            runner,
                            mode,
                            step.saturating_add(1),
                            max_nodes,
                            max_edges,
                            true,
                            region,
                        )
                        .map_err(|error| format!("{key} display projection failed: {error}"))?;
                    display_snapshots.insert(key, display_snapshot);
                }
                let display_snapshots_json = serde_json::to_string(&display_snapshots)
                    .map_err(|error| format!("display projection encoding failed: {error}"))?;
                Ok::<_, String>((
                    step,
                    sim_time_ms_bits,
                    network_summary_json,
                    display_snapshots_json,
                ))
            })
            .await
            .map_err(|error| Status::internal(format!("display projection task failed: {error}")))?
            .map_err(Status::internal)?;

        Ok(Response::new(DisplayProjectionResponse {
            network_id,
            step,
            sim_time_ms_bits,
            network_summary_json,
            display_snapshots_json,
        }))
    }

    async fn get_cluster_network_snapshot(
        &self,
        request: Request<ClusterNetworkSnapshotRequest>,
    ) -> Result<Response<ClusterNetworkSnapshotResponse>, Status> {
        if live_causal_transport_enabled() {
            validate_live_request(&request)?;
        }
        let network_id = request.into_inner().network_id;
        let (node_id, expected_assignment, local_network, clients, addresses, is_orchestrator) = {
            let state = self.state.read().await;
            let Some(status) = state.network_registry.get(&network_id) else {
                return Err(Status::not_found(
                    "network is not registered on the orchestrator",
                ));
            };
            // Compatibility placements can keep a warm copy on a selected
            // worker whose active layer list is empty. Those copies are
            // useful for reassignment and placement visibility, but they are
            // not authoritative shards and must not participate in a global
            // snapshot, which requires one unique owner per layer.
            let expected_assignment = status
                .distribution
                .iter()
                .filter(|(_, range)| !range.layers.is_empty())
                .map(|(node_id, range)| (node_id.clone(), range.layers.clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            let addresses = expected_assignment
                .keys()
                .filter(|candidate| candidate.as_str() != state.node_id)
                .map(|candidate| (candidate.clone(), connect_addr_for_node(&state, candidate)))
                .collect::<HashMap<_, _>>();
            (
                state.node_id.clone(),
                expected_assignment,
                state.networks.get(&network_id).cloned(),
                state.clients.clone(),
                addresses,
                state.is_orchestrator,
            )
        };
        if !is_orchestrator {
            return Err(Status::permission_denied(
                "cluster snapshots may only be assembled by the orchestrator",
            ));
        }

        // A configured evidence root makes the control-plane epoch survive a
        // restart. Without it, retain the in-memory compatibility counter;
        // neither mode uses wall-clock time as biological time.
        let cut_store = match std::env::var_os("NM_CONSISTENT_CUT_ROOT") {
            Some(root) => Some(
                tokio::task::spawn_blocking(move || {
                    crate::consistent_cut::FileConsistentCutStore::new(PathBuf::from(root))
                })
                .await
                .map_err(|error| {
                    Status::internal(format!("consistent-cut store task failed: {error}"))
                })?
                .map_err(|error| Status::failed_precondition(error.to_string()))?,
            ),
            None => None,
        };
        let snapshot_store = match std::env::var_os("NM_CLUSTER_SNAPSHOT_ROOT") {
            Some(root) => Some(
                tokio::task::spawn_blocking(move || {
                    crate::cluster_snapshot::FileClusterSnapshotStore::new(PathBuf::from(root))
                })
                .await
                .map_err(|error| {
                    Status::internal(format!("cluster snapshot store task failed: {error}"))
                })?
                .map_err(|error| Status::failed_precondition(error.to_string()))?,
            ),
            None => None,
        };
        let cut_epoch = if let Some(store) = cut_store.as_ref() {
            let store = store.clone();
            tokio::task::spawn_blocking(move || store.next_epoch())
                .await
                .map_err(|error| {
                    Status::internal(format!("consistent-cut epoch task failed: {error}"))
                })?
                .map_err(|error| Status::failed_precondition(error.to_string()))?
        } else {
            let mut state = self.state.write().await;
            let epoch = state
                .consistent_cut_epochs
                .entry(network_id.clone())
                .or_insert(0);
            *epoch = epoch
                .checked_add(1)
                .ok_or_else(|| Status::failed_precondition("consistent-cut epoch exhausted"))?;
            *epoch
        };
        if cut_store.is_some() {
            self.state
                .write()
                .await
                .consistent_cut_epochs
                .insert(network_id.clone(), cut_epoch);
        }

        let (cut_sender, cut_receiver) =
            tokio::sync::mpsc::channel(expected_assignment.len().saturating_mul(2).max(1));
        let cut_participants = expected_assignment.keys().cloned().collect::<Vec<_>>();
        let cut_channels = expected_assignment
            .keys()
            .map(|node_id| format!("{network_id}/{node_id}"))
            .collect::<Vec<_>>();
        // Start the collector before any shard request. Evidence is consumed
        // as independent RPCs finish, so a slow shard does not make the
        // control path pretend that all markers arrived together.
        let cut_task = if let Some(store) = cut_store.as_ref() {
            let store = store.clone();
            let participants = cut_participants.clone();
            let channels = cut_channels.clone();
            let coordinator =
                tokio::task::spawn_blocking(move || store.begin(cut_epoch, participants, channels))
                    .await
                    .map_err(|error| {
                        Status::internal(format!("consistent-cut coordinator task failed: {error}"))
                    })?
                    .map_err(|error| Status::failed_precondition(error.to_string()))?;
            tokio::spawn(async move {
                AsyncConsistentCutCollector::new_persisted(coordinator, cut_receiver)
                    .finalise()
                    .await
            })
        } else {
            let coordinator =
                ConsistentCutCoordinator::begin(cut_epoch, cut_participants, cut_channels)
                    .map_err(|error| Status::failed_precondition(error.to_string()))?;
            tokio::spawn(async move {
                AsyncConsistentCutCollector::new(coordinator, cut_receiver)
                    .finalise()
                    .await
            })
        };
        let mut tasks = tokio::task::JoinSet::new();
        for (shard_node_id, layers) in expected_assignment.iter() {
            if shard_node_id == &node_id {
                let Some(network) = local_network.clone() else {
                    continue;
                };
                let shard_node_id = shard_node_id.clone();
                let layers = layers.clone();
                let network_id_for_task = network_id.clone();
                let cut_sender = cut_sender.clone();
                tasks.spawn(async move {
                    let (input, evidence) = tokio::task::spawn_blocking(move || {
                        let network = network.blocking_read();
                        let (snapshot_json, channel_state_json, _step, _sim_time_ms_bits) =
                            local_shard_snapshot(&network)?;
                        let authoritative_state_json = local_authoritative_state_json(&network)?;
                        let (participant, marker) = local_cut_evidence(
                            &network_id_for_task,
                            &shard_node_id,
                            cut_epoch,
                            &snapshot_json,
                            &channel_state_json,
                        )?;
                        Ok::<_, String>((
                            ShardSnapshotInput {
                                node_id: shard_node_id,
                                layers,
                                snapshot_json,
                                channel_state_json,
                                authoritative_state_json,
                            },
                            cluster_snapshot::LiveCutEvidence {
                                participant,
                                marker,
                            },
                        ))
                    })
                    .await
                    .map_err(|error| error.to_string())??;
                    cut_sender
                        .send(ConsistentCutMessage::Participant(
                            evidence.participant.clone(),
                        ))
                        .await
                        .map_err(|_| "consistent-cut collector closed".to_owned())?;
                    cut_sender
                        .send(ConsistentCutMessage::Marker(evidence.marker.clone()))
                        .await
                        .map_err(|_| "consistent-cut collector closed".to_owned())?;
                    Ok::<_, String>((input, evidence))
                });
                continue;
            }

            let Some(address) = addresses.get(shard_node_id).and_then(Clone::clone) else {
                continue;
            };
            let client = clients.get(shard_node_id).cloned();
            let network_id_for_task = network_id.clone();
            let shard_node_id = shard_node_id.clone();
            let layers = layers.clone();
            let cut_sender = cut_sender.clone();
            let sender_node_id = node_id.clone();
            tasks.spawn(async move {
                let mut client = match client {
                    Some(client) => client,
                    None => connect_peer_with_timeout(&address, Duration::from_secs(2))
                        .await
                        .map_err(|error| error.to_string())?,
                };
                let request = authenticated_request(
                    NetworkSnapshotRequest {
                        network_id: network_id_for_task.clone(),
                        cut_epoch,
                        ..Default::default()
                    },
                    &sender_node_id,
                )
                .map_err(|error| error.to_string())?;
                let mut request = request;
                request.set_timeout(Duration::from_secs(6 * 60 * 60));
                let response = tokio::time::timeout(
                    Duration::from_secs(3),
                    client.stream_network_snapshot(request),
                )
                .await
                .map_err(|_| "shard snapshot request timed out".to_owned())?
                .map_err(|error| error.to_string())?
                .into_inner();
                let response = crate::snapshot_transfer::collect_snapshot_stream(response).await?;
                if response.network_id != network_id_for_task {
                    return Err(format!(
                        "shard returned network '{}' instead of requested network",
                        response.network_id
                    ));
                }
                if response.cut_epoch != cut_epoch
                    || response.participant_json.is_empty()
                    || response.channel_marker_json.is_empty()
                {
                    return Err("shard did not return matching consistent-cut evidence".to_owned());
                }
                let participant = serde_json::from_str(&response.participant_json)
                    .map_err(|error| format!("invalid participant evidence: {error}"))?;
                let marker = serde_json::from_str(&response.channel_marker_json)
                    .map_err(|error| format!("invalid channel marker evidence: {error}"))?;
                let evidence = cluster_snapshot::LiveCutEvidence {
                    participant,
                    marker,
                };
                cut_sender
                    .send(ConsistentCutMessage::Participant(
                        evidence.participant.clone(),
                    ))
                    .await
                    .map_err(|_| "consistent-cut collector closed".to_owned())?;
                cut_sender
                    .send(ConsistentCutMessage::Marker(evidence.marker.clone()))
                    .await
                    .map_err(|_| "consistent-cut collector closed".to_owned())?;
                Ok::<_, String>((
                    ShardSnapshotInput {
                        node_id: shard_node_id,
                        layers,
                        snapshot_json: response.snapshot_json,
                        channel_state_json: response.channel_state_json,
                        authoritative_state_json: response.authoritative_state_json,
                    },
                    evidence,
                ))
            });
        }
        drop(cut_sender);

        let mut inputs = Vec::with_capacity(expected_assignment.len());
        let mut evidence = Vec::with_capacity(expected_assignment.len());
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok((input, cut_evidence))) => {
                    inputs.push(input);
                    evidence.push(cut_evidence);
                }
                Ok(Err(error)) => {
                    return Err(Status::failed_precondition(format!(
                        "cluster snapshot shard unavailable: {}",
                        error
                    )));
                }
                Err(error) => {
                    return Err(Status::internal(format!(
                        "cluster snapshot task failed: {}",
                        error
                    )));
                }
            }
        }

        let cut = cut_task
            .await
            .map_err(|error| Status::internal(format!("consistent-cut task failed: {error}")))?
            .map_err(|error| Status::failed_precondition(error.to_string()))?;
        let snapshot = cluster_snapshot::assemble_live(
            network_id,
            &expected_assignment,
            inputs,
            evidence,
            cut,
        )
        .map_err(|error| Status::failed_precondition(error.to_string()))?;
        if let Some(store) = snapshot_store {
            let snapshot_to_publish = snapshot.clone();
            tokio::task::spawn_blocking(move || store.publish_idempotent(&snapshot_to_publish))
                .await
                .map_err(|error| {
                    Status::internal(format!("cluster snapshot publish task failed: {error}"))
                })?
                .map_err(|error| Status::failed_precondition(error.to_string()))?;
        }
        if let Some(store) = cut_store {
            let cut = snapshot
                .consistent_cut
                .clone()
                .ok_or_else(|| Status::internal("live cluster snapshot omitted cut evidence"))?;
            tokio::task::spawn_blocking(move || store.publish(&cut))
                .await
                .map_err(|error| {
                    Status::internal(format!("consistent-cut publish task failed: {error}"))
                })?
                .map_err(|error| Status::failed_precondition(error.to_string()))?;
        }
        Ok(Response::new(ClusterNetworkSnapshotResponse {
            network_id: snapshot.network_id,
            schema_version: snapshot.schema_version,
            cut_tick: snapshot.cut_tag.tick,
            cut_microstep: snapshot.cut_tag.microstep,
            cluster_digest: snapshot.cluster_digest.to_string(),
            shards: snapshot
                .shards
                .into_iter()
                .map(|shard| ClusterShardSnapshot {
                    node_id: shard.node_id,
                    layers: shard.layers,
                    snapshot_json: shard.snapshot_json,
                    step: shard.step,
                    sim_time_ms_bits: shard.sim_time_ms_bits,
                    state_digest: shard.state_digest.to_string(),
                    channel_state_json: shard.channel_state_json,
                    channel_state_digest: shard.channel_state_digest.to_string(),
                    authoritative_state_json: shard.authoritative_state_json,
                    authoritative_state_digest: shard
                        .authoritative_state_digest
                        .map(|digest| digest.to_string())
                        .unwrap_or_default(),
                })
                .collect(),
            consistent_cut_json: snapshot
                .consistent_cut
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| Status::internal(error.to_string()))?
                .unwrap_or_default(),
        }))
    }

    async fn get_network_activity(
        &self,
        request: Request<NetworkActivityRequest>,
    ) -> Result<Response<NetworkActivityResponse>, Status> {
        let req = request.into_inner();
        let (net_arc, ingress, provisional) = {
            let state = self.state.read().await;
            (
                state.networks.get(&req.network_id).cloned(),
                state
                    .sensory_ingress_mailboxes
                    .get(&req.network_id)
                    .cloned(),
                state.provisional_networks.contains(&req.network_id),
            )
        };

        let Some(net_arc) = net_arc else {
            return Err(Status::not_found("network not hosted on this node"));
        };

        // Read the projection the network worker published after its latest
        // step; a step can hold the Runner lock for seconds and this read
        // must not wait for it. The read also keeps per-step publication on.
        let published = ingress.as_ref().and_then(|ingress| {
            let mut ingress = lock_external_sensory_ingress(ingress);
            ingress.activity_demand_until =
                Some(std::time::Instant::now() + ACTIVITY_DEMAND_WINDOW);
            ingress
                .activity
                .as_ref()
                .map(|(projection, _)| Arc::clone(projection))
        });
        let projection = match published {
            Some(projection) => projection,
            // Nothing is published until the worker's first step completes;
            // start-up callers wait for it within a short bound.
            None => match tokio::time::timeout(ACTIVITY_FIRST_READ_WAIT, net_arc.read()).await {
                Ok(net) => Arc::new(NetworkActivityProjection::capture(&net)),
                Err(_) => {
                    return Err(Status::unavailable(
                        "network remained busy; retry activity later",
                    ));
                }
            },
        };

        // Encoding runs off the async workers.
        let network_id = req.network_id;
        let response = tokio::task::spawn_blocking(move || {
            let mut projection = Arc::unwrap_or_clone(projection);
            if provisional {
                projection.mask_provisional_copy();
            }
            projection.into_response(network_id)
        })
        .await
        .map_err(|error| Status::internal(format!("activity task failed: {error}")))?;
        Ok(Response::new(response))
    }
}

/// Runner sample from its wire form (display clients).
pub fn neuromod_sample_from_proto(
    n: &NeuromodState,
) -> crate::aarnn::neuromodulation::NeuromodSample {
    crate::aarnn::neuromodulation::NeuromodSample {
        t_ms: n.t_ms,
        depth: n.depth as usize,
        dopamine: n.dopamine,
        serotonin: n.serotonin,
        noradrenaline: n.noradrenaline,
        acetylcholine: n.acetylcholine,
        stimuli: n.stimuli,
        synapse_drive: n.synapse_drive,
        synapse_energy: n.synapse_energy,
        synapse_stimuli: n.synapse_stimuli,
        efficacy: n.efficacy,
        release_factor: n.release_factor,
        drives: crate::aarnn::neuromodulation::ModulatorDrives {
            reward: n.drive_reward,
            food: n.drive_food,
            light: n.drive_light,
            heat: n.drive_heat,
            noxious: n.drive_noxious,
            energy: n.drive_energy,
            activity: n.drive_activity,
            novelty: n.drive_novelty,
            cells: crate::aarnn::neuromodulation::ModulatorLevels::zero(),
        },
        rates_hz: [0.0; 11],
    }
}

/// Wire form of a runner's neuromodulator telemetry sample.
fn neuromod_state_proto(s: &crate::aarnn::neuromodulation::NeuromodSample) -> NeuromodState {
    NeuromodState {
        t_ms: s.t_ms,
        depth: s.depth.min(u32::MAX as usize) as u32,
        dopamine: s.dopamine,
        serotonin: s.serotonin,
        noradrenaline: s.noradrenaline,
        acetylcholine: s.acetylcholine,
        stimuli: s.stimuli,
        synapse_drive: s.synapse_drive,
        synapse_energy: s.synapse_energy,
        synapse_stimuli: s.synapse_stimuli,
        efficacy: s.efficacy,
        release_factor: s.release_factor,
        drive_reward: s.drives.reward,
        drive_food: s.drives.food,
        drive_light: s.drives.light,
        drive_heat: s.drives.heat,
        drive_noxious: s.drives.noxious,
        drive_energy: s.drives.energy,
        drive_activity: s.drives.activity,
        drive_novelty: s.drives.novelty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const GIB: u64 = 1 << 30;

    /// New single-target placements are spread: each network already
    /// projected onto a node divides that node's score, so equal nodes take
    /// turns instead of one node taking every network (the old harness put
    /// all three networks on sm01).
    #[test]
    fn new_single_target_networks_are_spread_over_equal_nodes() {
        let candidates = vec![("a".to_string(), 10.0f32), ("b".to_string(), 10.0f32)];
        let mut projected = HashMap::new();
        projected.insert("a".to_string(), 2usize);
        let balanced = balance_single_target_candidates(&candidates, &projected, &HashSet::new());
        assert!((balanced[0].1 - 10.0 / 3.0).abs() < 1e-5);
        assert!((balanced[1].1 - 10.0).abs() < 1e-5);

        // A network that already runs somewhere keeps the raw scores, so
        // affinity, not spreading, decides and it does not move.
        let affinity: HashSet<String> = std::iter::once("a".to_string()).collect();
        assert_eq!(
            balance_single_target_candidates(&candidates, &projected, &affinity),
            candidates
        );
    }

    /// A network pool runs the step on its own threads; without one the step
    /// runs where it is called.
    #[cfg(feature = "parallel")]
    #[test]
    fn network_pool_runs_the_step_on_its_own_threads() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .thread_name(|index| format!("nm-test-{index}"))
            .build()
            .unwrap();
        let inside = in_network_pool(Some(&pool), || {
            (
                rayon::current_num_threads(),
                std::thread::current().name().map(str::to_owned),
            )
        });
        assert_eq!(inside.0, 2);
        assert!(inside.1.unwrap_or_default().starts_with("nm-test-"));
        let caller = std::thread::current().id();
        assert_eq!(
            in_network_pool(None, || std::thread::current().id()),
            caller
        );
    }

    #[test]
    fn network_thread_count_takes_a_default_and_per_network_entries() {
        assert_eq!(network_thread_count("", "a"), None);
        assert_eq!(network_thread_count("4", "a"), Some(4));
        assert_eq!(network_thread_count("a=1,4", "a"), Some(1));
        assert_eq!(network_thread_count("a=1,4", "b"), Some(4));
        assert_eq!(network_thread_count("a=1", "b"), None);
        assert_eq!(network_thread_count("a=0,3", "a"), None);
    }

    /// The policy's load signal is the mean step compute between ticks; a
    /// counter that goes back (reload) restarts the window.
    #[test]
    fn compute_window_is_the_mean_between_ticks() {
        let mut window = ComputeWindow::default();
        window.update(100, 1_000.0);
        assert_eq!(window.mean_ms, None);
        window.update(200, 3_000.0);
        assert_eq!(window.mean_ms, Some(20.0));
        // No new step: the last mean stands.
        window.update(200, 3_000.0);
        assert_eq!(window.mean_ms, Some(20.0));
        window.update(10, 50.0);
        assert_eq!(window.mean_ms, None);
        window.update(60, 550.0);
        assert_eq!(window.mean_ms, Some(10.0));
    }

    /// Placement waits for the quorum only while it is short and the wait
    /// has not run out; the default quorum of one never waits.
    #[test]
    fn placement_quorum_waits_only_while_short_and_in_time() {
        let wait = Duration::from_secs(60);
        assert_eq!(
            quorum_wait_remaining(1, 4, wait, Duration::from_secs(10)),
            Some(Duration::from_secs(50))
        );
        assert_eq!(quorum_wait_remaining(4, 4, wait, Duration::ZERO), None);
        assert_eq!(
            quorum_wait_remaining(1, 4, wait, Duration::from_secs(61)),
            None
        );
        assert_eq!(quorum_wait_remaining(1, 1, wait, Duration::ZERO), None);
    }

    /// The orchestrator's depth hold binds only the listed networks and
    /// lapses after the TTL, so a dead orchestrator cannot pin depth.
    #[test]
    fn depth_hold_binds_listed_networks_until_it_lapses() {
        assert!(!depth_hold_active(None, "a", false));
        let listed = DepthHold {
            networks: std::iter::once("a".to_string()).collect(),
            all: false,
            permitted: HashSet::new(),
            at: std::time::Instant::now(),
        };
        assert!(depth_hold_active(Some(&listed), "a", false));
        assert!(!depth_hold_active(Some(&listed), "b", false));
        if let Some(at) =
            std::time::Instant::now().checked_sub(AARNN_DEPTH_HOLD_TTL + Duration::from_secs(1))
        {
            let lapsed = DepthHold { at, ..listed };
            assert!(!depth_hold_active(Some(&lapsed), "a", false));
            // A lapsed lease falls back to the worker's default.
            assert!(depth_hold_active(Some(&lapsed), "a", true));
        }
    }

    /// With the policy acting, every network is held from the first step
    /// (worker default) and after each heartbeat (hold all), except the
    /// networks the policy permitted.
    #[test]
    fn policy_holds_every_network_unless_permitted() {
        assert!(depth_hold_active(None, "any", true));
        let all = DepthHold {
            networks: HashSet::new(),
            all: true,
            permitted: std::iter::once("p".to_string()).collect(),
            at: std::time::Instant::now(),
        };
        assert!(depth_hold_active(Some(&all), "any", false));
        assert!(!depth_hold_active(Some(&all), "p", true));
    }

    #[tokio::test]
    async fn a_copy_is_left_over_only_once_the_assigned_node_runs_it() {
        let node = DistributedNode::new("orch".to_string(), true);
        let mut state = node.state.write().await;
        let mut status = NetworkStatus {
            network_id: "n".to_string(),
            num_layers: 1,
            ..Default::default()
        };
        status.distribution.insert(
            "a".to_string(),
            LayerRange {
                layers: vec![0],
                layer_neuron_counts: HashMap::new(),
                backup_layers: Vec::new(),
            },
        );
        state.network_registry.insert("n".to_string(), status);
        state.nodes.insert(
            "a".to_string(),
            NodeStatus {
                node_id: "a".to_string(),
                ..Default::default()
            },
        );
        let reported: HashSet<String> = std::iter::once("n".to_string()).collect();
        // The assigned node does not run it yet: keep the copy on b.
        assert!(leftover_network_copies(&state, "b", &reported).is_empty());
        state.nodes.get_mut("a").unwrap().active_networks = vec!["n".to_string()];
        assert_eq!(leftover_network_copies(&state, "b", &reported), vec!["n"]);
        // The assigned node itself never unloads it.
        assert!(leftover_network_copies(&state, "a", &reported).is_empty());
    }

    #[test]
    fn a_handoff_gets_a_longer_snapshot_deadline() {
        assert_eq!(snapshot_open_timeout(false), Duration::from_secs(2));
        assert!(snapshot_open_timeout(true) >= Duration::from_secs(30));
    }

    #[test]
    fn placement_freezes_while_the_freeze_file_exists() {
        let path = std::env::temp_dir().join(format!("nm-freeze-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(!placement_frozen_by(None));
        assert!(!placement_frozen_by(Some(std::ffi::OsStr::new(""))));
        assert!(!placement_frozen_by(Some(path.as_os_str())));
        std::fs::write(&path, b"").unwrap();
        assert!(placement_frozen_by(Some(path.as_os_str())));
        std::fs::remove_file(&path).unwrap();
        assert!(!placement_frozen_by(Some(path.as_os_str())));
    }

    /// The probe stimulus is a pure function of (seed, step, index): the
    /// same every run, different per step and per seed, near the rate.
    #[test]
    fn probe_stimulus_is_deterministic_per_step() {
        let a = probe_stimulus_bits(7, 200, 41, 4096);
        assert_eq!(a, probe_stimulus_bits(7, 200, 41, 4096));
        assert_ne!(a, probe_stimulus_bits(7, 200, 42, 4096));
        assert_ne!(a, probe_stimulus_bits(8, 200, 41, 4096));
        let rate = a.iter().filter(|&&bit| bit != 0).count() as f64 / a.len() as f64;
        assert!((rate - 0.2).abs() < 0.03, "{rate}");
        assert!(
            probe_stimulus_bits(7, 0, 41, 64)
                .iter()
                .all(|&bit| bit == 0)
        );
    }

    /// The spike digest depends on which neurons spiked and with what sign,
    /// not on the silent ones.
    #[test]
    fn spike_digest_tracks_active_neurons_only() {
        let base = spike_digest(0, [0i8, 1, 0, -1].into_iter().enumerate());
        assert_eq!(
            base,
            spike_digest(0, [0i8, 1, 0, -1, 0, 0].into_iter().enumerate())
        );
        assert_ne!(
            base,
            spike_digest(0, [1i8, 0, 0, -1].into_iter().enumerate())
        );
        assert_ne!(
            base,
            spike_digest(0, [0i8, 1, 0, 1].into_iter().enumerate())
        );
        assert_ne!(
            base,
            spike_digest(1, [0i8, 1, 0, -1].into_iter().enumerate())
        );
    }

    /// A 12 GiB pod on a 128 GiB host is OOM-killed at 12 GiB: placement,
    /// pressure and capacity must see the budget, not the host.
    #[test]
    fn capped_node_reports_its_cgroup_budget_not_host_ram() {
        let capped = Resources {
            total_ram: 128 * GIB,
            available_ram: 100 * GIB,
            memory_limit_bytes: 12 * GIB,
            memory_headroom_bytes: 2 * GIB,
            ..Default::default()
        };
        assert_eq!(node_usable_memory(&capped), (12 * GIB, 2 * GIB));
        let pressure = resource_memory_pressure(&capped);
        assert!((pressure - 10.0 / 12.0).abs() < 1e-4, "{pressure}");

        // Host telemetry (Tracey) only raises pressure further.
        let busy_host = Resources {
            telemetry_source: "tracey".into(),
            telemetry_mem_used_pct: 95.0,
            ..capped.clone()
        };
        assert!((resource_memory_pressure(&busy_host) - 0.95).abs() < 1e-4);

        // A full budget is a real zero, not a missing reading.
        let full = Resources {
            memory_headroom_bytes: 0,
            ..capped
        };
        assert_eq!(node_usable_memory(&full), (12 * GIB, 0));
        assert_eq!(resource_memory_pressure(&full), 1.0);
    }

    /// Uncapped nodes (limit = host total) and old nodes that report no limit
    /// keep the host figures they always had.
    #[test]
    fn uncapped_or_legacy_node_keeps_host_memory() {
        let uncapped = Resources {
            total_ram: 64 * GIB,
            available_ram: 48 * GIB,
            memory_limit_bytes: 64 * GIB,
            memory_headroom_bytes: 47 * GIB,
            ..Default::default()
        };
        assert_eq!(node_usable_memory(&uncapped), (64 * GIB, 48 * GIB));
        assert!((resource_memory_pressure(&uncapped) - 0.25).abs() < 1e-4);

        let legacy = Resources {
            total_ram: 64 * GIB,
            available_ram: 80 * GIB,
            ..Default::default()
        };
        assert_eq!(node_usable_memory(&legacy), (64 * GIB, 64 * GIB));
        assert_eq!(cgroup_memory_budget(0, 0, 64 * GIB), None);
        assert_eq!(
            cgroup_memory_budget(8 * GIB, 9 * GIB, 0),
            Some((8 * GIB, 8 * GIB))
        );
    }

    #[test]
    fn sparse_display_history_retains_intermittent_spikes_without_extending_biological_delay() {
        let mut history = DisplayActivityHistory::default();
        for step in 1..=140 {
            let sensory = DisplayActivityFrame {
                step,
                spikes: if step % 10 == 0 {
                    vec![(3, 1)]
                } else {
                    Vec::new()
                },
            };
            let output = DisplayActivityFrame {
                step,
                spikes: if step % 17 == 0 {
                    vec![(1, 1)]
                } else {
                    Vec::new()
                },
            };
            history.record(sensory, output);
        }
        assert_eq!(history.sensory.len(), DISPLAY_ACTIVITY_HISTORY_STEPS);
        assert_eq!(history.output.len(), DISPLAY_ACTIVITY_HISTORY_STEPS);
        assert_eq!(history.sensory.front().unwrap().step, 140);
        assert_eq!(history.sensory.back().unwrap().step, 13);
        assert_eq!(
            history
                .sensory
                .iter()
                .find(|frame| frame.step == 130)
                .unwrap()
                .spikes,
            vec![(3, 1)]
        );
        assert_eq!(
            history
                .output
                .iter()
                .find(|frame| frame.step == 136)
                .unwrap()
                .spikes,
            vec![(1, 1)]
        );
        let encoded = history.sensory.front().unwrap().clone().into_proto(140_000);
        assert_eq!(encoded.indices, vec![3]);
        assert_eq!(
            crate::aer::decode_events(&encoded.aer_payload).unwrap()[0].addr,
            3
        );

        // A reset or imported step discontinuity starts a new presentation trace.
        history.record(
            DisplayActivityFrame {
                step: 7,
                spikes: vec![(2, 1)],
            },
            DisplayActivityFrame {
                step: 7,
                spikes: Vec::new(),
            },
        );
        assert_eq!(history.sensory.len(), 1);
        assert_eq!(history.sensory.front().unwrap().step, 7);
    }

    #[test]
    fn a_pending_checkpoint_load_is_reused_until_the_worker_handles_it() {
        let command = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "shared".to_owned(),
            config_json: br#"{"net":{}}"#.to_vec(),
            layers: vec![0, 1],
            redundant_layers: vec![1],
            desired_aarnn_depth: 3,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        let pending = HashMap::from([("worker-a".to_owned(), vec![command.into()])]);
        let fingerprint = |payload: &[u8]| {
            network_load_command_fingerprint(payload, &[0, 1], &[1], 3, "aarnn", "aarnn")
        };

        assert!(pending_load_command_matches(
            &pending,
            "worker-a",
            "shared",
            fingerprint(br#"{"net":{}}"#),
        ));
        assert!(!pending_load_command_matches(
            &pending,
            "worker-a",
            "shared",
            fingerprint(br#"{"net":{"changed":true}}"#),
        ));
        assert!(!pending_load_command_matches(
            &pending,
            "worker-b",
            "shared",
            fingerprint(br#"{"net":{}}"#),
        ));
    }

    #[test]
    fn a_queued_load_caches_the_fingerprint_of_its_exact_command() {
        let command = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "shared".to_owned(),
            config_json: b"checkpoint".to_vec(),
            layers: vec![0, 2],
            redundant_layers: vec![2],
            desired_aarnn_depth: 4,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        let expected =
            network_load_command_fingerprint(b"checkpoint", &[0, 2], &[2], 4, "lif", "stdp");
        assert_eq!(
            PendingCommand::from(command.clone()).load_fingerprint(),
            Some(expected)
        );
        let stop = NetworkCommand {
            r#type: proto::network_command::CommandType::Stop as i32,
            ..command
        };
        assert_eq!(PendingCommand::from(stop).load_fingerprint(), None);
    }

    #[test]
    fn a_large_load_goes_by_reference_and_an_inline_resend_backs_off() {
        let payload = vec![b'x'; crate::load_payload::LOAD_PAYLOAD_INLINE_MAX_BYTES + 1];
        let command = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "shared".to_owned(),
            config_json: payload.clone(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        let mut pending = PendingCommand::from(command.clone());
        let fingerprint = pending.load_fingerprint().expect("load fingerprint");
        let now = std::time::Instant::now();

        let reference = pending_load_delivery(&pending, true, now).expect("by reference");
        assert!(reference.config_json.is_empty());
        assert_eq!(reference.payload_bytes, payload.len() as u64);
        assert_eq!(reference.load_fingerprint, fingerprint);

        // A worker that cannot fetch gets the payload inline, then not again
        // until the back-off has passed.
        let inline = pending_load_delivery(&pending, false, now).expect("inline");
        assert_eq!(inline.config_json, payload);
        pending.last_inline_delivery = Some(now);
        assert!(
            pending_load_delivery(&pending, false, now + std::time::Duration::from_secs(1))
                .is_none()
        );
        assert!(pending_load_delivery(&pending, false, now + LOAD_INLINE_RESEND_AFTER).is_some());

        // Small payloads keep the inline path for every worker.
        let small = PendingCommand::from(NetworkCommand {
            config_json: b"{}".to_vec(),
            ..command
        });
        assert_eq!(
            pending_load_delivery(&small, true, now)
                .expect("inline")
                .config_json,
            b"{}".to_vec()
        );
    }

    #[test]
    fn load_fingerprint_changes_with_checkpoint_or_command_settings() {
        let base =
            network_load_command_fingerprint(b"checkpoint-a", &[0, 1], &[1], 3, "aarnn", "aarnn");
        assert_eq!(
            base,
            network_load_command_fingerprint(b"checkpoint-a", &[0, 1], &[1], 3, "aarnn", "aarnn",)
        );
        assert_ne!(
            base,
            network_load_command_fingerprint(b"checkpoint-b", &[0, 1], &[1], 3, "aarnn", "aarnn",)
        );
        assert_ne!(
            base,
            network_load_command_fingerprint(b"checkpoint-a", &[0, 2], &[1], 3, "aarnn", "aarnn",)
        );
        assert_ne!(
            base,
            network_load_command_fingerprint(b"checkpoint-a", &[0, 1], &[1], 4, "aarnn", "aarnn",)
        );
        assert_ne!(
            base,
            network_load_command_fingerprint(b"checkpoint-a", &[0, 1], &[1], 3, "lif", "aarnn",)
        );
        assert_ne!(
            base,
            network_load_command_fingerprint(b"checkpoint-a", &[0, 1], &[1], 3, "aarnn", "stdp",)
        );
    }

    #[test]
    fn held_payload_fingerprint_matches_the_command_fingerprint() {
        let held = HeldNetworkPayload::new("checkpoint-a".to_owned());
        for (layers, redundant, depth, model, rule) in [
            (&[0u32, 1][..], &[1u32][..], 3, "aarnn", "aarnn"),
            (&[0, 2][..], &[][..], 4, "lif", "stdp"),
        ] {
            assert_eq!(
                held.load_command_fingerprint(layers, redundant, depth, model, rule),
                network_load_command_fingerprint(
                    b"checkpoint-a",
                    layers,
                    redundant,
                    depth,
                    model,
                    rule
                )
            );
        }
    }

    #[test]
    fn held_payload_deployment_matches_the_payload_decoder() {
        let (mut cfg, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        cfg.deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        let combined_snapshot =
            snapshot_with_network_config(&snapshot_json, &cfg).expect("combined snapshot");
        let config_json = serde_json::to_string(&cfg).expect("config json");
        for payload in [
            snapshot_json,
            combined_snapshot,
            config_json,
            String::new(),
            "not json".to_owned(),
        ] {
            let held = HeldNetworkPayload::new(payload.clone());
            let expected = network_deployment_from_payload(&payload);
            assert_eq!(held.deployment(), expected);
            assert_eq!(held.deployment(), expected, "the cached answer is stable");
        }
    }

    #[tokio::test]
    async fn system_status_reads_the_held_checkpoint_deployment_once() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let (mut cfg, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        cfg.deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        let combined_snapshot =
            snapshot_with_network_config(&snapshot_json, &cfg).expect("combined snapshot");
        let registered_config =
            serde_json::to_string(&NetworkConfig::default()).expect("config json");
        {
            let mut state = node.state.write().await;
            for network_id in ["held", "blank"] {
                state.network_registry.insert(
                    network_id.to_owned(),
                    NetworkStatus {
                        network_id: network_id.to_owned(),
                        config_json: registered_config.clone(),
                        ..Default::default()
                    },
                );
            }
            state
                .network_snapshots
                .insert("held".to_owned(), combined_snapshot.clone());
            // A blank held payload is ignored in favour of the config.
            state
                .network_snapshots
                .insert("blank".to_owned(), "  ".to_owned());
        }

        let modes = |payload: &str| {
            network_deployment_from_payload(payload)
                .unwrap_or_default()
                .modes
                .iter()
                .map(|mode| mode.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        for _ in 0..2 {
            let status = node
                .get_system_status(Request::new(StatusRequest {}))
                .await
                .expect("status")
                .into_inner();
            let network = |network_id: &str| {
                status
                    .networks
                    .iter()
                    .find(|network| network.network_id == network_id)
                    .expect("network listed")
                    .clone()
            };
            assert_eq!(network("held").deployment_modes, modes(&combined_snapshot));
            assert!(
                network("held")
                    .deployment_modes
                    .contains(&"combined".to_owned())
            );
            assert_eq!(network("blank").deployment_modes, modes(&registered_config));
        }
        let state = node.state.read().await;
        let held = state.network_snapshots.held("held").expect("held payload");
        assert!(
            held.deployment.get().is_some() && held.metadata.get().is_some(),
            "the checkpoint was parsed once and its projection kept"
        );
    }

    /// A single-target network still being built keeps its node for the load
    /// grace, and is free to go anywhere once the grace passes or the node
    /// leaves.
    #[test]
    fn a_loading_single_target_network_keeps_its_node() {
        let now = std::time::Instant::now();
        let grace = Duration::from_secs(600);
        let nodes: HashMap<String, f32> = [("w1".to_string(), 1.0), ("w2".to_string(), 2.0)].into();
        let recent = ("w1".to_string(), now - Duration::from_secs(300));
        assert_eq!(
            single_target_loading_node(Some("w1"), Some(&recent), &nodes, now, grace),
            vec![("w1".to_string(), 1.0)]
        );
        let old = ("w1".to_string(), now - Duration::from_secs(700));
        assert!(single_target_loading_node(Some("w1"), Some(&old), &nodes, now, grace).is_empty());
        let gone: HashMap<String, f32> = [("w2".to_string(), 2.0)].into();
        assert!(
            single_target_loading_node(Some("w1"), Some(&recent), &gone, now, grace).is_empty()
        );
        assert!(single_target_loading_node(None, None, &nodes, now, grace).is_empty());
    }

    /// A deployment written into a held snapshot (as the orchestrator does
    /// for one its startup spec sets) is the one placement reads back, and
    /// eight such single-target networks placed in one pass spread evenly
    /// over two equal nodes.
    #[tokio::test]
    async fn a_spec_deployment_in_the_snapshot_places_networks_whole_and_spread() {
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let individual = DeploymentConfig {
            modes: vec![crate::deployment::ExecutionMode::Individual],
            ..DeploymentConfig::default()
        };
        let patched =
            payload_with_updated_deployment(&snapshot_json, &individual).expect("patched");
        let read = network_deployment_from_payload(&patched).expect("deployment");
        assert!(!should_shard_across_nodes(&read));

        let node = DistributedNode::new("orch".to_string(), true);
        {
            let mut state = node.state.write().await;
            for node_id in ["node-a", "node-b"] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        ..Default::default()
                    },
                );
            }
            for index in 0..8 {
                let net_id = format!("net-{index}");
                state.network_registry.insert(
                    net_id.clone(),
                    NetworkStatus {
                        network_id: net_id.clone(),
                        num_layers: 1,
                        ..Default::default()
                    },
                );
                state.network_snapshots.insert(net_id, patched.clone());
            }
        }
        node.rebalance_networks().await;
        let state = node.state.read().await;
        let mut per_node: HashMap<String, usize> = HashMap::new();
        for status in state.network_registry.values() {
            assert_eq!(
                status.distribution.len(),
                1,
                "{} placed whole",
                status.network_id
            );
            for node_id in status.distribution.keys() {
                *per_node.entry(node_id.clone()).or_default() += 1;
            }
        }
        assert_eq!(per_node.get("node-a"), Some(&4));
        assert_eq!(per_node.get("node-b"), Some(&4));
    }

    /// A network the policy moved is loaded whole on its new node, also
    /// when its configuration sets no deployment mode (which otherwise means
    /// "may shard", where the published assignment kept it on the old node).
    #[tokio::test]
    async fn a_moved_network_is_loaded_on_its_new_node() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        {
            let mut state = node.state.write().await;
            for node_id in ["node-a", "node-b"] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        active_networks: if node_id == "node-a" {
                            vec!["moved".to_string()]
                        } else {
                            Vec::new()
                        },
                        ..Default::default()
                    },
                );
            }
            let mut status = NetworkStatus {
                network_id: "moved".to_string(),
                num_layers: 1,
                ..Default::default()
            };
            status.distribution.insert(
                "node-a".to_string(),
                LayerRange {
                    layers: vec![0],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: Vec::new(),
                },
            );
            state.network_registry.insert("moved".to_string(), status);
            state
                .network_snapshots
                .insert("moved".to_string(), snapshot_json.clone());
            state
                .capacity
                .placement_override
                .insert("moved".to_string(), "node-b".to_string());
        }
        node.rebalance_networks().await;
        let state = node.state.read().await;
        let distribution = &state.network_registry["moved"].distribution;
        assert_eq!(
            distribution.keys().cloned().collect::<Vec<_>>(),
            vec!["node-b".to_string()]
        );
        assert!(
            state
                .pending_commands
                .get("node-b")
                .into_iter()
                .flatten()
                .any(|command| command.network_id == "moved"
                    && command.r#type == proto::network_command::CommandType::LoadNetwork as i32),
            "the new node is told to load the network"
        );
    }

    #[tokio::test]
    async fn placement_shares_the_held_checkpoint_and_fingerprints_it_as_workers_do() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        {
            let mut state = node.state.write().await;
            for node_id in ["node-a", "node-b", "node-c"] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        ..Default::default()
                    },
                );
            }
            state.network_registry.insert(
                "shared".to_string(),
                NetworkStatus {
                    network_id: "shared".to_string(),
                    num_layers: 1,
                    ..Default::default()
                },
            );
            state
                .network_snapshots
                .insert("shared".to_string(), snapshot_json.clone());
        }
        let held = node
            .state
            .read()
            .await
            .network_snapshots
            .shared("shared")
            .expect("held checkpoint");

        node.rebalance_networks().await;
        node.rebalance_networks().await;

        let state = node.state.read().await;
        assert!(
            Arc::ptr_eq(
                &held,
                &state
                    .network_snapshots
                    .shared("shared")
                    .expect("still held")
            ),
            "placement keeps using the held checkpoint instead of copying it"
        );
        assert!(held.load_command_seed.get().is_some());
        let expected = state
            .network_expected_load_fingerprints
            .get("shared")
            .expect("expected loads recorded");
        assert!(!expected.is_empty());
        for (node_id, fingerprint) in expected {
            let command = state
                .pending_commands
                .get(node_id)
                .into_iter()
                .flatten()
                .find(|command| {
                    command.network_id == "shared"
                        && command.r#type == proto::network_command::CommandType::LoadNetwork as i32
                })
                .expect("load command queued");
            assert_eq!(command.config_json, snapshot_json.as_bytes());
            // The worker fingerprints the command it receives; the
            // scheduler's cached fingerprint must agree with it.
            assert_eq!(
                *fingerprint,
                network_load_command_fingerprint(
                    &command.config_json,
                    &command.layers,
                    &command.redundant_layers,
                    command.desired_aarnn_depth,
                    &command.neuron_model,
                    &command.learning_rule,
                )
            );
        }
    }

    #[test]
    fn production_cutover_requires_a_durable_cluster_snapshot_catalogue() {
        assert!(validate_cluster_snapshot_root(Some("/var/lib/aarnn/cuts")).is_ok());
        assert!(
            validate_cluster_snapshot_root(None)
                .expect_err("production needs a snapshot catalogue")
                .contains("NM_CLUSTER_SNAPSHOT_ROOT")
        );
        assert!(
            validate_cluster_snapshot_root(Some("  "))
                .expect_err("an empty snapshot root is invalid")
                .contains("must not be empty")
        );
    }

    #[tokio::test]
    async fn rejoin_refreshes_a_stale_heartbeat_before_rebalancing() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let stale = std::time::Instant::now()
            .checked_sub(PEER_STALE_AFTER + Duration::from_secs(1))
            .expect("stale timestamp");
        node.state
            .write()
            .await
            .last_heartbeat
            .insert("native-qc04".to_string(), stale);

        node.join(Request::new(JoinRequest {
            node_id: "native-qc04".to_string(),
            address: "127.0.0.1:65534".to_string(),
            resources: None,
            network_resources: HashMap::new(),
            stable_executors: Vec::new(),
            stable_executor_capabilities: Vec::new(),
        }))
        .await
        .expect("rejoin succeeds");

        let state = node.state.read().await;
        assert!(state.nodes.contains_key("native-qc04"));
        assert!(
            state
                .last_heartbeat
                .get("native-qc04")
                .is_some_and(|seen| seen.elapsed() < PEER_STALE_AFTER)
        );
    }

    #[tokio::test]
    async fn unknown_worker_heartbeat_requires_rejoin() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let err = node
            .heartbeat(Request::new(HeartbeatRequest {
                node_id: "pruned-worker".to_string(),
                resources: None,
                network_resources: HashMap::new(),
                stable_executors: Vec::new(),
                stable_executor_capabilities: Vec::new(),
                command_results: Vec::new(),
                load_payload_fetch: false,
            }))
            .await
            .expect_err("an unknown worker must rejoin");

        assert_eq!(err.code(), tonic::Code::NotFound);
        assert!(
            !node
                .state
                .read()
                .await
                .last_heartbeat
                .contains_key("pruned-worker")
        );
    }

    #[tokio::test]
    async fn heartbeat_response_does_not_wait_for_an_active_rebalance() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        {
            let mut state = node.state.write().await;
            state.nodes.insert(
                "worker-a".to_owned(),
                NodeStatus {
                    node_id: "worker-a".to_owned(),
                    address: "127.0.0.1:65534".to_owned(),
                    ..Default::default()
                },
            );
            state
                .last_heartbeat
                .insert("worker-a".to_owned(), std::time::Instant::now());
        }

        // A new network observation requests placement work. Hold the
        // rebalance gate to model a planner pass already running; the worker
        // still needs its acknowledgement within the heartbeat RPC budget.
        let _rebalance_guard = node.rebalance_gate.clone().lock_owned().await;
        let request = HeartbeatRequest {
            node_id: "worker-a".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "new-network".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            load_payload_fetch: false,
            ..Default::default()
        };

        let response = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            node.heartbeat(Request::new(request)),
        )
        .await
        .expect("heartbeat must not wait for placement work")
        .expect("registered worker heartbeat succeeds")
        .into_inner();
        assert!(response.acknowledged);
    }

    /// The worker's join request as sent by a restarted worker: it reports
    /// the network it preloaded from its own startup config, with no
    /// orchestrator load applied yet.
    fn restarted_worker_join(node_id: &str, network_id: &str) -> JoinRequest {
        JoinRequest {
            node_id: node_id.to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                network_id.to_owned(),
                NetworkResources {
                    num_neurons: 215,
                    layer_neuron_counts: HashMap::from([(0, 70), (1, 70), (2, 75)]),
                    avg_step_time_ms: 2.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: Vec::new(),
            stable_executor_capabilities: Vec::new(),
        }
    }

    // Production 1 Dec 2026: with the shared brain's 404 MB checkpoint held,
    // a placement pass took seconds and Join awaited one, so every Join
    // outlived the worker's 8 s RPC timeout. Five restarted workers retried
    // Join for hours and never received their LoadNetwork.
    #[tokio::test]
    async fn join_response_does_not_wait_for_an_active_rebalance() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        // A planner pass is already running (or queued) on the gate.
        let rebalance_guard = node.rebalance_gate.clone().lock_owned().await;
        let response = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            node.join(Request::new(restarted_worker_join("native-qc03", "shared"))),
        )
        .await
        .expect("join must not wait for placement work")
        .expect("join succeeds")
        .into_inner();
        assert!(response.success);
        drop(rebalance_guard);

        let state = node.state.read().await;
        assert!(state.nodes.contains_key("native-qc03"));
        assert!(state.peers.contains_key("native-qc03"));
        assert!(state.last_heartbeat.contains_key("native-qc03"));
    }

    // The join no longer places the worker inline, so the placement it
    // schedules must still queue the LoadNetwork that replaces the worker's
    // startup network, including for a restarted worker that the previous
    // distribution already lists.
    #[tokio::test]
    async fn join_schedules_the_load_for_a_restarted_worker() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        {
            let mut state = node.state.write().await;
            state.network_registry.insert(
                "shared".to_owned(),
                NetworkStatus {
                    network_id: "shared".to_owned(),
                    num_layers: 3,
                    config_json: serde_json::to_string(&config).expect("config json"),
                    neuron_model: "lif".to_owned(),
                    learning_rule: "stdp".to_owned(),
                    playing: true,
                    // Placement made before the worker restarted.
                    distribution: HashMap::from([(
                        "native-qc03".to_owned(),
                        LayerRange {
                            layers: vec![0, 1, 2],
                            ..Default::default()
                        },
                    )]),
                    ..Default::default()
                },
            );
        }

        node.join(Request::new(restarted_worker_join("native-qc03", "shared")))
            .await
            .expect("join succeeds");

        let queued = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let queued = node
                    .state
                    .read()
                    .await
                    .pending_commands
                    .get("native-qc03")
                    .into_iter()
                    .flatten()
                    .any(|command| {
                        command.r#type == proto::network_command::CommandType::LoadNetwork as i32
                            && command.network_id == "shared"
                            && !command.config_json.is_empty()
                    });
                if queued {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            queued.is_ok(),
            "the scheduled placement queues the restarted worker's LoadNetwork"
        );
    }

    // Production 1 Dec 2026: restarted workers that had not received their
    // LoadNetwork served the network they built from
    // /usr/share/aarnn-rust/config.json under the shared brain's id, claiming
    // every layer. /api/activity picked one as the output owner and reported
    // a 4-hour-old startup network with silent outputs as the shared brain.
    #[tokio::test]
    async fn preloaded_network_owns_no_stage_until_the_orchestrator_places_it() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("native-qc03".to_string(), false);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        config.io_channels_are_biological = false;
        config.output_source_layer = Some(1);
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            config.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let mut preload = ManagedNetwork::new(
            "shared".to_owned(),
            runner,
            config.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
            LIFParams::default(),
            STDPParams::default(),
        );
        // The node preload claims every execution layer.
        preload.assigned_layers = vec![0, 1, 2];
        node.state
            .write()
            .await
            .insert_provisional_network("shared".to_owned(), preload);

        let activity = |node: DistributedNode| async move {
            node.get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "shared".to_owned(),
            }))
            .await
            .expect("activity response")
            .into_inner()
        };
        let unplaced = activity(node.clone()).await;
        assert!(!unplaced.output_stage_assigned);
        assert!(!unplaced.sensory_stage_assigned);
        assert!(unplaced.output_history.is_empty());

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "shared".to_owned(),
            config_json: serde_json::to_string(&config)
                .expect("serialize config")
                .into_bytes(),
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        assert!(
            !node
                .state
                .read()
                .await
                .provisional_networks
                .contains("shared")
        );
        let placed = activity(node.clone()).await;
        assert!(placed.output_stage_assigned);
        assert!(placed.sensory_stage_assigned);
    }

    #[tokio::test]
    async fn legacy_load_command_retries_until_exact_worker_fingerprint_is_reported() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let command = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_owned(),
            config_json: br#"{"net":{"num_hidden_layers":1}}"#.to_vec(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 3,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        let expected_fingerprint = network_load_command_fingerprint(
            &command.config_json,
            &command.layers,
            &command.redundant_layers,
            command.desired_aarnn_depth,
            &command.neuron_model,
            &command.learning_rule,
        );
        {
            let mut state = node.state.write().await;
            state.nodes.insert(
                "worker-a".to_owned(),
                NodeStatus {
                    node_id: "worker-a".to_owned(),
                    address: "127.0.0.1:65534".to_owned(),
                    ..Default::default()
                },
            );
            state
                .last_heartbeat
                .insert("worker-a".to_owned(), std::time::Instant::now());
            state.network_registry.insert(
                "alpha".to_owned(),
                NetworkStatus {
                    network_id: "alpha".to_owned(),
                    num_layers: 1,
                    ..Default::default()
                },
            );
            state
                .pending_commands
                .insert("worker-a".to_owned(), vec![command.clone().into()]);
        }

        let heartbeat = |reported_fingerprint: Option<u64>| HeartbeatRequest {
            node_id: "worker-a".to_owned(),
            resources: Some(Resources::default()),
            network_resources: reported_fingerprint
                .map(|load_fingerprint| {
                    HashMap::from([(
                        "alpha".to_owned(),
                        NetworkResources {
                            num_neurons: 1,
                            layer_neuron_counts: HashMap::from([(0, 1)]),
                            avg_step_time_ms: 1.0,
                            load_fingerprint,
                            ..Default::default()
                        },
                    )])
                })
                .unwrap_or_default(),
            load_payload_fetch: false,
            ..Default::default()
        };

        // A delivered command stays queued across a missing resource report
        // and a stale load report. Only the exact applied assignment consumes
        // it, so reconnects cannot strand a worker at fingerprint zero.
        for request in [heartbeat(None), heartbeat(Some(expected_fingerprint ^ 1))] {
            let response = node
                .heartbeat(Request::new(request))
                .await
                .expect("worker heartbeat")
                .into_inner();
            assert_eq!(response.commands, vec![command.clone()]);
            assert_eq!(
                node.state
                    .read()
                    .await
                    .pending_commands
                    .get("worker-a")
                    .map(Vec::len),
                Some(1)
            );
        }

        let acknowledged = node
            .heartbeat(Request::new(heartbeat(Some(expected_fingerprint))))
            .await
            .expect("matching load heartbeat")
            .into_inner();
        assert!(acknowledged.commands.is_empty());
        assert!(
            node.state
                .read()
                .await
                .pending_commands
                .get("worker-a")
                .is_none_or(Vec::is_empty)
        );
    }

    #[tokio::test]
    async fn a_large_load_rides_the_heartbeat_by_reference_and_streams_in_frames() {
        use crate::load_payload::{LOAD_PAYLOAD_CHUNK_BYTES, LOAD_PAYLOAD_IDLE_TIMEOUT, assemble};
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let payload = (0..3 * LOAD_PAYLOAD_CHUNK_BYTES + 11)
            .map(|i| (i % 253) as u8)
            .collect::<Vec<_>>();
        let command = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_owned(),
            config_json: payload.clone(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 3,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        };
        {
            let mut state = node.state.write().await;
            for worker in ["worker-a", "worker-b"] {
                state.nodes.insert(
                    worker.to_owned(),
                    NodeStatus {
                        node_id: worker.to_owned(),
                        address: "127.0.0.1:65534".to_owned(),
                        ..Default::default()
                    },
                );
                state
                    .last_heartbeat
                    .insert(worker.to_owned(), std::time::Instant::now());
            }
            state.network_registry.insert(
                "alpha".to_owned(),
                NetworkStatus {
                    network_id: "alpha".to_owned(),
                    num_layers: 1,
                    ..Default::default()
                },
            );
            enqueue_pending_command(
                &mut state.pending_commands,
                "worker-a".to_owned(),
                command.clone(),
            );
        }
        let heartbeat = |load_fingerprint: Option<u64>| HeartbeatRequest {
            node_id: "worker-a".to_owned(),
            resources: Some(Resources::default()),
            network_resources: load_fingerprint
                .map(|load_fingerprint| {
                    HashMap::from([(
                        "alpha".to_owned(),
                        NetworkResources {
                            num_neurons: 1,
                            layer_neuron_counts: HashMap::from([(0, 1)]),
                            avg_step_time_ms: 1.0,
                            load_fingerprint,
                            ..Default::default()
                        },
                    )])
                })
                .unwrap_or_default(),
            load_payload_fetch: true,
            ..Default::default()
        };

        // The heartbeat names the payload instead of carrying it, and keeps
        // naming it until the worker reports the load applied.
        for _ in 0..2 {
            let response = node
                .heartbeat(Request::new(heartbeat(None)))
                .await
                .expect("worker heartbeat")
                .into_inner();
            assert!(prost::Message::encoded_len(&response) < 4096);
            assert_eq!(response.commands.len(), 1);
            let reference = &response.commands[0];
            assert!(reference.config_json.is_empty());
            assert_eq!(reference.payload_bytes, payload.len() as u64);
            assert_eq!(reference.layers, command.layers);
        }
        let reference = node
            .heartbeat(Request::new(heartbeat(None)))
            .await
            .expect("worker heartbeat")
            .into_inner()
            .commands
            .remove(0);
        let fetch = |node_id: &str, load_fingerprint: u64| {
            Request::new(LoadPayloadRequest {
                node_id: node_id.to_owned(),
                network_id: "alpha".to_owned(),
                load_fingerprint,
            })
        };

        let frames = node
            .fetch_load_payload(fetch("worker-a", reference.load_fingerprint))
            .await
            .expect("fetch accepted")
            .into_inner();
        let fetched = assemble(frames, reference.payload_bytes, LOAD_PAYLOAD_IDLE_TIMEOUT)
            .await
            .expect("payload streams");
        assert_eq!(fetched, payload);

        // A superseded assignment or another worker's queue is not served.
        for (worker, fingerprint) in [
            ("worker-a", reference.load_fingerprint ^ 1),
            ("worker-b", reference.load_fingerprint),
        ] {
            let refused = node
                .fetch_load_payload(fetch(worker, fingerprint))
                .await
                .expect_err("not served");
            assert_eq!(refused.code(), tonic::Code::NotFound);
        }

        let acknowledged = node
            .heartbeat(Request::new(heartbeat(Some(reference.load_fingerprint))))
            .await
            .expect("matching load heartbeat")
            .into_inner();
        assert!(acknowledged.commands.is_empty());
        assert!(
            node.state
                .read()
                .await
                .pending_commands
                .get("worker-a")
                .is_none_or(Vec::is_empty)
        );
    }

    #[tokio::test]
    async fn a_worker_skips_fetching_a_load_it_has_already_applied() {
        let worker = DistributedNode::new("worker-a".to_string(), false);
        worker
            .state
            .write()
            .await
            .network_load_fingerprints
            .insert("alpha".to_owned(), 77);
        let reference = NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_owned(),
            config_json: Vec::new(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 3,
            neuron_model: String::new(),
            learning_rule: String::new(),
            payload_bytes: 1 << 30,
            load_fingerprint: 77,
        };
        // No client is needed: the applied fingerprint short-circuits.
        assert!(
            worker
                .resolve_load_by_reference(None, reference.clone())
                .await
                .is_none()
        );
        // A different assignment with no connection is dropped, not applied
        // as an empty configuration.
        assert!(
            worker
                .resolve_load_by_reference(
                    None,
                    NetworkCommand {
                        load_fingerprint: 78,
                        ..reference
                    }
                )
                .await
                .is_none()
        );
    }

    #[cfg(feature = "stable_executor_live")]
    fn stable_registration_wire(
        network_id: &str,
        shard_ids: Vec<u64>,
    ) -> StableExecutorRegistration {
        StableExecutorRegistration {
            schema_version: crate::stable_worker::STABLE_WORKER_REGISTRATION_SCHEMA_VERSION,
            profile: crate::stable_worker::STABLE_EXECUTOR_PROFILE.to_owned(),
            network_id: network_id.to_owned(),
            brain_id: crate::managed_durability::managed_brain_id(network_id).raw(),
            topology_generation: 1,
            partition_generation: 1,
            topology_digest: "00".repeat(16),
            plan_digest: "11".repeat(16),
            owned_shard_ids: shard_ids.clone(),
            shard_ids: shard_ids.clone(),
            lease_term: 1,
            fencing_token: 7,
            current_tick: 0,
            current_microstep: 0,
            state_digest: "22".repeat(16),
            max_input_events: 8,
            max_steps_per_poll: 8,
            authoritative: true,
            application_acks: shard_ids
                .iter()
                .map(|shard_id| proto::StableShardApplicationAck {
                    shard_id: *shard_id,
                    brain_id: crate::managed_durability::managed_brain_id(network_id).raw(),
                    topology_generation: 1,
                    partition_generation: 1,
                    plan_digest: "11".repeat(16),
                    lease_term: 1,
                    fencing_token: 7,
                    applied_tick: 0,
                    applied_microstep: 0,
                    state_digest: "33".repeat(16),
                    durable_wal_sequence: 0,
                    durable_wal_sequence_present: true,
                    committed: true,
                })
                .collect(),
        }
    }

    #[cfg(feature = "stable_executor_live")]
    fn stable_capability_wire() -> proto::StableExecutorCapability {
        proto::StableExecutorCapability {
            schema_version: crate::stable_worker::STABLE_EXECUTOR_CAPABILITY_SCHEMA_VERSION,
            profile: crate::stable_worker::STABLE_EXECUTOR_PROFILE.to_owned(),
            activation_schema_version:
                crate::stable_worker::STABLE_WORKER_ACTIVATION_SCHEMA_VERSION,
            max_input_events: crate::stable_worker::DEFAULT_STABLE_WORKER_MAX_INPUT_EVENTS,
            max_steps_per_poll: crate::stable_worker::DEFAULT_STABLE_WORKER_MAX_STEPS_PER_POLL,
        }
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_worker_join_is_registered_and_legacy_rebalance_is_fenced() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        node.join(Request::new(JoinRequest {
            node_id: "stable-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![stable_registration_wire("alpha", vec![1, 2])],
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("stable worker join");
        // Join schedules placement off the RPC path; run the pass it (or the
        // periodic rebalance) performs.
        node.rebalance_networks().await;

        let state = node.state.read().await;
        let worker = state.nodes.get("stable-worker").expect("worker status");
        assert_eq!(worker.stable_executors.len(), 1);
        assert_eq!(worker.stable_executors[0].shard_ids, vec![1, 2]);
        assert_eq!(worker.stable_executors[0].owned_shard_ids, vec![1, 2]);
        assert!(state.stable_network_ids.contains("alpha"));
        let network = state.network_registry.get("alpha").expect("network status");
        assert!(network.distribution.is_empty());
        assert!(
            network
                .deployment_modes
                .iter()
                .any(|mode| mode == "stable-executor")
        );
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_worker_activation_queue_requires_capability_and_is_idempotent() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        node.join(Request::new(JoinRequest {
            node_id: "stable-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![stable_registration_wire("alpha", vec![1, 2])],
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("stable worker join");

        let brain_id = crate::managed_durability::managed_brain_id("alpha");
        let command = crate::stable_worker::StableWorkerActivationCommand::new(
            "activation-request-1",
            1,
            brain_id.raw(),
            "alpha",
            "stable-worker",
            "{}",
        )
        .expect("activation command");
        assert!(
            node.queue_stable_worker_activation(command.clone())
                .await
                .expect("activation queued")
        );
        assert!(
            !node
                .queue_stable_worker_activation(command)
                .await
                .expect("activation replay is idempotent")
        );

        let state = node.state.read().await;
        let queued = state
            .pending_commands
            .get("stable-worker")
            .expect("pending worker commands");
        assert_eq!(queued.len(), 1);
        assert_eq!(
            queued[0].r#type,
            proto::network_command::CommandType::ActivateStableWorker as i32
        );
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_activation_delivery_replays_until_digest_bound_result_arrives() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        node.join(Request::new(JoinRequest {
            node_id: "stable-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![stable_registration_wire("alpha", vec![1, 2])],
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("stable worker join");

        let brain_id = crate::managed_durability::managed_brain_id("alpha");
        let activation = crate::stable_worker::StableWorkerActivationCommand::new(
            "activation-at-least-once",
            19,
            brain_id.raw(),
            "alpha",
            "stable-worker",
            "{}",
        )
        .expect("activation command");
        let manifest_digest = activation.manifest_digest.clone();
        node.queue_stable_worker_activation(activation)
            .await
            .expect("activation queued");

        let heartbeat = |command_results| HeartbeatRequest {
            node_id: "stable-worker".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![stable_registration_wire("alpha", vec![1, 2])],
            stable_executor_capabilities: vec![stable_capability_wire()],
            command_results,
            load_payload_fetch: false,
        };

        let first = node
            .heartbeat(Request::new(heartbeat(Vec::new())))
            .await
            .expect("first heartbeat")
            .into_inner();
        assert_eq!(first.commands.len(), 1);
        let delivered = first.commands[0].clone();

        // A lost response must not lose the activation command.
        let retry = node
            .heartbeat(Request::new(heartbeat(Vec::new())))
            .await
            .expect("retry heartbeat")
            .into_inner();
        assert_eq!(retry.commands, vec![delivered.clone()]);

        let forged_result = NetworkCommandResult {
            command_type: proto::network_command::CommandType::ActivateStableWorker as i32,
            network_id: "alpha".to_owned(),
            request_id: "activation-at-least-once".to_owned(),
            manifest_digest: "00".repeat(32),
            accepted: true,
            error: String::new(),
            brain_id: brain_id.raw(),
            placement_idempotency_key: String::new(),
        };
        let forged_error = node
            .heartbeat(Request::new(heartbeat(vec![forged_result])))
            .await
            .expect_err("a mismatched manifest digest must not acknowledge delivery");
        assert_eq!(forged_error.code(), tonic::Code::FailedPrecondition);

        let result = NetworkCommandResult {
            command_type: proto::network_command::CommandType::ActivateStableWorker as i32,
            network_id: "alpha".to_owned(),
            request_id: "activation-at-least-once".to_owned(),
            manifest_digest,
            accepted: true,
            error: String::new(),
            brain_id: brain_id.raw(),
            placement_idempotency_key: String::new(),
        };
        let acknowledged = node
            .heartbeat(Request::new(heartbeat(vec![result.clone()])))
            .await
            .expect("acknowledgement heartbeat")
            .into_inner();
        assert!(acknowledged.commands.is_empty());

        // Replaying the same result after a lost acknowledgement is
        // idempotent and does not resurrect the command.
        let replay = node
            .heartbeat(Request::new(heartbeat(vec![result])))
            .await
            .expect("replayed acknowledgement heartbeat")
            .into_inner();
        assert!(replay.commands.is_empty());

        // A terminal worker rejection is also consumed, while its bounded
        // diagnostic remains available for the orchestrator's audit hook.
        let failed_activation = crate::stable_worker::StableWorkerActivationCommand::new(
            "activation-terminal-failure",
            20,
            brain_id.raw(),
            "alpha",
            "stable-worker",
            "{}",
        )
        .expect("second activation command");
        let failed_digest = failed_activation.manifest_digest.clone();
        node.queue_stable_worker_activation(failed_activation)
            .await
            .expect("second activation queued");
        let second_delivery = node
            .heartbeat(Request::new(heartbeat(Vec::new())))
            .await
            .expect("second delivery heartbeat")
            .into_inner();
        assert_eq!(second_delivery.commands.len(), 1);
        let failed_result = NetworkCommandResult {
            command_type: proto::network_command::CommandType::ActivateStableWorker as i32,
            network_id: "alpha".to_owned(),
            request_id: "activation-terminal-failure".to_owned(),
            manifest_digest: failed_digest,
            accepted: false,
            error: "checkpoint no longer available".to_owned(),
            brain_id: brain_id.raw(),
            placement_idempotency_key: String::new(),
        };
        let failed_ack = node
            .heartbeat(Request::new(heartbeat(vec![failed_result])))
            .await
            .expect("terminal failure heartbeat")
            .into_inner();
        assert!(failed_ack.commands.is_empty());
        let state = node.state.read().await;
        assert!(
            state
                .pending_commands
                .get("stable-worker")
                .map(Vec::is_empty)
                .unwrap_or(true)
        );
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn idle_enrolled_worker_can_receive_its_first_stable_activation() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        node.join(Request::new(JoinRequest {
            node_id: "idle-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: Vec::new(),
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("idle worker enrollment");

        let state = node.state.read().await;
        let worker = state.nodes.get("idle-worker").expect("worker status");
        assert!(worker.stable_executors.is_empty());
        assert_eq!(worker.stable_executor_capabilities.len(), 1);
        drop(state);

        let brain_id = crate::managed_durability::managed_brain_id("alpha");
        let command = crate::stable_worker::StableWorkerActivationCommand::new(
            "idle-activation-request",
            2,
            brain_id.raw(),
            "alpha",
            "idle-worker",
            "{}",
        )
        .expect("activation command");
        assert!(
            node.queue_stable_worker_activation(command)
                .await
                .expect("idle worker activation queued")
        );
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_registration_allows_disjoint_workers_after_queued_activation() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        let mut first = stable_registration_wire("alpha", vec![1, 2]);
        first.owned_shard_ids = vec![1];
        first.application_acks.truncate(1);
        node.join(Request::new(JoinRequest {
            node_id: "stable-worker-a".to_owned(),
            address: "127.0.0.1:65531".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![first],
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("first stable worker join");

        node.join(Request::new(JoinRequest {
            node_id: "stable-worker-b".to_owned(),
            address: "127.0.0.1:65532".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: Vec::new(),
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("second stable worker enrollment");

        let brain_id = crate::managed_durability::managed_brain_id("alpha");
        let activation = crate::stable_worker::StableWorkerActivationCommand::new(
            "disjoint-worker-b-activation",
            88,
            brain_id.raw(),
            "alpha",
            "stable-worker-b",
            "{}",
        )
        .expect("activation command");
        let manifest_digest = activation.manifest_digest.clone();
        node.queue_stable_worker_activation(activation)
            .await
            .expect("second worker activation queued");

        let mut second = stable_registration_wire("alpha", vec![1, 2]);
        second.owned_shard_ids = vec![2];
        second.application_acks = vec![second.application_acks.remove(1)];
        let result = NetworkCommandResult {
            command_type: proto::network_command::CommandType::ActivateStableWorker as i32,
            network_id: "alpha".to_owned(),
            request_id: "disjoint-worker-b-activation".to_owned(),
            manifest_digest,
            accepted: true,
            error: String::new(),
            brain_id: brain_id.raw(),
            placement_idempotency_key: String::new(),
        };
        node.heartbeat(Request::new(HeartbeatRequest {
            node_id: "stable-worker-b".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![second],
            stable_executor_capabilities: vec![stable_capability_wire()],
            command_results: vec![result],
            load_payload_fetch: false,
        }))
        .await
        .expect("disjoint stable registration");

        let state = node.state.read().await;
        assert_eq!(
            state.nodes["stable-worker-a"].stable_executors[0].owned_shard_ids,
            vec![1]
        );
        assert_eq!(
            state.nodes["stable-worker-b"].stable_executors[0].owned_shard_ids,
            vec![2]
        );
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn resource_or_network_observation_without_activation_capability_is_denied() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        node.join(Request::new(JoinRequest {
            node_id: "unqualified-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: Vec::new(),
            stable_executor_capabilities: Vec::new(),
        }))
        .await
        .expect("worker enrollment");

        let brain_id = crate::managed_durability::managed_brain_id("alpha");
        let command = crate::stable_worker::StableWorkerActivationCommand::new(
            "denied-activation-request",
            3,
            brain_id.raw(),
            "alpha",
            "unqualified-worker",
            "{}",
        )
        .expect("activation command");
        let error = node
            .queue_stable_worker_activation(command)
            .await
            .expect_err("resource telemetry must not grant activation capability");
        assert!(error.contains("activation capability"));
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_worker_registration_rejects_duplicate_owner_and_bad_shape() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        let resources = HashMap::from([(
            "alpha".to_owned(),
            NetworkResources {
                num_neurons: 2,
                layer_neuron_counts: HashMap::from([(0, 2)]),
                avg_step_time_ms: 1.0,
                load_fingerprint: 0,
                ..Default::default()
            },
        )]);
        let first = JoinRequest {
            node_id: "stable-a".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: resources.clone(),
            stable_executors: vec![stable_registration_wire("alpha", vec![1])],
            stable_executor_capabilities: vec![stable_capability_wire()],
        };
        node.join(Request::new(first)).await.expect("first join");

        let duplicate = node
            .join(Request::new(JoinRequest {
                node_id: "stable-b".to_owned(),
                address: "127.0.0.1:65535".to_owned(),
                resources: Some(Resources::default()),
                network_resources: resources.clone(),
                stable_executors: vec![stable_registration_wire("alpha", vec![1])],
                stable_executor_capabilities: vec![stable_capability_wire()],
            }))
            .await
            .expect_err("one stable writer per network");
        assert_eq!(duplicate.code(), tonic::Code::FailedPrecondition);

        let mut invalid = stable_registration_wire("beta", vec![2, 1]);
        invalid.authoritative = false;
        let error = node
            .join(Request::new(JoinRequest {
                node_id: "invalid".to_owned(),
                address: "127.0.0.1:65536".to_owned(),
                resources: Some(Resources::default()),
                network_resources: HashMap::from([(
                    "beta".to_owned(),
                    NetworkResources::default(),
                )]),
                stable_executors: vec![invalid],
                stable_executor_capabilities: vec![stable_capability_wire()],
            }))
            .await
            .expect_err("invalid stable registration");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_worker_registration_rejects_missing_or_stale_application_evidence() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        let resources = |network_id: &str| {
            HashMap::from([(
                network_id.to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )])
        };

        let mut missing = stable_registration_wire("missing-acks", vec![1]);
        missing.application_acks.clear();
        let error = node
            .join(Request::new(JoinRequest {
                node_id: "missing-acks-worker".to_owned(),
                address: "127.0.0.1:65536".to_owned(),
                resources: Some(Resources::default()),
                network_resources: resources("missing-acks"),
                stable_executors: vec![missing],
                stable_executor_capabilities: vec![stable_capability_wire()],
            }))
            .await
            .expect_err("a worker without a durable ack set must not join");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);

        let mut stale_plan = stable_registration_wire("stale-plan", vec![1]);
        stale_plan.application_acks[0].plan_digest = "44".repeat(16);
        let error = node
            .join(Request::new(JoinRequest {
                node_id: "stale-plan-worker".to_owned(),
                address: "127.0.0.1:65537".to_owned(),
                resources: Some(Resources::default()),
                network_resources: resources("stale-plan"),
                stable_executors: vec![stale_plan],
                stable_executor_capabilities: vec![stable_capability_wire()],
            }))
            .await
            .expect_err("a durable ack for another plan must not join");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);

        let mut stale_fence = stable_registration_wire("stale-fence", vec![1]);
        stale_fence.application_acks[0].fencing_token = 6;
        let error = node
            .join(Request::new(JoinRequest {
                node_id: "stale-fence-worker".to_owned(),
                address: "127.0.0.1:65538".to_owned(),
                resources: Some(Resources::default()),
                network_resources: resources("stale-fence"),
                stable_executors: vec![stale_fence],
                stable_executor_capabilities: vec![stable_capability_wire()],
            }))
            .await
            .expect_err("a durable ack from an older fence must not join");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
    }

    #[cfg(feature = "stable_executor_live")]
    #[tokio::test]
    async fn stable_worker_ownership_subset_can_change_without_plan_identity_change() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_owned(), true);
        let resources = HashMap::from([(
            "alpha".to_owned(),
            NetworkResources {
                num_neurons: 2,
                layer_neuron_counts: HashMap::from([(0, 2)]),
                avg_step_time_ms: 1.0,
                load_fingerprint: 0,
                ..Default::default()
            },
        )]);
        node.join(Request::new(JoinRequest {
            node_id: "stable-worker".to_owned(),
            address: "127.0.0.1:65534".to_owned(),
            resources: Some(Resources::default()),
            network_resources: resources.clone(),
            stable_executors: vec![stable_registration_wire("alpha", vec![1, 2])],
            stable_executor_capabilities: vec![stable_capability_wire()],
        }))
        .await
        .expect("initial stable worker join");

        let mut update = stable_registration_wire("alpha", vec![1, 2]);
        update.owned_shard_ids = vec![2];
        update.application_acks.retain(|ack| ack.shard_id == 2);
        let rejected = update.clone();
        let error = node
            .heartbeat(Request::new(HeartbeatRequest {
                node_id: "stable-worker".to_owned(),
                resources: Some(Resources::default()),
                network_resources: resources.clone(),
                stable_executors: vec![rejected],
                stable_executor_capabilities: vec![stable_capability_wire()],
                command_results: Vec::new(),
                load_payload_fetch: false,
            }))
            .await
            .expect_err("ownership cannot change without a fenced boundary");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        update.lease_term = 2;
        update.fencing_token = 8;
        update.application_acks[0].lease_term = 2;
        update.application_acks[0].fencing_token = 8;
        node.heartbeat(Request::new(HeartbeatRequest {
            node_id: "stable-worker".to_owned(),
            resources: Some(Resources::default()),
            network_resources: resources,
            stable_executors: vec![update.clone()],
            stable_executor_capabilities: vec![stable_capability_wire()],
            command_results: Vec::new(),
            load_payload_fetch: false,
        }))
        .await
        .expect("ownership telemetry update");

        let state = node.state.read().await;
        let registration = &state.nodes["stable-worker"].stable_executors[0];
        assert_eq!(registration.shard_ids, vec![1, 2]);
        assert_eq!(registration.owned_shard_ids, vec![2]);
        drop(state);

        // A completed source-side drain is represented by an empty owned set
        // and no acknowledgements. It still requires a newer fenced boundary
        // so a stale worker cannot silently reclaim the source shard.
        update.owned_shard_ids.clear();
        update.application_acks.clear();
        update.lease_term = 3;
        update.fencing_token = 9;
        node.heartbeat(Request::new(HeartbeatRequest {
            node_id: "stable-worker".to_owned(),
            resources: Some(Resources::default()),
            network_resources: HashMap::from([(
                "alpha".to_owned(),
                NetworkResources {
                    num_neurons: 2,
                    layer_neuron_counts: HashMap::from([(0, 2)]),
                    avg_step_time_ms: 1.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: vec![update],
            stable_executor_capabilities: vec![stable_capability_wire()],
            command_results: Vec::new(),
            load_payload_fetch: false,
        }))
        .await
        .expect("a fenced source drain must be accepted");

        let state = node.state.read().await;
        assert!(
            state.nodes["stable-worker"].stable_executors[0]
                .owned_shard_ids
                .is_empty()
        );
    }

    #[test]
    fn consistent_cut_evidence_binds_to_captured_payloads() {
        let (_, snapshot_json) = fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp)
            .expect("fresh snapshot");
        let channel_state = serde_json::to_string(&ManagedChannelState {
            remote_spike_steps_fwd: BTreeMap::from([(2, 6)]),
            ..ManagedChannelState::default()
        })
        .expect("channel state");

        let (participant, marker) =
            local_cut_evidence("alpha", "node-a", 3, &snapshot_json, &channel_state)
                .expect("captured evidence");

        assert_eq!(participant.local_frontier, LogicalTag::new(0, 0));
        assert_eq!(participant.queued_min, Some(LogicalTag::new(6, 0)));
        assert_eq!(participant.activity_epoch, 1);
        assert_eq!(marker.epoch, 3);
        assert_eq!(marker.first_in_transit, participant.queued_min);
    }

    #[tokio::test]
    async fn cluster_snapshot_rpc_returns_a_complete_common_frontier() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) = fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp)
            .expect("fresh snapshot");
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: snapshot_json.clone().into_bytes(),
            layers: vec![0, 1],
            redundant_layers: vec![1],
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        {
            let state = node.state.read().await;
            let network = state.networks.get("alpha").expect("network loaded");
            let network = network.read().await;
            assert_eq!(network.assigned_layers, vec![0]);
            assert_eq!(network.redundant_layers, vec![1]);
            assert_eq!(network.runner.layer_range, Some(0usize..1usize));
        }
        node.state.write().await.network_registry.insert(
            "alpha".to_string(),
            NetworkStatus {
                network_id: "alpha".to_string(),
                distribution: HashMap::from([
                    (
                        "orch".to_string(),
                        LayerRange {
                            layers: vec![0],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    ),
                    (
                        "warm-worker".to_string(),
                        LayerRange {
                            layers: Vec::new(),
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: vec![0],
                        },
                    ),
                ]),
                config_json: snapshot_json,
                num_layers: 1,
                desired_aarnn_depth: 1,
                neuron_model: "lif".to_string(),
                learning_rule: "stdp".to_string(),
                ..Default::default()
            },
        );

        let response = node
            .get_cluster_network_snapshot(Request::new(ClusterNetworkSnapshotRequest {
                network_id: "alpha".to_string(),
            }))
            .await
            .expect("cluster snapshot")
            .into_inner();
        assert_eq!(
            response.schema_version,
            cluster_snapshot::CLUSTER_SNAPSHOT_SCHEMA_VERSION
        );
        assert_eq!(response.cut_tick, 0);
        assert_eq!(response.cut_microstep, 0);
        assert!(!response.cluster_digest.is_empty());
        assert_eq!(response.shards.len(), 1);
        assert_eq!(response.shards[0].node_id, "orch");
        assert_eq!(response.shards[0].step, 0);
        assert!(!response.shards[0].state_digest.is_empty());
        assert!(!response.shards[0].channel_state_json.is_empty());
        assert!(!response.shards[0].channel_state_digest.is_empty());
    }

    #[tokio::test]
    async fn network_activity_rpc_reports_current_sensory_hidden_and_output_spikes() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("activity-node".to_string(), true);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "activity".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize activity test config")
                .into_bytes(),
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let state = node.state.read().await;
            let network = state.networks.get("activity").expect("network loaded");
            let mut network = network.write().await;
            network.runner.spk_hist_s[0][1] = 1;
            network.runner.last_spk_h[0][2] = 1;
            network.runner.last_spk_o[0] = 1;
            network.runner.t = 7;
            network.runner.t_ms = 7.0;
            // This test reads the complete local network, not one distributed
            // layer shard; make that ownership explicit for the readout.
            network.assigned_layers.clear();
            network.runner.layer_range = None;
        }

        let response = node
            .get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "activity".to_string(),
            }))
            .await
            .expect("activity response")
            .into_inner();

        assert_eq!(response.sim_step, 7);
        assert_eq!(response.sensory.expect("sensory envelope").indices, vec![1]);
        assert_eq!(response.hidden[0].indices, vec![2]);
        assert!(
            response.output_stage_assigned,
            "output source layer {} must be assigned",
            response.output_source_layer
        );
        assert_eq!(response.output.expect("output envelope").indices, vec![0]);
        assert!(response.output_source_layer > 0);

        let network = {
            let state = node.state.read().await;
            state
                .networks
                .get("activity")
                .expect("network loaded")
                .clone()
        };
        let read_activity = || {
            let node = node.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_millis(250),
                    node.get_network_activity(Request::new(NetworkActivityRequest {
                        network_id: "activity".to_string(),
                    })),
                )
                .await
                .expect("activity reads stay bounded")
            }
        };

        // Before the worker's first publication a read waits, within a short
        // bound, for the running step instead of failing.
        let writer = Arc::clone(&network).write_owned().await;
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(writer);
        });
        assert_eq!(
            read_activity()
                .await
                .expect("activity once the first step ends")
                .into_inner()
                .sim_step,
            7
        );
        release.await.expect("release task");

        // The worker publishes after each step; a reader is answered from that
        // projection while the next step holds the Runner lock.
        network.read().await.publish_activity();
        let mut writer = network.write().await;
        writer.runner.t = 8;
        writer.runner.last_spk_h[0][2] = 0;
        let response = read_activity()
            .await
            .expect("published activity is served during a step")
            .into_inner();
        assert_eq!(response.sim_step, 7);
        assert_eq!(response.hidden[0].indices, vec![2]);
        assert_eq!(response.output.expect("output envelope").indices, vec![0]);

        // A recent reader keeps publication on after every step.
        writer.publish_activity();
        drop(writer);
        let response = read_activity()
            .await
            .expect("activity after the next step")
            .into_inner();
        assert_eq!(response.sim_step, 8);
        assert!(response.hidden[0].indices.is_empty());
    }

    #[tokio::test]
    async fn network_activity_rpc_preserves_spikes_between_sparse_worker_polls() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("sparse-activity-node".to_owned(), true);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "sparse-activity".to_owned(),
            config_json: serde_json::to_vec(&config).unwrap(),
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        let network = node
            .state
            .read()
            .await
            .networks
            .get("sparse-activity")
            .unwrap()
            .clone();
        {
            let mut network = network.write().await;
            assert!(network.runner.spk_hist_s.len() < DISPLAY_ACTIVITY_HISTORY_STEPS);
            network.runner.t = 140;
            network.runner.t_ms = 140.0;
            network.assigned_layers.clear();
            network.runner.layer_range = None;
            for step in 13..=140 {
                network.display_activity.record(
                    DisplayActivityFrame {
                        step,
                        spikes: if step % 10 == 0 {
                            vec![(1, 1)]
                        } else {
                            Vec::new()
                        },
                    },
                    DisplayActivityFrame {
                        step,
                        spikes: if step % 17 == 0 {
                            vec![(0, 1)]
                        } else {
                            Vec::new()
                        },
                    },
                );
            }
        }
        let response = node
            .get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "sparse-activity".to_owned(),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(response.sim_step, 140);
        assert_eq!(
            response.sensory_history.len(),
            DISPLAY_ACTIVITY_HISTORY_STEPS
        );
        assert_eq!(
            response.sensory_history[10].indices,
            vec![1],
            "step 130 survives a two-step biological ring"
        );
        assert_eq!(
            response.output_history[4].indices,
            vec![0],
            "step 136 survives a two-step biological ring"
        );
    }

    #[tokio::test]
    async fn heartbeat_resource_snapshots_use_cached_values_while_network_is_busy() {
        let node = DistributedNode::new("resource-lock-test".to_string(), false);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "resource-lock-test".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize resource test config")
                .into_bytes(),
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        let network = node
            .state
            .read()
            .await
            .networks
            .get("resource-lock-test")
            .expect("network loaded")
            .clone();
        let network_writer = network.write().await;

        let first_heartbeat = tokio::time::timeout(Duration::from_secs(2), node.get_resources())
            .await
            .expect("an uncached heartbeat must not wait for the simulation's network lock");
        assert_eq!(first_heartbeat.num_neurons, 0);
        assert!(first_heartbeat.desired_dt.is_finite() && first_heartbeat.desired_dt > 0.0);
        let first_network_resources =
            tokio::time::timeout(Duration::from_secs(2), node.get_network_resources())
                .await
                .expect(
                    "an uncached network sample must not wait for the simulation's network lock",
                );
        let unknown_network = first_network_resources
            .get("resource-lock-test")
            .expect("the loaded network remains identifiable while its sample is unknown");
        assert!(unknown_network.layer_neuron_counts.is_empty());

        #[cfg(feature = "stable_executor_live")]
        {
            let registrations = tokio::time::timeout(
                Duration::from_secs(2),
                node.get_stable_executor_registrations(),
            )
            .await
            .expect("stable registration reporting must not wait for a busy network");
            assert!(registrations.is_empty());
        }
        drop(network_writer);

        let baseline_resources = node.get_resources().await;
        let baseline_network_resources = node.get_network_resources().await;
        assert!(baseline_resources.num_neurons > 0);
        assert!(baseline_network_resources.contains_key("resource-lock-test"));
        let network_writer = network.write().await;

        let resources = tokio::time::timeout(Duration::from_secs(2), node.get_resources())
            .await
            .expect("get_resources must not wait for the simulation's network lock");
        assert_eq!(resources.num_neurons, baseline_resources.num_neurons);

        let network_resources =
            tokio::time::timeout(Duration::from_secs(2), node.get_network_resources())
                .await
                .expect("get_network_resources must not wait for the simulation's network lock");
        assert_eq!(network_resources, baseline_network_resources);

        drop(network_writer);
    }

    #[tokio::test]
    async fn system_status_stays_responsive_while_load_waits_for_network_lock() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("command-lock-test".to_string(), false);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        let config_json = serde_json::to_vec(&config).expect("serialize initial config");
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "command-lock-test".to_string(),
            config_json,
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        let network = node
            .state
            .read()
            .await
            .networks
            .get("command-lock-test")
            .expect("network loaded")
            .clone();
        let network_writer = network.write().await;
        config.num_sensory_neurons = 3;
        let node_for_command = node.clone();
        let command = tokio::spawn(async move {
            node_for_command
                .handle_command(NetworkCommand {
                    r#type: proto::network_command::CommandType::LoadNetwork as i32,
                    network_id: "command-lock-test".to_string(),
                    config_json: serde_json::to_vec(&config).expect("serialize updated config"),
                    layers: vec![0, 1],
                    redundant_layers: Vec::new(),
                    desired_aarnn_depth: 1,
                    neuron_model: "lif".to_string(),
                    learning_rule: "stdp".to_string(),
                    payload_bytes: 0,
                    load_fingerprint: 0,
                })
                .await;
        });
        tokio::task::yield_now().await;
        assert!(
            !command.is_finished(),
            "load waits for the held network lock"
        );
        assert!(
            node.state.try_read().is_ok(),
            "a blocked load must not hold the cluster-wide state lock"
        );

        tokio::time::timeout(
            Duration::from_secs(1),
            node.get_system_status(Request::new(StatusRequest {})),
        )
        .await
        .expect("status RPC responds while the load is waiting")
        .expect("status RPC succeeds");

        drop(network_writer);
        tokio::time::timeout(Duration::from_secs(2), command)
            .await
            .expect("load completes after the network lock is released")
            .expect("load task joins");
    }

    #[tokio::test]
    async fn network_activity_hides_output_from_a_worker_without_the_output_layer() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("non-output-worker".to_string(), false);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 3;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 2;
        config.io_channels_are_biological = false;
        config.output_source_layer = Some(2);
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "activity-non-owner".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize activity test config")
                .into_bytes(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let state = node.state.read().await;
            let network = state
                .networks
                .get("activity-non-owner")
                .expect("network loaded");
            let mut network = network.write().await;
            network.runner.last_spk_o[0] = 1;
            network.runner.spk_hist_o[0][0] = 1;
            network.runner.spk_hist_s[0][1] = 1;
            assert_eq!(network.runner.layer_range, Some(0..1));
        }

        let response = node
            .get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "activity-non-owner".to_string(),
            }))
            .await
            .expect("activity response")
            .into_inner();

        assert_eq!(response.output_source_layer, 2);
        assert!(!response.output_stage_assigned);
        assert!(response.output.expect("output envelope").indices.is_empty());
        assert!(response.output_history.is_empty());
        assert!(response.sensory_stage_assigned);
        assert_eq!(response.sensory_target_layer, 0);
        assert_eq!(response.sensory_history[0].indices, vec![1]);

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "activity-output-owner".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize output-owner test config")
                .into_bytes(),
            layers: vec![2],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        {
            let state = node.state.read().await;
            let network = state
                .networks
                .get("activity-output-owner")
                .expect("output-owner network loaded");
            let mut network = network.write().await;
            network.runner.last_spk_o[0] = 1;
            network.runner.spk_hist_o[0][0] = 1;
        }
        let owner_response = node
            .get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "activity-output-owner".to_string(),
            }))
            .await
            .expect("output-owner activity response")
            .into_inner();
        assert_eq!(owner_response.output_source_layer, 2);
        assert!(owner_response.output_stage_assigned);
        assert!(!owner_response.sensory_stage_assigned);
        assert!(
            owner_response
                .sensory
                .expect("sensory envelope")
                .indices
                .is_empty()
        );
        assert!(owner_response.sensory_history.is_empty());
        assert_eq!(
            owner_response
                .output
                .expect("owner output envelope")
                .indices,
            vec![0]
        );

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "activity-warm-output-copy".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize warm-copy test config")
                .into_bytes(),
            layers: vec![2],
            redundant_layers: vec![2],
            desired_aarnn_depth: 1,
            neuron_model: "lif".to_string(),
            learning_rule: "stdp".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        {
            let state = node.state.read().await;
            let network = state
                .networks
                .get("activity-warm-output-copy")
                .expect("warm-copy network loaded");
            let mut network = network.write().await;
            network.runner.last_spk_o[0] = 1;
            network.runner.spk_hist_o[0][0] = 1;
            assert!(network.assigned_layers.is_empty());
            assert!(network.runner.layer_range.is_some());
        }
        let warm_response = node
            .get_network_activity(Request::new(NetworkActivityRequest {
                network_id: "activity-warm-output-copy".to_string(),
            }))
            .await
            .expect("warm-copy activity response")
            .into_inner();
        assert!(!warm_response.output_stage_assigned);
        assert!(
            warm_response
                .output
                .expect("warm output envelope")
                .indices
                .is_empty()
        );
    }

    #[tokio::test]
    async fn cluster_snapshot_rpc_fails_closed_when_a_shard_is_unavailable() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("orch".to_string(), true);
        node.state.write().await.network_registry.insert(
            "alpha".to_string(),
            NetworkStatus {
                network_id: "alpha".to_string(),
                distribution: HashMap::from([
                    (
                        "orch".to_string(),
                        LayerRange {
                            layers: vec![0],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    ),
                    (
                        "missing-worker".to_string(),
                        LayerRange {
                            layers: vec![1],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    ),
                ]),
                ..Default::default()
            },
        );

        let error = node
            .get_cluster_network_snapshot(Request::new(ClusterNetworkSnapshotRequest {
                network_id: "alpha".to_string(),
            }))
            .await
            .expect_err("incomplete cluster cuts must not be published");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    }

    #[cfg(feature = "replicated_durability")]
    #[test]
    fn live_managed_step_publishes_runner_state_only_after_durable_commit() {
        let root =
            std::env::temp_dir().join(format!("aarnn-live-managed-step-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config = NetworkConfig::default();
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let model = NeuronModel::Lif;
        let learning = Learning::Stdp;
        let runner = Runner::new(lif.clone(), stdp.clone(), config.clone(), model, learning);
        let owner = crate::managed_durability::ManagedDurability::open(
            &root,
            "live-managed",
            "node-a",
            &runner,
            LeaseTerm::INITIAL,
            Some(&root.join("warm")),
        )
        .expect("durable live owner");
        let sensory_ingress = Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
            runner.net.num_sensory_neurons,
            runner.net.sensory_target_layer.unwrap_or(0) as u32,
            Vec::new(),
            true,
        )));
        let mut network = ManagedNetwork {
            id: "live-managed".to_owned(),
            runner,
            shard_runtime: None,
            #[cfg(feature = "stable_executor_live")]
            stable_executor: None,
            durable_owner: Some(owner),
            #[cfg(feature = "superdense_executor")]
            superdense: SuperdenseController::new(),
            assigned_layers: Vec::new(),
            redundant_layers: Vec::new(),
            remote_spikes_fwd: HashMap::new(),
            remote_spikes_bwd: HashMap::new(),
            remote_spike_steps_fwd: HashMap::new(),
            remote_spike_steps_bwd: HashMap::new(),
            remote_membrane_v: HashMap::new(),
            shard_lockstep_origin: None,
            external_sensory_spikes: None,
            external_sensory_ingress: sensory_ingress,
            display_activity: DisplayActivityHistory::default(),
            avg_step_time_ms: 0.0,
            desired_aarnn_depth: 0,
            playing: true,
            resource_paused: false,
            initial_config: config,
            initial_model: model,
            initial_learning: learning,
            initial_lif: lif,
            initial_stdp: stdp,
            last_config_fingerprint: None,
            workspace_binding: None,
            fpaa_link: FpaaLinkState::default(),
            capacity: NetworkCapacityStats::default(),
        };
        let before = network
            .runner
            .export_network_json()
            .expect("before snapshot");
        let previous_channel_state = capture_channel_state(&network);
        let out = network
            .step_and_commit_durable(None, previous_channel_state)
            .expect("durable managed step");
        assert!(out.t > 0);
        let committed = network
            .durable_owner
            .as_ref()
            .expect("owner")
            .authoritative_snapshot()
            .expect("authoritative read")
            .expect("committed snapshot");
        assert_ne!(committed, before);
        assert_eq!(committed, network.runner.export_network_json().unwrap());
        assert_eq!(
            network.durable_owner.as_ref().unwrap().durable_sequence(),
            Some(0)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "replicated_durability")]
    #[test]
    fn durable_snapshot_projection_does_not_read_ahead_of_the_authoritative_owner() {
        let root = std::env::temp_dir().join(format!(
            "aarnn-authoritative-snapshot-projection-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let config = NetworkConfig::default();
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let mut runner = Runner::new(
            lif.clone(),
            stdp.clone(),
            config.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let owner = crate::managed_durability::ManagedDurability::open(
            &root,
            "projection",
            "node-a",
            &runner,
            LeaseTerm::INITIAL,
            Some(&root.join("warm")),
        )
        .expect("durable owner");
        runner.step(None);
        let sensory_ingress = Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
            runner.net.num_sensory_neurons,
            runner.net.sensory_target_layer.unwrap_or(0) as u32,
            Vec::new(),
            false,
        )));
        let net = ManagedNetwork {
            id: "projection".to_owned(),
            runner,
            shard_runtime: None,
            #[cfg(feature = "stable_executor_live")]
            stable_executor: None,
            durable_owner: Some(owner),
            #[cfg(feature = "superdense_executor")]
            superdense: SuperdenseController::new(),
            assigned_layers: Vec::new(),
            redundant_layers: Vec::new(),
            remote_spikes_fwd: HashMap::new(),
            remote_spikes_bwd: HashMap::new(),
            remote_spike_steps_fwd: HashMap::new(),
            remote_spike_steps_bwd: HashMap::new(),
            remote_membrane_v: HashMap::new(),
            shard_lockstep_origin: None,
            external_sensory_spikes: None,
            external_sensory_ingress: sensory_ingress,
            display_activity: DisplayActivityHistory::default(),
            avg_step_time_ms: 0.0,
            desired_aarnn_depth: 0,
            playing: false,
            resource_paused: false,
            initial_config: config,
            initial_model: NeuronModel::Lif,
            initial_learning: Learning::Stdp,
            initial_lif: lif,
            initial_stdp: stdp,
            last_config_fingerprint: None,
            workspace_binding: None,
            fpaa_link: FpaaLinkState::default(),
            capacity: NetworkCapacityStats::default(),
        };
        let (snapshot, _, step, _) = local_shard_snapshot(&net).expect("authoritative snapshot");
        assert_eq!(step, 0);
        let owner_snapshot = net
            .durable_owner
            .as_ref()
            .unwrap()
            .authoritative_snapshot()
            .unwrap()
            .unwrap();
        assert_eq!(snapshot, owner_snapshot);
        assert_ne!(snapshot, net.runner.export_network_json().unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn network_total_only_counts_its_own_unique_layers() {
        let distribution = HashMap::from([
            (
                "node-a".to_string(),
                LayerRange {
                    layers: vec![0, 1],
                    layer_neuron_counts: HashMap::from([(0, 32), (1, 64)]),
                    backup_layers: Vec::new(),
                },
            ),
            (
                "node-b".to_string(),
                LayerRange {
                    layers: vec![1, 2],
                    layer_neuron_counts: HashMap::from([(1, 64), (2, 16)]),
                    backup_layers: Vec::new(),
                },
            ),
        ]);

        assert_eq!(total_neurons_from_distribution(&distribution), 112);
        assert_eq!(total_neurons_from_distribution(&HashMap::new()), 0);
    }

    #[test]
    fn biological_growth_does_not_trigger_snapshot_reload() {
        let range = LayerRange {
            layers: vec![0],
            layer_neuron_counts: HashMap::from([(0, 146)]),
            backup_layers: vec![1],
        };
        assert!(
            !network_resource_topology_changed(&range, &NetworkResources::default()),
            "an empty cached heartbeat sample is unknown, not evidence to reload"
        );
        let grown = NetworkResources {
            num_neurons: 151,
            layer_neuron_counts: HashMap::from([(0, 151), (1, 175)]),
            ..Default::default()
        };
        assert!(
            !network_resource_topology_changed(&range, &grown),
            "a larger hosted layer is telemetry growth, not a placement change"
        );

        let new_layer = NetworkResources {
            num_neurons: 167,
            layer_neuron_counts: HashMap::from([(0, 151), (1, 175), (2, 16)]),
            ..Default::default()
        };
        assert!(network_resource_topology_changed(&range, &new_layer));
    }

    #[test]
    fn worker_resource_reports_include_backup_layers() {
        assert_eq!(
            reported_layers_for_resources(&[0, 2], &[1, 2]),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn network_total_ignores_replica_order_and_transient_zero_counts() {
        let distribution = HashMap::from([
            (
                "replica-without-telemetry".to_string(),
                LayerRange {
                    layers: vec![0, 1],
                    layer_neuron_counts: HashMap::from([(0, 0), (1, 0)]),
                    backup_layers: vec![0, 1],
                },
            ),
            (
                "authoritative-owner".to_string(),
                LayerRange {
                    layers: vec![0, 1],
                    layer_neuron_counts: HashMap::from([(0, 32), (1, 64)]),
                    backup_layers: Vec::new(),
                },
            ),
        ]);

        assert_eq!(total_neurons_from_distribution(&distribution), 96);
    }

    #[test]
    fn active_and_backup_totals_match_configured_and_redundant_neurons() {
        let distribution = HashMap::from([
            (
                "node-a".to_string(),
                LayerRange {
                    layers: vec![0],
                    layer_neuron_counts: HashMap::from([(0, 300), (1, 96)]),
                    backup_layers: vec![1],
                },
            ),
            (
                "node-b".to_string(),
                LayerRange {
                    layers: vec![1],
                    layer_neuron_counts: HashMap::from([(0, 300), (1, 96)]),
                    backup_layers: vec![0],
                },
            ),
        ]);

        assert_eq!(total_neurons_from_distribution(&distribution), 396);
        assert_eq!(redundant_neurons_from_distribution(&distribution), 396);
    }

    #[test]
    fn layer_counts_survive_empty_rebalance_observations() {
        let previous = HashMap::from([(
            "node-a".to_string(),
            LayerRange {
                layers: vec![0, 1],
                layer_neuron_counts: HashMap::from([(0, 32), (1, 64)]),
                backup_layers: Vec::new(),
            },
        )]);
        let known = known_layer_neuron_counts(&previous, None);
        let reassigned = counts_for_layers(&[0, 1], &known);
        let mut observed = reassigned.clone();
        merge_layer_neuron_counts(&mut observed, &HashMap::new());

        assert_eq!(observed, HashMap::from([(0, 32), (1, 64)]));
        assert_eq!(
            total_neurons_from_distribution(&HashMap::from([(
                "node-b".to_string(),
                LayerRange {
                    layers: vec![0, 1],
                    layer_neuron_counts: observed,
                    backup_layers: Vec::new(),
                },
            )])),
            96
        );
    }

    #[test]
    fn configured_counts_seed_initial_placement_before_first_heartbeat() {
        let counts = configured_layer_neuron_counts(
            r#"{"num_hidden_layers":2,"num_hidden_per_layer_initial":11,"num_output_neurons":3}"#,
        );

        assert_eq!(counts.get(&0), Some(&11));
        assert_eq!(counts.get(&1), Some(&11));
        assert_eq!(counts.get(&2), Some(&3));
        assert_eq!(
            configured_total_neurons(
                r#"{"num_hidden_layers":2,"num_hidden_per_layer_initial":11,"num_output_neurons":3}"#
            ),
            25
        );
    }

    #[test]
    fn configured_snapshot_counts_use_matrix_dimensions_without_weight_values() {
        let payload = r#"{
            "net": {"io_channels_are_biological": false},
            "w_in": {"rows": 302, "cols": 24, "data": [0.1, 0.2]},
            "w_hh_fwd": [{"rows": 96, "cols": 302, "data": [0.1, 0.2]}],
            "w_out": {"rows": 96, "cols": 96, "data": [0.1, 0.2]}
        }"#;

        assert_eq!(
            configured_layer_neuron_counts(payload),
            HashMap::from([(0, 302), (1, 96)])
        );
    }

    #[test]
    fn external_connectome_readout_is_not_a_distributed_neuron_layer() {
        let payload = r#"{
            "num_hidden_layers": 1,
            "num_hidden_per_layer_initial": 302,
            "num_sensory_neurons": 24,
            "num_output_neurons": 96,
            "io_channels_are_biological": false
        }"#;
        let config = serde_json::from_str::<NetworkConfig>(payload).expect("valid config");
        let counts = configured_layer_neuron_counts(payload);

        assert_eq!(configured_execution_layer_count(&config), 1);
        assert_eq!(counts, HashMap::from([(0, 302)]));
        assert_eq!(configured_total_neurons(payload), 302);
    }

    #[tokio::test]
    async fn new_network_replaces_the_published_neuron_total() {
        let node = DistributedNode::new("orch".to_owned(), true);
        node.state.write().await.network_registry.insert(
            "alpha".to_owned(),
            NetworkStatus {
                network_id: "alpha".to_owned(),
                total_neurons: 9_999,
                desired_aarnn_depth: 1,
                neuron_model: "lif".to_owned(),
                learning_rule: "stdp".to_owned(),
                ..Default::default()
            },
        );

        node.apply_network_control("alpha", proto::control_update::Action::New)
            .expect("new network control should succeed");

        let state = node.state.read().await;
        let status = state.network_registry.get("alpha").expect("network status");
        let (_, fresh_json) = fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp)
            .expect("fresh snapshot");
        assert_eq!(status.total_neurons, configured_total_neurons(&fresh_json));
        assert!(status.total_neurons < 9_999);
    }

    #[test]
    fn deployment_only_snapshot_changes_do_not_reimport_live_biology() {
        let (_, original) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn).unwrap();
        let mut deployment = DeploymentConfig::default();
        deployment.add_mode(ExecutionMode::Sharded);
        let transitioned = payload_with_updated_deployment(&original, &deployment).unwrap();

        assert_ne!(original, transitioned);
        let recorded = config_payload_fingerprint(original.as_bytes());
        assert!(recorded.is_unchanged_by(&config_payload_fingerprint(transitioned.as_bytes())));

        let mut biological_change =
            crate::runner::decode_snapshot_with_profile_backfill(&original).unwrap();
        biological_change.net.num_output_neurons =
            biological_change.net.num_output_neurons.saturating_add(1);
        let biological_payload = serde_json::to_string(&biological_change).unwrap();
        assert!(
            !recorded.is_unchanged_by(&config_payload_fingerprint(biological_payload.as_bytes()))
        );
    }

    /// Small but non-trivial snapshot (2 sensory, one hidden layer of 3,
    /// 2 outputs) so weight changes are observable.
    fn small_weighted_snapshot() -> (NetworkConfig, String) {
        let mut cfg = NetworkConfig::default();
        cfg.num_sensory_neurons = 2;
        cfg.num_hidden_layers = 1;
        cfg.num_hidden_per_layer_initial = 3;
        cfg.num_output_neurons = 2;
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let json = runner.export_network_json().expect("small snapshot");
        (cfg, json)
    }

    #[test]
    fn config_fingerprint_ignores_placement_and_owner_state_but_not_biology() {
        let (_, pretty) = small_weighted_snapshot();
        let decoded = crate::runner::decode_snapshot_with_profile_backfill(&pretty).unwrap();
        let recorded = config_payload_fingerprint(pretty.as_bytes());
        assert!(recorded.snapshot.is_some());

        // Identical bytes short-circuit; a compact re-serialisation of the
        // same checkpoint (what the orchestrator sends after merging its
        // config) is the same biology in different bytes.
        assert!(recorded.is_unchanged_by(&config_payload_fingerprint(pretty.as_bytes())));
        let compact = serde_json::to_string(&decoded).unwrap();
        let compact_fingerprint = config_payload_fingerprint(compact.as_bytes());
        assert_ne!(recorded.raw, compact_fingerprint.raw);
        assert!(recorded.is_unchanged_by(&compact_fingerprint));

        // Owner-local values: runtime counters, layer range, runtime state
        // and deployment metadata.
        let mut owner_state = decoded.clone();
        owner_state.t = 4_096;
        owner_state.t_ms = 4_096.0;
        owner_state.layer_range = Some((0, 1));
        owner_state.runtime_state = None;
        owner_state.net.deployment.add_mode(ExecutionMode::Sharded);
        owner_state.net.deployment.desired_shards = 3;
        let owner_payload = serde_json::to_string(&owner_state).unwrap();
        assert!(recorded.is_unchanged_by(&config_payload_fingerprint(owner_payload.as_bytes())));

        // Biology: one weight, or one configuration field.
        let mut weight_change = decoded.clone();
        assert!(!weight_change.w_in.data.is_empty());
        weight_change.w_in.data[0] += 0.25;
        let weight_payload = serde_json::to_string(&weight_change).unwrap();
        assert!(!recorded.is_unchanged_by(&config_payload_fingerprint(weight_payload.as_bytes())));
        let mut config_change = decoded.clone();
        config_change.net.aarnn_velocity += 1.0;
        let config_payload = serde_json::to_string(&config_change).unwrap();
        assert!(!recorded.is_unchanged_by(&config_payload_fingerprint(config_payload.as_bytes())));

        // A bare configuration is applied over the current weights, so only
        // the configuration is compared - against a snapshot's `net` too.
        let mut bare = decoded.net.clone();
        bare.deployment.add_mode(ExecutionMode::Sharded);
        let bare_fingerprint =
            config_payload_fingerprint(serde_json::to_string(&bare).unwrap().as_bytes());
        assert_eq!(bare_fingerprint.snapshot, None);
        assert!(recorded.is_unchanged_by(&bare_fingerprint));
        bare.aarnn_velocity += 1.0;
        let changed_bare =
            config_payload_fingerprint(serde_json::to_string(&bare).unwrap().as_bytes());
        assert!(!recorded.is_unchanged_by(&changed_bare));
        // After a bare config was applied, a checkpoint always re-imports.
        assert!(!bare_fingerprint.is_unchanged_by(&compact_fingerprint));

        // Unreadable payloads never match a decoded configuration.
        let unreadable = config_payload_fingerprint(b"{\"not\": \"a network\"");
        assert!(!recorded.is_unchanged_by(&unreadable));
        assert!(
            unreadable.is_unchanged_by(&config_payload_fingerprint(b"{\"not\": \"a network\""))
        );
    }

    #[test]
    fn snapshot_fingerprint_restores_owner_fields_and_matches_the_payload_decode() {
        let (_, json) = fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp).unwrap();
        let mut snapshot = crate::runner::decode_snapshot_with_profile_backfill(&json).unwrap();
        snapshot.t = 12;
        snapshot.t_ms = 24.0;
        snapshot.layer_range = Some((0, 1));
        snapshot.net.deployment.desired_shards = 2;
        let before = serde_json::to_string(&snapshot).unwrap();
        let hash = snapshot_fingerprint(&mut snapshot);
        assert_eq!(serde_json::to_string(&snapshot).unwrap(), before);
        // The preload hashes the decoded file; the load path hashes the
        // decoded command payload. Both must agree for the same checkpoint.
        assert_eq!(
            Some(hash),
            config_payload_fingerprint(before.as_bytes()).snapshot
        );
    }

    /// Mirror of the node preload in `main.rs`: import the startup snapshot,
    /// host every layer and record the fingerprint that the orchestrator's
    /// later `LoadNetwork` is compared with.
    fn preload_network_like_main(
        id: &str,
        startup_json: &str,
        cfg: &NetworkConfig,
        orchestrator_holds_snapshot: bool,
    ) -> ManagedNetwork {
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let mut snapshot =
            crate::runner::decode_snapshot_with_profile_backfill(startup_json).unwrap();
        let snapshot_hash =
            orchestrator_holds_snapshot.then(|| snapshot_fingerprint(&mut snapshot));
        runner.import_snapshot(snapshot).unwrap();
        let total_layers = (runner.net.num_hidden_layers + 1) as u32;
        let desired_depth = runner.net.aarnn_layer_depth as u32;
        let initial_config = runner.net.clone();
        let mut network = ManagedNetwork::new(
            id.to_owned(),
            runner,
            initial_config,
            NeuronModel::Lif,
            Learning::Stdp,
            LIFParams::default(),
            STDPParams::default(),
        );
        network.assigned_layers = (0..total_layers).collect();
        network.desired_aarnn_depth = desired_depth;
        network.last_config_fingerprint = Some(ConfigFingerprint::preloaded(
            raw_payload_hash(startup_json.as_bytes()),
            cfg,
            snapshot_hash,
        ));
        network
    }

    fn load_command(
        network_id: &str,
        payload: Vec<u8>,
        layers: Vec<u32>,
        redundant_layers: Vec<u32>,
        desired_aarnn_depth: u32,
    ) -> NetworkCommand {
        NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: network_id.to_owned(),
            config_json: payload,
            layers,
            redundant_layers,
            desired_aarnn_depth,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
        }
    }

    #[tokio::test]
    async fn preloaded_network_keeps_its_state_for_the_orchestrators_identical_config() {
        // The 29 Nov 2026 FAFB failure on a small network: the worker
        // preloaded the snapshot, then the orchestrator (which holds only the
        // configuration of a large snapshot) sent that configuration with its
        // own deployment metadata. It must be recognised as identical.
        let (_, startup) =
            fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp).unwrap();
        let cfg = crate::runner::decode_snapshot_metadata_with_profile_backfill(&startup)
            .unwrap()
            .net;
        let mut network = preload_network_like_main("fly", &startup, &cfg, false);
        let hosted_layers = network.assigned_layers.clone();
        let depth = network.desired_aarnn_depth;
        // Live state that re-applying the configuration would disturb: the
        // runner's clock and a runtime-adjusted configuration value.
        network.runner.t = 1_234;
        network.runner.net.aarnn_velocity = 77.0;
        let recorded = network.last_config_fingerprint;
        let node = DistributedNode::new("fly_ipc".to_owned(), false);
        node.state
            .write()
            .await
            .insert_managed_network("fly".to_owned(), network);

        let mut orchestrator_cfg = cfg.clone();
        orchestrator_cfg.deployment.add_mode(ExecutionMode::Sharded);
        orchestrator_cfg.deployment.desired_shards = 1;
        orchestrator_cfg.deployment.normalize();
        let payload = serde_json::to_vec(&orchestrator_cfg).unwrap();
        node.handle_command(load_command(
            "fly",
            payload.clone(),
            hosted_layers.clone(),
            Vec::new(),
            depth,
        ))
        .await;

        let state = node.state.read().await;
        assert!(
            state.network_load_fingerprints.contains_key("fly"),
            "the worker must acknowledge the load so placement completes"
        );
        let network = state.networks.get("fly").unwrap().read().await;
        assert_eq!(network.runner.t, 1_234);
        assert_eq!(
            network.runner.net.aarnn_velocity, 77.0,
            "an identical configuration must not be re-applied"
        );
        assert_eq!(network.assigned_layers, hosted_layers);
        let after = network.last_config_fingerprint.unwrap();
        assert_eq!(after.config, recorded.unwrap().config);
        assert_eq!(after.raw, raw_payload_hash(&payload));
    }

    #[tokio::test]
    async fn preloaded_snapshot_survives_resends_and_placement_changes_until_biology_changes() {
        let (_, startup) = small_weighted_snapshot();
        let cfg = crate::runner::decode_snapshot_metadata_with_profile_backfill(&startup)
            .unwrap()
            .net;
        let mut network = preload_network_like_main("worm", &startup, &cfg, true);
        let hosted_layers = network.assigned_layers.clone();
        let depth = network.desired_aarnn_depth;
        assert!(!network.runner.w_in.is_empty());
        network.runner.t = 99;
        network.runner.w_in[(0, 0)] += 0.5;
        let learned_weight = network.runner.w_in[(0, 0)];
        let node = DistributedNode::new("worm_ipc".to_owned(), false);
        node.state
            .write()
            .await
            .insert_managed_network("worm".to_owned(), network);
        let live = |node: DistributedNode| async move {
            let state = node.state.read().await;
            let network = state.networks.get("worm").unwrap().read().await;
            (
                network.runner.t,
                network.runner.w_in[(0, 0)],
                network.assigned_layers.clone(),
                network.runner.layer_range.clone(),
            )
        };

        // 1. The orchestrator resends the startup bytes: no decode, no import.
        node.handle_command(load_command(
            "worm",
            startup.clone().into_bytes(),
            hosted_layers.clone(),
            Vec::new(),
            depth,
        ))
        .await;
        assert_eq!(live(node.clone()).await.0, 99);

        // 2. It sends its merged (compact, new deployment) copy: same biology.
        let mut merged = crate::runner::decode_snapshot_with_profile_backfill(&startup).unwrap();
        merged.net.deployment.add_mode(ExecutionMode::Sharded);
        let merged = serde_json::to_string(&merged).unwrap();
        node.handle_command(load_command(
            "worm",
            merged.clone().into_bytes(),
            hosted_layers.clone(),
            Vec::new(),
            depth,
        ))
        .await;
        let (t, weight, _, _) = live(node.clone()).await;
        assert_eq!((t, weight), (99, learned_weight));

        // 3. Placement only: the last hosted layer becomes a warm backup.
        // Layer ranges move, the biology stays.
        let backup = *hosted_layers.last().unwrap();
        node.handle_command(load_command(
            "worm",
            merged.clone().into_bytes(),
            hosted_layers.clone(),
            vec![backup],
            depth + 1,
        ))
        .await;
        let (t, weight, assigned, layer_range) = live(node.clone()).await;
        assert_eq!((t, weight), (99, learned_weight));
        let active = hosted_layers
            .iter()
            .copied()
            .filter(|layer| *layer != backup)
            .collect::<Vec<_>>();
        assert_eq!(assigned, active);
        assert_eq!(layer_range, layer_range_for_active_layers(&active));
        {
            let state = node.state.read().await;
            let network = state.networks.get("worm").unwrap().read().await;
            assert_eq!(network.redundant_layers, vec![backup]);
            assert_eq!(network.desired_aarnn_depth, depth + 1);
        }

        // 4. A real biological change re-imports, once.
        let mut changed = crate::runner::decode_snapshot_with_profile_backfill(&startup).unwrap();
        changed.w_in.data[0] = -0.125;
        let changed = serde_json::to_string(&changed).unwrap();
        node.handle_command(load_command(
            "worm",
            changed.clone().into_bytes(),
            hosted_layers.clone(),
            vec![backup],
            depth + 1,
        ))
        .await;
        let (t, weight, _, _) = live(node.clone()).await;
        assert_eq!(t, 0, "the changed checkpoint was imported");
        assert_ne!(weight, learned_weight);
        node.state
            .read()
            .await
            .networks
            .get("worm")
            .unwrap()
            .write()
            .await
            .runner
            .t = 7;
        node.handle_command(load_command(
            "worm",
            changed.into_bytes(),
            hosted_layers.clone(),
            vec![backup],
            depth + 1,
        ))
        .await;
        assert_eq!(live(node.clone()).await.0, 7);
    }

    #[tokio::test]
    async fn network_snapshot_exports_run_one_at_a_time_and_report_the_captured_step() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphic;

        let node = DistributedNode::new("export-node".to_owned(), false);
        let (_, json) = fresh_single_neuron_snapshot(1, NeuronModel::Lif, Learning::Stdp).unwrap();
        node.handle_command(load_command(
            "alpha",
            json.into_bytes(),
            vec![0, 1],
            Vec::new(),
            1,
        ))
        .await;
        node.state
            .read()
            .await
            .networks
            .get("alpha")
            .expect("network loaded")
            .write()
            .await
            .runner
            .t = 42;

        // An export in progress holds the only permit; a second request waits
        // instead of building another full copy of the network.
        let running_export = node
            .snapshot_export_gate
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let waiting = tokio::spawn({
            let node = node.clone();
            async move {
                node.get_network_snapshot(Request::new(NetworkSnapshotRequest {
                    network_id: "alpha".to_owned(),
                    cut_epoch: 0,
                    ..Default::default()
                }))
                .await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        drop(running_export);
        let response = waiting.await.unwrap().expect("snapshot").into_inner();
        assert_eq!(response.step, 42);
        let exported =
            crate::runner::decode_snapshot_with_profile_backfill(&response.snapshot_json)
                .expect("exported snapshot decodes");
        assert_eq!(exported.t, 42);
        assert_eq!(node.snapshot_export_gate.available_permits(), 1);
    }

    #[test]
    fn placement_telemetry_distinguishes_active_and_backup_moves() {
        let previous = HashMap::from([
            (
                "node-a".to_string(),
                LayerRange {
                    layers: vec![0],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![1],
                },
            ),
            (
                "node-b".to_string(),
                LayerRange {
                    layers: vec![1],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![0],
                },
            ),
        ]);
        let next = HashMap::from([
            (
                "node-a".to_string(),
                LayerRange {
                    layers: vec![1],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![0],
                },
            ),
            (
                "node-b".to_string(),
                LayerRange {
                    layers: vec![0],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![1],
                },
            ),
        ]);
        let movements = build_shard_placement_movements(
            "brain",
            &previous,
            &next,
            false,
            "capacity rebalance",
            42,
        );
        assert_eq!(movements.len(), 4);
        assert!(movements.iter().all(|movement| movement.phase == "moving"));
        assert!(movements.iter().any(|movement| movement.role == "active"));
        assert!(movements.iter().any(|movement| movement.role == "backup"));
        assert!(
            movements
                .iter()
                .all(|movement| movement.progress_milli <= 1000)
        );
        assert!(
            movements
                .windows(2)
                .all(|pair| pair[0].shard_id <= pair[1].shard_id)
        );
    }

    #[test]
    fn placement_telemetry_only_reports_consideration_when_automation_is_enabled() {
        let current = HashMap::from([(
            "node-a".to_string(),
            LayerRange {
                layers: vec![0, 1],
                layer_neuron_counts: HashMap::new(),
                backup_layers: vec![1],
            },
        )]);
        assert!(
            build_shard_placement_movements("brain", &current, &current, false, "", 42,).is_empty()
        );
        let considering =
            build_shard_placement_movements("brain", &current, &current, true, "", 42);
        assert_eq!(considering.len(), 3);
        assert!(
            considering
                .iter()
                .all(|movement| movement.phase == "considering")
        );
        assert!(
            considering
                .iter()
                .all(|movement| movement.updated_at_ms == 42)
        );
    }

    #[test]
    fn discovery_only_admits_configured_orchestrators() {
        let configured =
            merge_orchestrator_endpoints(["192.168.1.61:50051,http://192.168.1.65:50051"]);

        assert!(discovered_orchestrator_admissible(
            &configured,
            "http://192.168.1.65:50051/",
            false
        ));
        assert!(discovered_orchestrator_admissible(
            &configured,
            "192.168.1.65:50051",
            false
        ));
        // A replicate run's loopback orchestrator on the same host.
        assert!(!discovered_orchestrator_admissible(
            &configured,
            "http://127.0.0.1:46995",
            false
        ));
        assert!(discovered_orchestrator_admissible(
            &configured,
            "http://127.0.0.1:46995",
            true
        ));
        // A worker given no orchestrator still relies on discovery.
        assert!(discovered_orchestrator_admissible(
            &[],
            "http://127.0.0.1:46995",
            false
        ));
    }

    #[test]
    fn orchestrator_endpoints_are_normalized_and_deduplicated_in_order() {
        let endpoints = merge_orchestrator_endpoints([
            "qc01:50051, http://spirit:32051",
            "http://qc01:50051;https://edge.example:443/",
        ]);

        assert_eq!(
            endpoints,
            vec![
                "http://qc01:50051",
                "http://spirit:32051",
                "https://edge.example:443",
            ]
        );
    }

    #[test]
    fn discovery_targets_keep_broadcast_and_add_unicast_hosts() {
        let targets =
            discovery_target_tokens(Some("192.168.1.60,udp://192.168.1.62:51000 192.168.1.60"));

        assert_eq!(
            targets,
            vec![
                "255.255.255.255:50050",
                "127.0.0.1:50050",
                "192.168.1.60:50050",
                "192.168.1.62:51000",
            ]
        );
    }

    #[test]
    fn combined_networks_prefer_related_primary_node() {
        let mut deployments = HashMap::new();
        deployments.insert(
            "vision".to_string(),
            DeploymentConfig {
                combined_group: Some("ensemble-a".to_string()),
                ..DeploymentConfig::default()
            },
        );
        deployments.insert(
            "motor".to_string(),
            DeploymentConfig {
                combined_group: Some("ensemble-a".to_string()),
                ..DeploymentConfig::default()
            },
        );
        let primary_nodes = HashMap::from([("vision".to_string(), "node-b".to_string())]);
        let chosen = choose_single_node_target(
            "motor",
            &[("node-a".to_string(), 2.0), ("node-b".to_string(), 1.0)],
            deployments.get("motor").unwrap(),
            &deployments,
            &primary_nodes,
        );
        assert_eq!(chosen.as_deref(), Some("node-b"));
    }

    #[test]
    fn federated_networks_avoid_related_primary_node_when_possible() {
        let mut deployments = HashMap::new();
        deployments.insert(
            "client-a".to_string(),
            DeploymentConfig {
                federation_group: Some("fed-a".to_string()),
                ..DeploymentConfig::default()
            },
        );
        deployments.insert(
            "client-b".to_string(),
            DeploymentConfig {
                federation_group: Some("fed-a".to_string()),
                ..DeploymentConfig::default()
            },
        );
        let primary_nodes = HashMap::from([("client-a".to_string(), "node-a".to_string())]);
        let chosen = choose_single_node_target(
            "client-b",
            &[("node-a".to_string(), 4.0), ("node-b".to_string(), 2.0)],
            deployments.get("client-b").unwrap(),
            &deployments,
            &primary_nodes,
        );
        assert_eq!(chosen.as_deref(), Some("node-b"));
    }

    #[test]
    fn node_scope_disables_cross_node_sharding() {
        let deployment = DeploymentConfig {
            modes: vec![
                crate::deployment::ExecutionMode::Distributed,
                crate::deployment::ExecutionMode::Sharded,
            ],
            scope: crate::deployment::ExecutionScope::Node,
            ..DeploymentConfig::default()
        };

        assert!(!should_shard_across_nodes(&deployment));
    }

    #[test]
    fn desired_shards_limits_target_nodes() {
        let deployments = HashMap::from([(
            "vision".to_string(),
            DeploymentConfig {
                modes: vec![
                    crate::deployment::ExecutionMode::Distributed,
                    crate::deployment::ExecutionMode::Sharded,
                ],
                desired_shards: 2,
                ..DeploymentConfig::default()
            },
        )]);

        let selected = limit_target_nodes_for_deployment(
            "vision",
            &[
                ("node-a".to_string(), 1.0),
                ("node-b".to_string(), 2.0),
                ("node-c".to_string(), 3.0),
            ],
            deployments.get("vision").unwrap(),
            &deployments,
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
        );

        assert_eq!(
            selected,
            vec![("node-c".to_string(), 3.0), ("node-b".to_string(), 2.0),]
        );
    }

    #[test]
    fn ipc_owner_is_retained_when_policy_truncates_targets() {
        let mut selected = vec![
            ("worker-02".to_string(), 3.0),
            ("worker-01".to_string(), 2.0),
        ];
        let capacities = HashMap::from([
            ("ipc".to_string(), 0.5),
            ("worker-01".to_string(), 2.0),
            ("worker-02".to_string(), 3.0),
        ]);

        prioritize_ipc_node(&mut selected, "ipc", &capacities);

        assert_eq!(selected[0], ("ipc".to_string(), 0.5));
        assert_eq!(selected.len(), 2);
        assert!(!selected.iter().any(|(node_id, _)| node_id == "worker-01"));

        let assignments = build_sharded_node_assignments_preferred(&selected, 1, Some("ipc"));
        assert_eq!(assignments[0].0, "ipc");
    }

    #[tokio::test]
    async fn sharded_rebalance_expands_beyond_existing_affinity() {
        let node = DistributedNode::new("orch".to_string(), true);
        {
            let mut state = node.state.write().await;
            for node_id in ["node-a", "node-b", "node-c"] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        active_networks: (node_id == "node-a")
                            .then(|| vec!["shared".to_string()])
                            .unwrap_or_default(),
                        stable_executors: Vec::new(),
                        stable_executor_capabilities: Vec::new(),
                        ..Default::default()
                    },
                );
            }
            state.network_registry.insert(
                "shared".to_string(),
                proto::NetworkStatus {
                    network_id: "shared".to_string(),
                    num_layers: 3,
                    distribution: HashMap::from([(
                        "node-a".to_string(),
                        LayerRange {
                            layers: vec![0, 1, 2],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    )]),
                    ..Default::default()
                },
            );
        }

        node.rebalance_networks().await;

        let state = node.state.read().await;
        let distribution = &state
            .network_registry
            .get("shared")
            .expect("network retained")
            .distribution;
        assert_eq!(distribution.len(), 3);
        assert!(distribution.contains_key("node-a"));
        assert!(distribution.contains_key("node-b"));
        assert!(distribution.contains_key("node-c"));
        let expected_fingerprints = state
            .network_expected_load_fingerprints
            .get("shared")
            .expect("scheduler records the expected load for every assigned worker");
        assert_eq!(
            expected_fingerprints.keys().collect::<HashSet<_>>(),
            distribution.keys().collect::<HashSet<_>>()
        );
    }

    #[tokio::test]
    async fn sharded_rebalance_replaces_a_primary_that_no_longer_hosts_the_network() {
        let node = DistributedNode::new("orch".to_string(), true);
        {
            let mut state = node.state.write().await;
            for (node_id, active_networks) in [
                ("sm00", Vec::new()),
                ("qc02", vec!["celegans_01".to_string()]),
                ("qc04", vec!["celegans_01".to_string()]),
            ] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        active_networks,
                        stable_executors: Vec::new(),
                        stable_executor_capabilities: Vec::new(),
                        ..Default::default()
                    },
                );
            }
            state.network_registry.insert(
                "celegans_01".to_string(),
                proto::NetworkStatus {
                    network_id: "celegans_01".to_string(),
                    num_layers: 3,
                    distribution: HashMap::from([(
                        "sm00".to_string(),
                        LayerRange {
                            layers: vec![0, 1, 2],
                            layer_neuron_counts: HashMap::from([(0, 24), (1, 32), (2, 96)]),
                            backup_layers: Vec::new(),
                        },
                    )]),
                    ..Default::default()
                },
            );
        }

        node.rebalance_networks().await;

        let state = node.state.read().await;
        let distribution = &state
            .network_registry
            .get("celegans_01")
            .expect("network retained")
            .distribution;
        assert!(!distribution.contains_key("sm00"));
        assert!(!distribution.is_empty());
        assert!(
            distribution
                .keys()
                .all(|node_id| node_id == "qc02" || node_id == "qc04")
        );
        assert!(
            distribution
                .values()
                .any(|assignment| assignment.layers.contains(&0))
        );
    }

    #[tokio::test]
    async fn sharded_rebalance_lets_a_just_assigned_primary_finish_loading() {
        let node = DistributedNode::new("orch".to_string(), true);
        {
            let mut state = node.state.write().await;
            for (node_id, active_networks) in [
                ("sm00", Vec::new()),
                ("qc02", vec!["celegans_01".to_string()]),
                ("qc04", vec!["celegans_01".to_string()]),
            ] {
                state.nodes.insert(
                    node_id.to_string(),
                    NodeStatus {
                        node_id: node_id.to_string(),
                        address: format!("{node_id}:50051"),
                        resources: Some(Resources::default()),
                        active_networks,
                        stable_executors: Vec::new(),
                        stable_executor_capabilities: Vec::new(),
                        ..Default::default()
                    },
                );
            }
            state.network_registry.insert(
                "celegans_01".to_string(),
                proto::NetworkStatus {
                    network_id: "celegans_01".to_string(),
                    num_layers: 3,
                    distribution: HashMap::from([(
                        "sm00".to_string(),
                        LayerRange {
                            layers: vec![0, 1, 2],
                            layer_neuron_counts: HashMap::from([(0, 24), (1, 32), (2, 96)]),
                            backup_layers: Vec::new(),
                        },
                    )]),
                    ..Default::default()
                },
            );
            // The previous pass made sm00 the primary a moment ago; its
            // LoadNetwork is still being applied.
            state.primary_assigned_at.insert(
                "celegans_01".to_string(),
                ("sm00".to_string(), std::time::Instant::now()),
            );
        }

        node.rebalance_networks().await;

        let state = node.state.read().await;
        let distribution = &state
            .network_registry
            .get("celegans_01")
            .expect("network retained")
            .distribution;
        assert!(
            distribution
                .get("sm00")
                .is_some_and(|assignment| assignment.layers.contains(&0)),
            "a primary still inside its load grace keeps its layers: {distribution:?}"
        );
    }

    #[test]
    fn sharded_rebalance_rebuilds_when_a_new_target_joins() {
        let previous = HashMap::from([
            (
                "node-a".to_string(),
                LayerRange {
                    layers: vec![0, 1],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![2, 3],
                },
            ),
            (
                "node-b".to_string(),
                LayerRange {
                    layers: vec![2, 3],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![0, 1],
                },
            ),
        ]);
        let eligible = HashSet::from([
            "node-a".to_string(),
            "node-b".to_string(),
            "node-c".to_string(),
        ]);

        assert_eq!(
            preserve_sharded_node_assignments(&previous, &eligible, 4),
            None,
            "a newly eligible target must trigger expansion of the sharded assignment"
        );
    }

    #[test]
    fn tiny_networks_keep_partial_views_when_targets_exceed_layers() {
        let assignments = build_sharded_node_assignments(
            &[
                ("node-b".to_string(), 2.0),
                ("node-c".to_string(), 1.0),
                ("node-a".to_string(), 3.0),
            ],
            2,
        );

        assert_eq!(
            assignments,
            vec![
                ("node-a".to_string(), vec![0], vec![1]),
                ("node-b".to_string(), vec![1], vec![0]),
            ]
        );
    }

    #[test]
    fn selected_workers_get_warm_copies_when_layers_are_fewer_than_targets() {
        let mut assignments = vec![("node-a".to_string(), vec![0], Vec::new())];
        let targets = vec![
            ("node-a".to_string(), 3.0),
            ("node-b".to_string(), 2.0),
            ("node-c".to_string(), 1.0),
        ];

        ensure_selected_targets_represented(&mut assignments, &targets, 1);

        assert_eq!(
            assignments,
            vec![
                ("node-a".to_string(), vec![0], Vec::new()),
                ("node-b".to_string(), Vec::new(), vec![0]),
                ("node-c".to_string(), Vec::new(), vec![0]),
            ]
        );
    }

    #[test]
    fn runner_projection_range_excludes_warm_backup_layers() {
        assert_eq!(layer_range_for_active_layers(&[1]), Some(1usize..2usize));
        assert_eq!(
            layer_range_for_active_layers(&[0, 1, 2, 3, 4, 5, 6]),
            Some(0usize..7usize)
        );
        assert_eq!(layer_range_for_active_layers(&[]), None);
    }

    #[test]
    fn healthy_sharded_assignment_is_preserved_during_telemetry_churn() {
        let previous = HashMap::from([
            (
                "ipc".to_string(),
                LayerRange {
                    layers: vec![0],
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: Vec::new(),
                },
            ),
            (
                "worker-01".to_string(),
                LayerRange {
                    layers: Vec::new(),
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![0],
                },
            ),
            (
                "worker-02".to_string(),
                LayerRange {
                    layers: Vec::new(),
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: vec![0],
                },
            ),
        ]);
        let eligible = HashSet::from([
            "ipc".to_string(),
            "worker-01".to_string(),
            "worker-02".to_string(),
        ]);

        assert_eq!(
            preserve_sharded_node_assignments(&previous, &eligible, 1),
            Some(vec![
                ("ipc".to_string(), vec![0], Vec::new()),
                ("worker-01".to_string(), Vec::new(), vec![0]),
                ("worker-02".to_string(), Vec::new(), vec![0]),
            ])
        );
    }

    #[test]
    fn backup_ranges_use_a_distinct_node_when_one_is_available() {
        let assignments = build_sharded_node_assignments(
            &[("node-a".to_string(), 4.0), ("node-b".to_string(), 2.0)],
            2,
        );

        let active_owner_by_layer: HashMap<u32, &str> = assignments
            .iter()
            .flat_map(|(node, active, _)| active.iter().map(move |layer| (*layer, node.as_str())))
            .collect();
        for (node, _, backups) in &assignments {
            for layer in backups {
                assert_ne!(
                    active_owner_by_layer.get(layer).copied(),
                    Some(node.as_str()),
                    "backup layer {layer} must not share its active node"
                );
            }
        }
        assert_eq!(hosted_layers_for_assignment(&[0], &[1]), vec![0, 1]);
    }

    #[test]
    fn managed_spike_batches_publish_active_layers_not_warm_backups() {
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 2;
        config.num_output_neurons = 1;
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let model = NeuronModel::Lif;
        let learning = Learning::Stdp;
        let runner = Runner::new(lif.clone(), stdp.clone(), config.clone(), model, learning);
        let mut network = ManagedNetwork::new(
            "sharded-spikes".to_owned(),
            runner,
            config,
            model,
            learning,
            lif,
            stdp,
        );
        network.assigned_layers = vec![0];
        network.redundant_layers = vec![1];
        network.runner.last_spk_h[0][0] = 1;
        network.runner.last_spk_h[1][1] = 1;

        let batches = managed_spike_batches(&network, 42);

        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].layer_index, 0);
        assert_eq!(batches[0].step_index, 42);
        assert_eq!(batches[0].spike_indices, vec![0]);
    }

    #[tokio::test]
    async fn active_layer_spike_batch_reaches_the_next_layer_owner() {
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 2;
        config.num_output_neurons = 1;
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let model = NeuronModel::Lif;
        let learning = Learning::Stdp;

        let source_runner = Runner::new(lif.clone(), stdp.clone(), config.clone(), model, learning);
        let mut source = ManagedNetwork::new(
            "sharded-spikes".to_owned(),
            source_runner,
            config.clone(),
            model,
            learning,
            lif.clone(),
            stdp.clone(),
        );
        source.assigned_layers = vec![0];
        source.redundant_layers = vec![1];
        source.runner.last_spk_h[0][1] = 1;

        let mut target_runner =
            Runner::new(lif.clone(), stdp.clone(), config.clone(), model, learning);
        target_runner.layer_range = Some(1..2);
        let mut target = ManagedNetwork::new(
            "sharded-spikes".to_owned(),
            target_runner,
            config,
            model,
            learning,
            lif,
            stdp,
        );
        target.assigned_layers = vec![1];
        target.redundant_layers = vec![0];

        let source_batches = managed_spike_batches(&source, 42);
        assert_eq!(source_batches.len(), 1);
        assert_eq!(source_batches[0].layer_index, 0);

        let node = DistributedNode::new("native-next".to_owned(), false);
        node.state
            .write()
            .await
            .insert_managed_network("sharded-spikes".to_owned(), target);
        node.handle_incoming_spike_batch(source_batches[0].clone(), None)
            .await;

        let state = node.state.read().await;
        let network = state.networks.get("sharded-spikes").expect("loaded target");
        let mut network = network.write().await;
        // The batch is staged for the worker's next step. A snapshot export
        // includes it; the channel state a durable step commits does not (it
        // belongs to the next step).
        let decode = |json: String| -> ManagedChannelState {
            serde_json::from_str(&json).expect("channel state json")
        };
        let exported = decode(local_channel_state_json(&network).expect("export"));
        assert_eq!(exported.remote_spikes_fwd.get(&0), Some(&vec![0, 1]));
        assert_eq!(exported.remote_spike_steps_fwd.get(&0), Some(&42));
        let committed =
            decode(local_channel_state_json_after_sensory_step(&network, None).expect("commit"));
        assert!(committed.remote_spikes_fwd.is_empty());
        assert!(committed.remote_spike_steps_fwd.is_empty());
        network.admit_staged_ingress();
        assert_eq!(network.remote_spikes_fwd.get(&0), Some(&vec![0, 1]));
        assert_eq!(network.remote_spike_steps_fwd.get(&0), Some(&42));
    }

    /// A long step holds the Runner lock; the receive path must stage the
    /// boundary spikes of that (and every other) network without waiting
    /// for it, and the next step must apply them with the old admission
    /// rules: newest step wins, stale batches are dropped.
    #[tokio::test]
    async fn spike_batches_are_admitted_while_a_step_holds_the_network_lock() {
        let config = NetworkConfig {
            num_sensory_neurons: 2,
            num_hidden_layers: 2,
            num_hidden_per_layer_initial: 2,
            num_output_neurons: 1,
            ..Default::default()
        };
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let (model, learning) = (NeuronModel::Lif, Learning::Stdp);
        let mut runner = Runner::new(lif, stdp, config.clone(), model, learning);
        runner.layer_range = Some(1..2);
        let mut target = ManagedNetwork::new(
            "locked-brain".to_owned(),
            runner,
            config,
            model,
            learning,
            lif,
            stdp,
        );
        target.assigned_layers = vec![1];
        target.remote_spike_steps_fwd.insert(0, 40);

        let node = DistributedNode::new("receiver".to_owned(), false);
        node.state
            .write()
            .await
            .insert_managed_network("locked-brain".to_owned(), target);
        let net_arc = node
            .state
            .read()
            .await
            .networks
            .get("locked-brain")
            .cloned()
            .expect("network");
        let batch = |step: i64, active: u32| SpikeBatch {
            network_id: "locked-brain".to_owned(),
            layer_index: 0,
            step_index: step,
            spike_indices: vec![active],
            is_backward: false,
            aer_payload: Vec::new(),
            aer_base: 0,
            membrane_v: Vec::new(),
        };

        // Model a long biological step: the worker owns the Runner lock.
        let step_guard = net_arc.write().await;
        for (step, active) in [(41, 0), (43, 1), (42, 0), (39, 0)] {
            tokio::time::timeout(
                Duration::from_millis(250),
                node.handle_incoming_spike_batch(batch(step, active), None),
            )
            .await
            .expect("spike reception must not wait for a running step");
        }
        drop(step_guard);

        let mut network = net_arc.write().await;
        assert!(
            network.remote_spikes_fwd.is_empty(),
            "staged spikes are applied by the next step, not by the receiver"
        );
        network.admit_staged_ingress();
        assert_eq!(network.remote_spikes_fwd.get(&0), Some(&vec![0, 1]));
        assert_eq!(network.remote_spike_steps_fwd.get(&0), Some(&43));
        network.admit_staged_ingress();
        assert_eq!(
            network.remote_spike_steps_fwd.get(&0),
            Some(&43),
            "the mailbox is drained by one step"
        );

        // A batch older than the last applied step is still dropped.
        drop(network);
        node.handle_incoming_spike_batch(batch(42, 0), None).await;
        let mut network = net_arc.write().await;
        network.admit_staged_ingress();
        assert_eq!(network.remote_spikes_fwd.get(&0), Some(&vec![0, 1]));
        assert_eq!(network.remote_spike_steps_fwd.get(&0), Some(&43));

        // A channel reset discards batches staged before it.
        drop(network);
        node.handle_incoming_spike_batch(batch(44, 0), None).await;
        let mut network = net_arc.write().await;
        apply_control_to_managed_network(&mut network, proto::control_update::Action::Stop);
        network.admit_staged_ingress();
        assert!(network.remote_spikes_fwd.is_empty());
    }

    /// The orchestrator relays received batches to the network's other
    /// shards off the receive loop, through one queue per target: a peer
    /// that never answers must not stall the stream, nor delay or drop the
    /// batches of a healthy peer. Waiting batches coalesce to the newest per
    /// channel and each target receives them in order.
    #[tokio::test]
    async fn orchestrator_relays_spikes_without_blocking_the_receive_loop() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphicServer;
        use tokio_stream::wrappers::TcpListenerStream;

        // A healthy worker hosting the network, served over gRPC.
        let healthy = DistributedNode::new("healthy-worker".to_owned(), false);
        let config = NetworkConfig::default();
        healthy.state.write().await.insert_managed_network(
            "relay-brain".to_owned(),
            ManagedNetwork::new(
                "relay-brain".to_owned(),
                Runner::new(
                    LIFParams::default(),
                    STDPParams::default(),
                    config.clone(),
                    NeuronModel::Lif,
                    Learning::Stdp,
                ),
                config,
                NeuronModel::Lif,
                Learning::Stdp,
                LIFParams::default(),
                STDPParams::default(),
            ),
        );
        let healthy_mailbox = healthy
            .state
            .read()
            .await
            .sensory_ingress_mailboxes
            .get("relay-brain")
            .cloned()
            .expect("healthy mailbox");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind healthy worker");
        let healthy_address = format!("http://{}", listener.local_addr().expect("address"));
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let healthy_for_server = healthy.clone();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(DistributedNeuromorphicServer::new(healthy_for_server))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve healthy worker");
        });
        // Accepts TCP (kernel backlog) but never speaks HTTP/2.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind silent peer");
        let silent_address = format!("http://{}", silent.local_addr().expect("silent address"));

        let node = DistributedNode::new("orchestrator".to_owned(), true);
        {
            let mut state = node.state.write().await;
            state
                .peers
                .insert("silent-worker".to_owned(), silent_address);
            state
                .peers
                .insert("healthy-worker".to_owned(), healthy_address);
            let assignment = LayerRange {
                layers: vec![1],
                ..Default::default()
            };
            state.network_registry.insert(
                "relay-brain".to_owned(),
                NetworkStatus {
                    distribution: HashMap::from([
                        ("silent-worker".to_owned(), assignment.clone()),
                        ("healthy-worker".to_owned(), assignment),
                    ]),
                    ..Default::default()
                },
            );
        }
        let batch = |step: i64| SpikeBatch {
            network_id: "relay-brain".to_owned(),
            layer_index: 0,
            step_index: step,
            spike_indices: vec![(step % 2) as u32],
            is_backward: false,
            aer_payload: Vec::new(),
            aer_base: 0,
            membrane_v: Vec::new(),
        };

        // Far more batches than a shared relay budget could hold while the
        // silent peer ties it up. A receive loop that waited on the silent
        // peer would take the whole burst timeout on every call, so no call
        // may reach it. Calls are normally far under 40 ms; a loaded CI
        // runner can deschedule the test thread, so a few (1 %) may exceed
        // that without the loop having blocked.
        let mut slow_calls = 0usize;
        for step in 1..=300 {
            let started = std::time::Instant::now();
            node.handle_incoming_spike_batch(batch(step), None).await;
            let elapsed = started.elapsed();
            assert!(
                elapsed < spike_burst_timeout(),
                "the receive loop returned after {:?}; burst forwarding to a silent peer waits up to {:?}",
                elapsed,
                spike_burst_timeout()
            );
            if elapsed >= Duration::from_millis(40) {
                slow_calls += 1;
            }
            assert!(
                slow_calls <= 3,
                "{slow_calls} receive-loop calls took 40 ms or more (latest {elapsed:?}); \
                 burst forwarding to a silent peer waits up to {:?}",
                spike_burst_timeout()
            );
        }

        // The healthy peer receives the newest batch, in order, while the
        // silent peer is still stuck.
        let newest_at_healthy = || {
            lock_external_sensory_ingress(&healthy_mailbox)
                .remote_layers
                .batches
                .get(&(false, 0))
                .map(|(_, batch)| batch.step_index)
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while newest_at_healthy() != Some(300) {
            assert!(
                std::time::Instant::now() < deadline,
                "healthy peer still at {:?}",
                newest_at_healthy()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        {
            let queues = node.spike_relay_queues.lock().expect("relay queues");
            let silent_queue = queues
                .get("silent-worker")
                .expect("the silent peer's queue is still draining");
            assert!(
                silent_queue
                    .networks
                    .get("relay-brain")
                    .is_none_or(|staged| staged.batches.len() <= 1),
                "waiting relays coalesce to the newest batch per channel"
            );
        }
        assert_eq!(
            node.spike_relays_dropped
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );

        // The relay holds a persistent stream open; do not wait for a
        // graceful shutdown.
        drop(shutdown_tx);
        server.abort();
        drop(silent);
    }

    /// Graded (non-spiking) cells release transmitter as a function of
    /// voltage, so a boundary layer containing them carries its membrane
    /// voltages; the receiving shard admits them with the layer's spikes.
    #[cfg(feature = "growth3d")]
    #[tokio::test]
    async fn graded_boundary_layer_carries_membrane_voltages() {
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 3;
        config.num_output_neurons = 1;
        config.growth_enabled = false;
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let (model, learning) = (NeuronModel::Aarnn, Learning::Aarnn);
        let managed = |config: &NetworkConfig, range, active: u32| {
            let mut runner =
                Runner::new(lif.clone(), stdp.clone(), config.clone(), model, learning);
            runner.layer_range = Some(range);
            // Untyped cells take the network-wide biology.
            for layer in runner.topo.layers.iter_mut() {
                for node in layer.iter_mut() {
                    node.type_name = None;
                }
            }
            runner.sync_bio_from_topo();
            let mut net = ManagedNetwork::new(
                "graded-shards".to_owned(),
                runner,
                config.clone(),
                model,
                learning,
                lif.clone(),
                stdp.clone(),
            );
            net.assigned_layers = vec![active];
            net
        };

        let spiking = managed(&config, 0..1, 0);
        let batches = managed_spike_batches(&spiking, 7);
        assert!(
            batches[0].membrane_v.is_empty(),
            "spiking layers send spikes only"
        );

        config.aarnn_bio.graded_enabled = true;
        let mut source = managed(&config, 0..1, 0);
        assert!(source.runner.layer_boundary_carries_membrane(0));
        let v: Vec<f64> = (0..source.runner.v_h[0].len())
            .map(|j| -60.0 + j as f64 * 2.5)
            .collect();
        source.runner.v_h[0].assign(&ndarray::Array1::from_vec(v.clone()));
        let batches = managed_spike_batches(&source, 7);
        assert_eq!(
            crate::layer_shard::decode_membrane_v(&batches[0].membrane_v, v.len()),
            Some(v.clone())
        );

        let target = managed(&config, 1..2, 1);
        let node = DistributedNode::new("graded-next".to_owned(), false);
        node.state
            .write()
            .await
            .insert_managed_network("graded-shards".to_owned(), target);
        node.handle_incoming_spike_batch(batches[0].clone(), None)
            .await;
        let state = node.state.read().await;
        let network = state.networks.get("graded-shards").expect("loaded target");
        let mut network = network.write().await;
        network.admit_staged_ingress();
        assert_eq!(network.remote_membrane_v.get(&0), Some(&v));

        // The upstream layer is admitted during the step at its own position.
        let spikes = network.remote_spikes_fwd.remove(&0).expect("spikes");
        let membrane = network.remote_membrane_v.remove(&0);
        network
            .runner
            .stage_remote_layer(0, &spikes, membrane.as_deref());
        network.runner.step(None);
        assert_eq!(network.runner.v_h[0].to_vec(), v);
    }

    #[test]
    fn every_active_layer_gets_one_backup_with_two_eligible_targets() {
        let assignments = build_sharded_node_assignments(
            &[("qc01".to_string(), 4.0), ("spirit".to_string(), 1.0)],
            7,
        );

        let active_layers: HashSet<u32> = assignments
            .iter()
            .flat_map(|(_, active, _)| active.iter().copied())
            .collect();
        let backup_layers: HashSet<u32> = assignments
            .iter()
            .flat_map(|(_, _, backups)| backups.iter().copied())
            .collect();

        assert_eq!(active_layers, (0..7).collect());
        assert_eq!(backup_layers, active_layers);
        for (node, active, backups) in &assignments {
            assert!(
                active.is_empty() || !backups.is_empty(),
                "active node {node} must have a backup destination"
            );
            assert!(
                active.iter().all(|layer| !backups.contains(layer)),
                "node {node} cannot be both active and backup owner for one layer"
            );
        }
    }

    #[test]
    fn hierarchical_planner_gives_a_single_node_no_local_backup() {
        // Cluster test 28 Nov 2026: a single-layer network placed while one
        // worker was registered got layers [0] with redundant [0]. The worker
        // then owned no active layer, so no sensory or output stage.
        let known_counts = HashMap::from([(0u32, 143u64)]);
        let (assignments, _) = plan_active_layer_assignments(
            "single-layer",
            "node-a",
            1,
            "{}",
            &known_counts,
            &[("node-a".to_string(), 4.0)],
            &HashMap::new(),
            &HashMap::new(),
        )
        .expect("the planner places a single layer on a single node");

        assert_eq!(
            assignments,
            vec![("node-a".to_string(), vec![0], Vec::new())]
        );
    }

    /// The shared brain's layout at 18:00 UTC on 2 Dec 2026: growth had put
    /// 3,490 of the 3,859 neurons into one region of layer 1.
    fn recorded_shared_brain_layout() -> (
        BTreeMap<u32, u64>,
        Vec<crate::hierarchical_sharding::PhysicalNeuronLocation>,
    ) {
        use crate::hierarchical_sharding::PhysicalNeuronLocation;
        let regions: [(u32, &str, u64); 4] = [
            (0, "Left Cortex", 252),
            (0, "Cerebellum", 4),
            (1, "Right Cortex", 3_490),
            (1, "Cerebellum", 113),
        ];
        let mut counts = BTreeMap::<u32, u64>::new();
        let mut locations = Vec::new();
        for (layer, region, neurons) in regions {
            let next = counts.entry(layer).or_default();
            for index in *next..*next + neurons {
                locations.push(PhysicalNeuronLocation {
                    layer,
                    index,
                    x: None,
                    y: None,
                    z: None,
                    region_label: Some(region.to_owned()),
                });
            }
            *next += neurons;
        }
        (counts, locations)
    }

    fn seven_equal_hosts() -> Vec<(String, f32)> {
        (0..7).map(|index| (format!("node-{index}"), 1.0)).collect()
    }

    #[test]
    fn hierarchical_planner_places_one_populous_region_without_falling_back() {
        use crate::hierarchical_sharding::{
            AREA_LAYER_UNIT_MAX_NEURONS, NeuralUnit, NeuralUnitKind, area_layer_units,
        };
        let (counts, locations) = recorded_shared_brain_layout();
        let known_counts = counts
            .iter()
            .map(|(&l, &c)| (l, c))
            .collect::<HashMap<_, _>>();

        // Whole-region units, as planned before units were bounded: the
        // headroom must still let latency-first packing place every one.
        let whole_regions = locations
            .iter()
            .fold(
                BTreeMap::<(u32, String), u64>::new(),
                |mut acc, location| {
                    *acc.entry((
                        location.layer,
                        location.region_label.clone().unwrap_or_default(),
                    ))
                    .or_default() += 1;
                    acc
                },
            )
            .into_iter()
            .enumerate()
            .map(|(index, ((layer, region), neurons))| NeuralUnit {
                network_id: "shared".to_owned(),
                area_id: index as u64 + 1,
                area_label: region,
                layer,
                neuron_id: crate::deterministic::NeuronId::new(index as u64 + 1).unwrap(),
                kind: NeuralUnitKind::AreaLayerAggregate,
                work_units: neurons,
                state_bytes: neurons * 8,
            })
            .collect::<Vec<_>>();
        assert!(
            plan_active_layer_assignments_for_units(
                "shared",
                "node-0",
                2,
                whole_regions,
                &known_counts,
                &seven_equal_hosts(),
                &HashMap::new(),
                &HashMap::new(),
            )
            .is_some(),
            "a region larger than the sub-shard target must not force the fallback"
        );

        // The units the runtime now builds are bounded and still cover every
        // neuron exactly once.
        let units = area_layer_units("shared", &counts, &locations, 8);
        assert!(
            units
                .iter()
                .all(|unit| unit.work_units <= AREA_LAYER_UNIT_MAX_NEURONS)
        );
        assert_eq!(
            units.iter().map(|unit| unit.work_units).sum::<u64>(),
            counts.values().sum::<u64>()
        );
        let (assignments, telemetry) = plan_active_layer_assignments_for_units(
            "shared",
            "node-0",
            2,
            units,
            &known_counts,
            &seven_equal_hosts(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .expect("bounded units place without the fallback");
        let mut assigned = assignments
            .iter()
            .flat_map(|(_, layers, _)| layers.iter().copied())
            .collect::<Vec<_>>();
        assigned.sort_unstable();
        assigned.dedup();
        assert_eq!(assigned, vec![0, 1]);
        assert!(!telemetry.is_empty());
    }

    #[test]
    fn a_newly_assigned_primary_is_loading_not_stale_until_the_grace_ends() {
        // 2 Dec 2026: qc01 needs about 7 s to load the shared brain, while
        // other workers' topology heartbeats re-ran placement within that
        // window. Treating the loading primary as stale unloaded it every pass.
        let assigned_at = std::time::Instant::now();
        let assigned = ("tenant-aarnn-qc01".to_owned(), assigned_at);
        let grace = Duration::from_secs(60);
        let active = vec!["native-qc00".to_owned(), "native-sm01".to_owned()];

        assert!(primary_owner_missing_from_network_affinity(
            Some("tenant-aarnn-qc01"),
            &active
        ));
        assert!(primary_still_loading(
            Some(&assigned),
            Some("tenant-aarnn-qc01"),
            assigned_at + Duration::from_secs(7),
            grace,
        ));
        assert!(!primary_still_loading(
            Some(&assigned),
            Some("tenant-aarnn-qc01"),
            assigned_at + Duration::from_secs(61),
            grace,
        ));
        assert!(!primary_still_loading(
            Some(&assigned),
            Some("native-qc00"),
            assigned_at + Duration::from_secs(7),
            grace,
        ));
        assert!(!primary_still_loading(
            None,
            Some("tenant-aarnn-qc01"),
            assigned_at,
            grace,
        ));
    }

    #[test]
    fn a_single_eligible_node_does_not_get_a_fake_local_backup() {
        let assignments = build_sharded_node_assignments(&[("node-a".to_string(), 4.0)], 2);

        assert_eq!(
            assignments,
            vec![("node-a".to_string(), vec![0, 1], Vec::new())]
        );
    }

    #[test]
    fn saturated_nodes_are_skipped_when_concurrency_limit_is_hit() {
        let deployment = DeploymentConfig {
            max_concurrent_networks: 1,
            ..DeploymentConfig::default()
        };

        let selected = limit_target_nodes_for_deployment(
            "alpha",
            &[("node-a".to_string(), 4.0), ("node-b".to_string(), 2.0)],
            &deployment,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::from([
                ("node-a".to_string(), 1usize),
                ("node-b".to_string(), 0usize),
            ]),
            &HashSet::new(),
        );

        assert_eq!(selected, vec![("node-b".to_string(), 2.0)]);
    }

    #[test]
    fn autonomous_transition_scales_out_hot_networks() {
        let deployment = DeploymentConfig {
            modes: vec![crate::deployment::ExecutionMode::Individual],
            transition_policy: crate::deployment::DeploymentTransitionPolicy {
                allow_live_transition: true,
                autonomous: true,
                permitted_modes: vec![
                    crate::deployment::ExecutionMode::Individual,
                    crate::deployment::ExecutionMode::Sharded,
                ],
                target_step_time_ms: Some(5.0),
                ..crate::deployment::DeploymentTransitionPolicy::default()
            },
            ..DeploymentConfig::default()
        };
        let telemetry = DeploymentTelemetry {
            avg_step_time_ms: 8.5,
            max_step_time_ms: 9.0,
            active_nodes: 1,
            ..DeploymentTelemetry::default()
        };

        let (next, _reason) = maybe_autonomous_transition(&deployment, &telemetry, 4)
            .expect("hot network should scale out");

        assert!(next.has_mode(crate::deployment::ExecutionMode::Sharded));
        assert!(!next.has_mode(crate::deployment::ExecutionMode::Individual));
        assert_eq!(next.desired_shards, 2);
    }

    #[test]
    fn autonomous_transition_collapses_idle_networks() {
        let deployment = DeploymentConfig {
            modes: vec![
                crate::deployment::ExecutionMode::Distributed,
                crate::deployment::ExecutionMode::Sharded,
            ],
            desired_shards: 2,
            transition_policy: crate::deployment::DeploymentTransitionPolicy {
                allow_live_transition: true,
                autonomous: true,
                permitted_modes: vec![
                    crate::deployment::ExecutionMode::Individual,
                    crate::deployment::ExecutionMode::Sharded,
                ],
                target_step_time_ms: Some(10.0),
                ..crate::deployment::DeploymentTransitionPolicy::default()
            },
            ..DeploymentConfig::default()
        };
        let telemetry = DeploymentTelemetry {
            avg_step_time_ms: 2.0,
            max_step_time_ms: 2.5,
            active_nodes: 2,
            ..DeploymentTelemetry::default()
        };

        let (next, _reason) = maybe_autonomous_transition(&deployment, &telemetry, 4)
            .expect("idle network should scale in");

        assert!(!next.has_mode(crate::deployment::ExecutionMode::Sharded));
        assert!(next.has_mode(crate::deployment::ExecutionMode::Individual));
        assert_eq!(next.desired_shards, 1);
    }

    #[test]
    fn snapshot_with_network_config_replaces_config_without_losing_state() {
        let (current_cfg, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let original = crate::runner::decode_snapshot_with_profile_backfill(&snapshot_json)
            .expect("decode original snapshot");

        let mut requested_cfg = current_cfg.clone();
        requested_cfg
            .deployment
            .add_mode(crate::deployment::ExecutionMode::Sharded);
        requested_cfg.deployment.desired_shards = 2;
        requested_cfg.deployment.normalize();

        let refreshed =
            snapshot_with_network_config(&snapshot_json, &requested_cfg).expect("refresh snapshot");
        let updated = crate::runner::decode_snapshot_with_profile_backfill(&refreshed)
            .expect("decode updated snapshot");

        assert_eq!(updated.net.deployment, requested_cfg.deployment);
        assert_eq!(updated.w_in.data, original.w_in.data);
        assert_eq!(updated.w_out.data, original.w_out.data);
        assert_eq!(updated.t, original.t);
        assert_eq!(updated.t_ms, original.t_ms);
    }

    #[tokio::test]
    async fn manual_transition_payload_refresh_uses_live_snapshot_for_deployment_only_updates() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let original = crate::runner::decode_snapshot_with_profile_backfill(&snapshot_json)
            .expect("decode original snapshot");
        let current_from_payload =
            network_config_from_payload(&snapshot_json).expect("current config from snapshot");

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: snapshot_json.as_bytes().to_vec(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let mut state = node.state.write().await;
            state.network_registry.insert(
                "alpha".to_string(),
                NetworkStatus {
                    network_id: "alpha".to_string(),
                    distribution: HashMap::from([(
                        "orch".to_string(),
                        LayerRange {
                            layers: vec![0],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    )]),
                    num_layers: configured_execution_layer_count(&current_from_payload),
                    desired_aarnn_depth: 1,
                    config_json: snapshot_json.clone(),
                    neuron_model: "aarnn".to_string(),
                    learning_rule: "aarnn".to_string(),
                    playing: true,
                    ..Default::default()
                },
            );
            state
                .network_snapshots
                .insert("alpha".to_string(), snapshot_json.clone());
        }

        let mut requested_cfg = current_from_payload.clone();
        requested_cfg
            .deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        requested_cfg.deployment.combined_group = Some("ensemble-a".to_string());
        requested_cfg.deployment.normalize();
        let requested_payload =
            serde_json::to_string(&requested_cfg).expect("serialize requested config");

        assert!(network_config_shape_compatible(
            &current_from_payload,
            &requested_cfg
        ));
        let live_source = {
            let state = node.state.read().await;
            let net_status = state.network_registry.get("alpha").expect("network status");
            live_snapshot_source_for(&state, "alpha", &net_status.distribution)
                .expect("live snapshot source")
        };
        let live_snapshot = node
            .fetch_live_network_snapshot(&live_source)
            .await
            .expect("fetched live snapshot");
        assert!(snapshot_with_network_config(&live_snapshot, &requested_cfg).is_some());

        let refreshed = node
            .maybe_refresh_manual_transition_payload("alpha", &requested_payload)
            .await
            .expect("live deployment refresh");
        let updated = crate::runner::decode_snapshot_with_profile_backfill(&refreshed)
            .expect("decode refreshed snapshot");

        assert_eq!(updated.net.deployment, requested_cfg.deployment);
        assert_eq!(updated.w_in.data, original.w_in.data);
        assert_eq!(updated.w_out.data, original.w_out.data);
        assert_eq!(updated.t, original.t);
    }

    #[tokio::test]
    async fn manual_transition_payload_refresh_skips_structural_config_changes() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let current_from_payload =
            network_config_from_payload(&snapshot_json).expect("current config from snapshot");

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: snapshot_json.as_bytes().to_vec(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let mut state = node.state.write().await;
            state.network_registry.insert(
                "alpha".to_string(),
                NetworkStatus {
                    network_id: "alpha".to_string(),
                    distribution: HashMap::from([(
                        "orch".to_string(),
                        LayerRange {
                            layers: vec![0],
                            layer_neuron_counts: HashMap::new(),
                            backup_layers: Vec::new(),
                        },
                    )]),
                    num_layers: configured_execution_layer_count(&current_from_payload),
                    desired_aarnn_depth: 1,
                    config_json: snapshot_json.clone(),
                    neuron_model: "aarnn".to_string(),
                    learning_rule: "aarnn".to_string(),
                    playing: true,
                    ..Default::default()
                },
            );
            state
                .network_snapshots
                .insert("alpha".to_string(), snapshot_json.clone());
        }

        let mut requested_cfg = current_from_payload.clone();
        requested_cfg.num_hidden_layers = requested_cfg.num_hidden_layers.saturating_add(1);
        requested_cfg
            .deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        requested_cfg.deployment.combined_group = Some("ensemble-a".to_string());
        requested_cfg.deployment.normalize();
        let requested_payload =
            serde_json::to_string(&requested_cfg).expect("serialize requested config");

        assert!(
            node.maybe_refresh_manual_transition_payload("alpha", &requested_payload)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn manual_live_transition_requires_explicit_permission() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let current_cfg =
            network_config_from_payload(&snapshot_json).expect("current config from snapshot");

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: snapshot_json.as_bytes().to_vec(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let mut state = node.state.write().await;
            let mut status = NetworkStatus {
                network_id: "alpha".to_string(),
                distribution: HashMap::from([(
                    "orch".to_string(),
                    LayerRange {
                        layers: vec![0],
                        layer_neuron_counts: HashMap::new(),
                        backup_layers: Vec::new(),
                    },
                )]),
                num_layers: configured_execution_layer_count(&current_cfg),
                desired_aarnn_depth: 1,
                config_json: snapshot_json.clone(),
                neuron_model: "aarnn".to_string(),
                learning_rule: "aarnn".to_string(),
                playing: true,
                ..Default::default()
            };
            sync_network_status_deployment_from_payload(&mut status, &snapshot_json);
            state.network_registry.insert("alpha".to_string(), status);
            state
                .network_snapshots
                .insert("alpha".to_string(), snapshot_json.clone());
        }

        let mut requested_cfg = current_cfg.clone();
        requested_cfg
            .deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        requested_cfg.deployment.combined_group = Some("ensemble-a".to_string());
        requested_cfg.deployment.normalize();
        let requested_payload =
            serde_json::to_string(&requested_cfg).expect("serialize requested config");

        let err = node
            .update_network(Request::new(NetworkUpdateRequest {
                network_id: "alpha".to_string(),
                update: Some(proto::network_update_request::Update::Config(
                    ConfigUpdate {
                        config_json: requested_payload.into_bytes(),
                        neuron_model: "aarnn".to_string(),
                        learning_rule: "aarnn".to_string(),
                    },
                )),
            }))
            .await
            .expect_err("live transition should be rejected without permission");

        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        let state = node.state.read().await;
        let status = state.network_registry.get("alpha").expect("status");
        assert!(status.last_transition_reason.is_empty());
        assert!(state.last_deployment_transition.get("alpha").is_none());
    }

    #[tokio::test]
    async fn manual_live_transition_updates_status_when_permission_is_granted() {
        let node = DistributedNode::new("orch".to_string(), true);
        let (_, snapshot_json) =
            fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
                .expect("fresh snapshot");
        let current_cfg =
            network_config_from_payload(&snapshot_json).expect("current config from snapshot");

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: snapshot_json.as_bytes().to_vec(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        {
            let mut state = node.state.write().await;
            let mut status = NetworkStatus {
                network_id: "alpha".to_string(),
                distribution: HashMap::from([(
                    "orch".to_string(),
                    LayerRange {
                        layers: vec![0],
                        layer_neuron_counts: HashMap::new(),
                        backup_layers: Vec::new(),
                    },
                )]),
                num_layers: configured_execution_layer_count(&current_cfg),
                desired_aarnn_depth: 1,
                config_json: snapshot_json.clone(),
                neuron_model: "aarnn".to_string(),
                learning_rule: "aarnn".to_string(),
                playing: true,
                ..Default::default()
            };
            sync_network_status_deployment_from_payload(&mut status, &snapshot_json);
            state.network_registry.insert("alpha".to_string(), status);
            state
                .network_snapshots
                .insert("alpha".to_string(), snapshot_json.clone());
        }

        let mut requested_cfg = current_cfg.clone();
        requested_cfg
            .deployment
            .add_mode(crate::deployment::ExecutionMode::Combined);
        requested_cfg.deployment.combined_group = Some("ensemble-a".to_string());
        requested_cfg
            .deployment
            .transition_policy
            .allow_live_transition = true;
        requested_cfg.deployment.normalize();
        let requested_payload =
            serde_json::to_string(&requested_cfg).expect("serialize requested config");

        let response = node
            .update_network(Request::new(NetworkUpdateRequest {
                network_id: "alpha".to_string(),
                update: Some(proto::network_update_request::Update::Config(
                    ConfigUpdate {
                        config_json: requested_payload.into_bytes(),
                        neuron_model: "aarnn".to_string(),
                        learning_rule: "aarnn".to_string(),
                    },
                )),
            }))
            .await
            .expect("live transition should succeed with permission")
            .into_inner();

        assert!(response.success);
        let state = node.state.read().await;
        let status = state.network_registry.get("alpha").expect("status");
        assert!(status.live_transition_allowed);
        assert_eq!(status.last_transition_source, "manual");
        assert!(status.last_transition_ts_ms > 0);
        assert!(
            status
                .last_transition_reason
                .contains("manual deployment transition")
        );
        assert!(
            status
                .deployment_modes
                .iter()
                .any(|mode| mode == "combined")
        );
        assert!(state.last_deployment_transition.contains_key("alpha"));
    }

    #[test]
    fn external_telemetry_pressure_reduces_effective_capacity() {
        let baseline = Resources {
            capacity_score: 20.0,
            avg_step_time_ms: 5.0,
            ..Default::default()
        };
        let pressured = Resources {
            capacity_score: 20.0,
            avg_step_time_ms: 5.0,
            num_gpus: 2,
            telemetry_source: "http://127.0.0.1:48000/status".to_string(),
            telemetry_cpu_usage_pct: 91.0,
            telemetry_mem_used_pct: 88.0,
            telemetry_net_rx_bps: 125_000_000.0,
            telemetry_net_tx_bps: 110_000_000.0,
            telemetry_disk_used_pct: 93.0,
            telemetry_disk_read_bps: 180_000_000.0,
            telemetry_disk_write_bps: 175_000_000.0,
            telemetry_gpu_util_pct: 97.0,
            telemetry_gpu_temp_c: 84.0,
            telemetry_gpu_power_w: 540.0,
            telemetry_gpu_mem_used_pct: 96.0,
            telemetry_recent_action_count: 18,
            ..Default::default()
        };

        assert!(resource_external_pressure(&pressured) > 0.8);
        assert!(
            effective_capacity_score(&pressured, 10.0) < effective_capacity_score(&baseline, 10.0)
        );
    }

    #[tokio::test]
    async fn unload_network_command_removes_local_network() {
        let node = DistributedNode::new("test-node".to_string(), false);
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: Vec::new(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        assert!(node.state.read().await.networks.contains_key("alpha"));

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::UnloadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: Vec::new(),
            layers: Vec::new(),
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: String::new(),
            learning_rule: String::new(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        assert!(!node.state.read().await.networks.contains_key("alpha"));
    }

    #[tokio::test]
    async fn network_control_retries_after_cluster_state_lock_contention() {
        let node = DistributedNode::new("orchestrator-a".to_owned(), true);
        node.state.write().await.network_registry.insert(
            "audio-brain".to_owned(),
            NetworkStatus {
                network_id: "audio-brain".to_owned(),
                playing: false,
                ..Default::default()
            },
        );

        let state_guard = node.state.write().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let retry_node = node.clone();
        let retry = tokio::spawn(async move {
            let _ = started_tx.send(());
            retry_node
                .apply_network_control_with_retry(
                    "audio-brain",
                    proto::control_update::Action::Start,
                    Duration::from_secs(1),
                )
                .await
        });
        started_rx.await.expect("retry task started");
        tokio::task::yield_now().await;
        assert!(!retry.is_finished(), "the locked attempt must stay pending");

        drop(state_guard);
        retry
            .await
            .expect("join retry task")
            .expect("control applies after lock becomes available");
        assert!(
            node.state
                .read()
                .await
                .network_registry
                .get("audio-brain")
                .expect("network status")
                .playing
        );
    }

    #[tokio::test]
    async fn external_sensory_injection_is_shape_checked_and_admitted_once_without_runner_lock() {
        let node = DistributedNode::new("test-node".to_string(), true);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 1;
        config.num_output_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 4;
        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "alpha".to_string(),
            config_json: serde_json::to_string(&config)
                .expect("serialize test network config")
                .into_bytes(),
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        let (network, ingress) = {
            let state = node.state.read().await;
            (
                state.networks.get("alpha").expect("network loaded").clone(),
                state
                    .sensory_ingress_mailboxes
                    .get("alpha")
                    .expect("sensory ingress loaded")
                    .clone(),
            )
        };
        let mut locked_network = network.write().await;
        assert_eq!(locked_network.runner.net.num_sensory_neurons, 1);
        assert_eq!(locked_network.runner.net.num_output_neurons, 2);
        #[cfg(feature = "growth3d")]
        assert_eq!(locked_network.runner.target_num_sensory, 1);
        #[cfg(feature = "growth3d")]
        assert_eq!(locked_network.runner.target_num_output, 2);
        locked_network.playing = true;
        let sensory_len = locked_network.runner.net.num_sensory_neurons;
        lock_external_sensory_ingress(&ingress).sync_network_metadata(&locked_network);
        let spikes = vec![1i8; sensory_len];
        tokio::time::timeout(
            Duration::from_millis(250),
            node.inject_external_sensory_spikes("alpha", 7, &spikes),
        )
        .await
        .expect("sensory admission must not wait for a slow Runner step")
        .expect("single-neuron sensory frame admitted while Runner write lock is held");

        let ingress = lock_external_sensory_ingress(&ingress);
        assert_eq!(
            ingress
                .committed
                .as_ref()
                .map(|frame| frame.spikes.as_slice()),
            Some(spikes.as_slice()),
            "an acknowledged sensory frame stays in the bounded mailbox until a biological step consumes it"
        );
        drop(ingress);
        drop(locked_network);

        let error = node
            .inject_external_sensory_spikes("alpha", 8, &[1, 0])
            .await
            .expect_err("a frame wider than the single sensory input must be rejected");
        assert!(error.contains("width"));
    }

    #[tokio::test]
    async fn worker_reload_restores_explicit_biological_io_from_snapshot_and_reset() {
        let node = DistributedNode::new("test-node".to_string(), true);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 3;
        config.num_output_neurons = 2;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 4;

        // A fresh biological Runner has empty I/O matrices even though this
        // snapshot's config declares the external channels the network owns.
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            config.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        let mut snapshot = runner.snapshot();
        snapshot.net = config.clone();
        let snapshot_json = serde_json::to_vec(&snapshot).expect("serialize test snapshot");

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "snapshot-io".to_string(),
            config_json: snapshot_json,
            layers: vec![0],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_string(),
            learning_rule: "aarnn".to_string(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;

        let (network, ingress) = {
            let state = node.state.read().await;
            (
                state
                    .networks
                    .get("snapshot-io")
                    .expect("network loaded")
                    .clone(),
                state
                    .sensory_ingress_mailboxes
                    .get("snapshot-io")
                    .expect("sensory ingress loaded")
                    .clone(),
            )
        };
        {
            let network = network.read().await;
            assert_eq!(network.runner.net.num_sensory_neurons, 3);
            assert_eq!(network.runner.net.num_output_neurons, 2);
            #[cfg(feature = "growth3d")]
            assert_eq!(network.runner.target_num_sensory, 3);
            #[cfg(feature = "growth3d")]
            assert_eq!(network.runner.target_num_output, 2);
            assert_eq!(
                lock_external_sensory_ingress(&ingress).sensory_width,
                network.runner.net.num_sensory_neurons
            );
        }

        node.handle_command(NetworkCommand {
            r#type: proto::network_command::CommandType::Reset as i32,
            network_id: "snapshot-io".to_string(),
            config_json: Vec::new(),
            layers: Vec::new(),
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: String::new(),
            learning_rule: String::new(),
            payload_bytes: 0,
            load_fingerprint: 0,
        })
        .await;
        let network = network.read().await;
        assert_eq!(network.runner.net.num_sensory_neurons, 3);
        assert_eq!(network.runner.net.num_output_neurons, 2);
        assert_eq!(
            lock_external_sensory_ingress(&ingress).sensory_width,
            network.runner.net.num_sensory_neurons
        );
    }

    #[test]
    fn sensory_prepare_retries_only_transient_rpc_failures() {
        for code in [
            tonic::Code::Cancelled,
            tonic::Code::DeadlineExceeded,
            tonic::Code::Unavailable,
        ] {
            assert!(sensory_prepare_status_is_retryable(code));
        }
        for code in [
            tonic::Code::InvalidArgument,
            tonic::Code::FailedPrecondition,
            tonic::Code::PermissionDenied,
        ] {
            assert!(!sensory_prepare_status_is_retryable(code));
        }
    }

    #[tokio::test]
    async fn uncertain_sensory_prepare_can_retry_without_losing_its_reservation() {
        let node = DistributedNode::new("sender".to_owned(), false);
        let ingress = Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
            1,
            0,
            vec![0],
            true,
        )));
        let identity = ExternalSensoryFrameIdentity {
            network_id: "audio-brain".to_owned(),
            source_node_id: "sender".to_owned(),
            session_id: "ipc-session".to_owned(),
            sequence: 0,
        };
        assert_eq!(
            try_prepare_external_sensory_frame(&ingress, &identity, &[1], &[1])
                .expect("first prepare"),
            false
        );
        // Model a lost prepare acknowledgement: the sender retries the same
        // identity while the receiver still owns its bounded reservation.
        assert_eq!(
            try_prepare_external_sensory_frame(&ingress, &identity, &[1], &[1])
                .expect("idempotent prepare retry"),
            false
        );
        node.commit_local_sensory_frame(&ingress, &identity)
            .await
            .expect("retry can commit the original reservation");
        assert_eq!(
            lock_external_sensory_ingress(&ingress)
                .committed
                .as_ref()
                .map(|frame| frame.identity.clone()),
            Some(identity.clone())
        );
        node.finish_local_sensory_step(&ingress, Some(&identity));

        let abandoned = ExternalSensoryFrameIdentity {
            sequence: 1,
            ..identity.clone()
        };
        try_prepare_external_sensory_frame(&ingress, &abandoned, &[1], &[1])
            .expect("prepare abandoned frame");
        lock_external_sensory_ingress(&ingress)
            .pending
            .first_mut()
            .expect("reservation exists")
            .reserved_at = std::time::Instant::now() - EXTERNAL_SENSORY_RESERVATION_TTL;
        let next = ExternalSensoryFrameIdentity {
            sequence: 2,
            ..identity
        };
        assert_eq!(
            try_prepare_external_sensory_frame(&ingress, &next, &[1], &[1])
                .expect("expired reservation is replaced"),
            false
        );
    }

    /// Latest-wins admission: a newer frame never waits for the previous
    /// one to be consumed. It replaces an unconsumed committed frame (or a
    /// staged legacy frame), and a newer reservation replaces an older one;
    /// a frame already handed to the running step is still applied.
    #[tokio::test]
    async fn newer_sensory_frame_replaces_an_unconsumed_one_without_waiting() {
        let node = DistributedNode::new("bridge".to_owned(), false);
        let ingress = Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
            2,
            0,
            vec![0],
            true,
        )));
        let frame = |sequence: u64, spikes: Vec<u8>| proto::SensoryInputFrame {
            schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            network_id: "webots-brain".to_owned(),
            source_node_id: "orchestrator".to_owned(),
            session_id: "webots".to_owned(),
            frame_sequence: sequence,
            step_index: sequence as i64,
            spikes,
            active_spike_indices: Vec::new(),
            active_spike_indices_present: false,
        };
        let admit = |sequence: u64, spikes: Vec<u8>| {
            let node = node.clone();
            let ingress = ingress.clone();
            async move {
                let frame = frame(sequence, spikes);
                tokio::time::timeout(Duration::from_millis(250), async {
                    node.prepare_local_sensory_frame(&ingress, &frame).await?;
                    node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&frame))
                        .await
                })
                .await
                .expect("sensory admission never waits for the previous frame")
            }
        };
        let committed = || {
            lock_external_sensory_ingress(&ingress)
                .committed
                .as_ref()
                .map(|frame| (frame.identity.sequence, frame.spikes.clone()))
        };
        let superseded = || lock_external_sensory_ingress(&ingress).superseded_frames;

        admit(0, vec![1, 0]).await.expect("first frame");
        admit(1, vec![0, 1])
            .await
            .expect("a newer frame replaces the unconsumed one");
        assert_eq!(committed(), Some((1, vec![0, 1])));
        assert_eq!(superseded(), 1);

        // A newer reservation replaces an older one; the older frame's late
        // commit is refused rather than queued.
        let two = frame(2, vec![1, 1]);
        let three = frame(3, vec![0, 0]);
        node.prepare_local_sensory_frame(&ingress, &two)
            .await
            .expect("prepare 2");
        node.prepare_local_sensory_frame(&ingress, &three)
            .await
            .expect("prepare 3 replaces 2");
        assert_eq!(
            node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&two))
                .await
                .expect_err("the replaced reservation cannot commit")
                .code(),
            tonic::Code::FailedPrecondition
        );
        assert_eq!(
            node.prepare_local_sensory_frame(&ingress, &frame(2, vec![1, 1]))
                .await
                .expect_err("an older frame cannot replace a newer reservation")
                .code(),
            tonic::Code::FailedPrecondition
        );
        node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&three))
            .await
            .expect("commit 3");
        assert_eq!(committed(), Some((3, vec![0, 0])));
        assert_eq!(superseded(), 3);

        // The running step owns frame 3: a newer commit does not drop it, and
        // finishing that step leaves the newer frame for the next step.
        let started =
            DistributedNode::start_committed_sensory_frame(&ingress).expect("frame for the step");
        assert_eq!(started.identity.sequence, 3);
        admit(4, vec![1, 0])
            .await
            .expect("admitted during the step");
        assert_eq!(superseded(), 3);
        node.finish_local_sensory_step(&ingress, Some(&started.identity));
        assert_eq!(committed(), Some((4, vec![1, 0])));

        // A legacy frame and a two-phase frame share the slot, latest wins.
        let legacy = SpikeBatch {
            network_id: "webots-brain".to_owned(),
            layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
            step_index: 5,
            spike_indices: vec![1],
            is_backward: false,
            aer_payload: Vec::new(),
            aer_base: 0,
            membrane_v: Vec::new(),
        };
        stage_incoming_spike_batch(&ingress, legacy.clone());
        assert_eq!(committed(), None);
        assert_eq!(superseded(), 4);
        stage_incoming_spike_batch(&ingress, legacy);
        assert_eq!(superseded(), 5);
        admit(6, vec![1, 1])
            .await
            .expect("frame after legacy input");
        assert!(
            lock_external_sensory_ingress(&ingress)
                .legacy_spikes
                .is_none()
        );
        assert_eq!(committed(), Some((6, vec![1, 1])));
        assert_eq!(superseded(), 6);

        // Reservations are per source session: another session's prepare
        // does not evict this one and both commits succeed. The slot keeps
        // the newest commit; the replaced one counts as superseded and a
        // retry of its commit is still acknowledged as applied.
        let webots = frame(7, vec![1, 0]);
        let ui = proto::SensoryInputFrame {
            session_id: "ui".to_owned(),
            ..frame(1, vec![0, 1])
        };
        node.prepare_local_sensory_frame(&ingress, &webots)
            .await
            .expect("prepare webots frame");
        node.prepare_local_sensory_frame(&ingress, &ui)
            .await
            .expect("prepare ui frame");
        assert_eq!(superseded(), 6, "no reservation was evicted");
        node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&webots))
            .await
            .expect("the webots session keeps its reservation");
        node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&ui))
            .await
            .expect("ui commit");
        assert_eq!(committed(), Some((1, vec![0, 1])));
        assert_eq!(superseded(), 8);
        assert!(
            node.commit_local_sensory_frame(&ingress, &external_sensory_identity(&webots))
                .await
                .expect("commit retry"),
            "a retried commit of the replaced frame is acknowledged as applied"
        );
    }

    /// Peer clients are cached and shared. A client first connected by the
    /// 80 ms burst path must not impose that budget on a later sensory
    /// prepare (or snapshot) sent through the same cached channel.
    #[tokio::test]
    async fn burst_connect_budget_does_not_bound_later_calls_on_a_cached_client() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphicServer;
        use tokio_stream::wrappers::TcpListenerStream;

        let bridge = DistributedNode::new("bridge".to_owned(), false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind bridge RPC listener");
        let address = format!(
            "http://{}",
            listener.local_addr().expect("bridge listener address")
        );
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let bridge_for_server = bridge.clone();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(DistributedNeuromorphicServer::new(bridge_for_server))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve bridge RPC");
        });

        let sender = DistributedNode::new("orchestrator".to_owned(), true);
        let burst_client = connect_peer_with_timeout(&address, SPIKE_BURST_CONNECT_TIMEOUT)
            .await
            .expect("burst-path connect");
        sender
            .state
            .write()
            .await
            .clients
            .insert("bridge".to_owned(), burst_client);

        // The bridge answers only after a pause far beyond the burst budget.
        let busy = Arc::clone(&bridge.state).write_owned().await;
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(busy);
        });
        let started = std::time::Instant::now();
        let error = sender
            .prepare_remote_sensory_frame(
                "bridge",
                &address,
                proto::SensoryInputFrame {
                    schema_version: SENSORY_INPUT_FRAME_SCHEMA_VERSION,
                    network_id: "unloaded-brain".to_owned(),
                    source_node_id: "orchestrator".to_owned(),
                    session_id: "webots".to_owned(),
                    frame_sequence: 0,
                    step_index: 0,
                    spikes: vec![1],
                    active_spike_indices: Vec::new(),
                    active_spike_indices_present: false,
                },
            )
            .await
            .expect_err("the bridge hosts no such network");
        assert!(
            error.contains("not loaded"),
            "the prepare must reach the bridge instead of expiring: {error}"
        );
        assert!(started.elapsed() >= Duration::from_millis(250));
        release.await.expect("release task");

        let _ = shutdown_tx.send(());
        server.await.expect("join bridge RPC server");
    }

    #[test]
    fn aarnn_depth_controller_waits_out_its_cool_down_between_changes() {
        let config = AarnnDepthControllerConfig {
            enabled: true,
            target_ms: 10.0,
            warmup_steps: 2,
            minimum_depth: 0,
            cooldown_steps: 4,
            cooldown: Duration::from_secs(5),
        };
        let mut controller = AarnnDepthController::default();
        let start = std::time::Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let new_depth = |change: Option<(usize, f32)>| change.map(|(depth, _)| depth);

        // Warm-up and the first measurement window come first.
        for step in 0..3 {
            assert_eq!(controller.observe(&config, 50.0, step, 3, 3, at(0)), None);
        }
        assert_eq!(
            new_depth(controller.observe(&config, 50.0, 3, 3, 3, at(0))),
            Some(2)
        );
        // A slow step right after the change does not move the depth again:
        // neither the step nor the wall-time cool-down has passed.
        for step in 4..8 {
            assert_eq!(controller.observe(&config, 50.0, step, 2, 3, at(1)), None);
        }
        assert_eq!(controller.observe(&config, 50.0, 8, 2, 3, at(4)), None);
        assert_eq!(
            new_depth(controller.observe(&config, 50.0, 9, 2, 3, at(6))),
            Some(1)
        );

        // Inside the band between half the target and the target nothing
        // changes; below half the target the depth recovers.
        for step in 10..20 {
            assert_eq!(controller.observe(&config, 7.0, step, 1, 3, at(20)), None);
        }
        let mut fast = AarnnDepthController::default();
        for step in 0..3 {
            assert_eq!(fast.observe(&config, 2.0, step, 1, 3, at(0)), None);
        }
        assert_eq!(
            new_depth(fast.observe(&config, 2.0, 3, 1, 3, at(0))),
            Some(2)
        );
        // Never above the desired depth, never below the floor.
        let mut capped = AarnnDepthController::default();
        for step in 0..10 {
            assert_eq!(capped.observe(&config, 2.0, step, 3, 3, at(0)), None);
        }
        let floored_config = AarnnDepthControllerConfig {
            minimum_depth: 1,
            ..config
        };
        let mut floored = AarnnDepthController::default();
        for step in 0..10 {
            assert_eq!(
                floored.observe(&floored_config, 50.0, step, 1, 3, at(0)),
                None
            );
        }
    }

    #[test]
    fn external_sensory_gateway_enforces_the_configured_bearer() {
        assert_eq!(
            validate_external_sensory_gateway_authorization(&Request::new(()), None)
                .expect_err("an unconfigured gateway must fail closed")
                .code(),
            tonic::Code::Unauthenticated
        );

        let request = Request::new(());
        assert_eq!(
            validate_external_sensory_gateway_authorization(
                &request,
                Some("trusted-ingress-token")
            )
            .expect_err("missing gateway credential must be rejected")
            .code(),
            tonic::Code::Unauthenticated
        );

        let mut request = Request::new(());
        request.metadata_mut().insert(
            "authorization",
            "Bearer trusted-ingress-token".parse().unwrap(),
        );
        validate_external_sensory_gateway_authorization(&request, Some("trusted-ingress-token"))
            .expect("configured gateway credential is accepted");

        let mut wrong = Request::new(());
        wrong
            .metadata_mut()
            .insert("authorization", "Bearer other-token".parse().unwrap());
        assert_eq!(
            validate_external_sensory_gateway_authorization(&wrong, Some("trusted-ingress-token"))
                .expect_err("wrong gateway credential must be rejected")
                .code(),
            tonic::Code::Unauthenticated
        );
    }

    #[test]
    fn sensory_ingress_resolves_to_the_first_layer_owner_only() {
        let distribution = HashMap::from([
            (
                "bridge-a".to_owned(),
                LayerRange {
                    layers: vec![0, 1],
                    ..Default::default()
                },
            ),
            (
                "worker-b".to_owned(),
                LayerRange {
                    layers: vec![2, 3],
                    ..Default::default()
                },
            ),
        ]);
        assert_eq!(
            resolve_external_sensory_ingress_owner(&distribution, None).expect("valid ownership"),
            Some("bridge-a".to_owned())
        );
    }

    #[test]
    fn configured_sensory_target_layer_selects_its_direct_bridge() {
        let distribution = HashMap::from([
            (
                "first-layer-owner".to_owned(),
                LayerRange {
                    layers: vec![0, 1],
                    ..Default::default()
                },
            ),
            (
                "sensory-target-owner".to_owned(),
                LayerRange {
                    layers: vec![2, 3],
                    ..Default::default()
                },
            ),
        ]);
        assert_eq!(
            resolve_external_sensory_ingress_owner(&distribution, Some(2))
                .expect("configured sensory target owner"),
            Some("sensory-target-owner".to_owned())
        );
    }

    #[test]
    fn sensory_ingress_rejects_ambiguous_first_layer_ownership() {
        let distribution = HashMap::from([
            (
                "worker-a".to_owned(),
                LayerRange {
                    layers: vec![0],
                    ..Default::default()
                },
            ),
            (
                "worker-b".to_owned(),
                LayerRange {
                    layers: vec![0, 1],
                    ..Default::default()
                },
            ),
        ]);
        assert!(
            resolve_external_sensory_ingress_owner(&distribution, None)
                .expect_err("ambiguous active ownership must fail closed")
                .contains("multiple active I/O bridge owners")
        );
    }

    #[tokio::test]
    async fn orchestrator_sends_audio_directly_to_the_configured_sensory_bridge() {
        use proto::distributed_neuromorphic_server::DistributedNeuromorphicServer;
        use tokio_stream::wrappers::TcpListenerStream;

        let worker = DistributedNode::new("worker-a".to_owned(), false);
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 1;
        config.sensory_target_layer = Some(0);
        worker
            .handle_command(NetworkCommand {
                r#type: proto::network_command::CommandType::LoadNetwork as i32,
                network_id: "audio-brain".to_owned(),
                config_json: serde_json::to_vec(&config).expect("encode network config"),
                layers: vec![1],
                redundant_layers: Vec::new(),
                desired_aarnn_depth: 1,
                neuron_model: "aarnn".to_owned(),
                learning_rule: "aarnn".to_owned(),
                payload_bytes: 0,
                load_fingerprint: 0,
            })
            .await;
        {
            let state = worker.state.read().await;
            let network = state.networks.get("audio-brain").expect("worker network");
            network.write().await.playing = true;
        }

        let downstream_worker = DistributedNode::new("worker-b".to_owned(), false);
        downstream_worker
            .handle_command(NetworkCommand {
                r#type: proto::network_command::CommandType::LoadNetwork as i32,
                network_id: "audio-brain".to_owned(),
                config_json: serde_json::to_vec(&config).expect("encode network config"),
                layers: vec![0],
                redundant_layers: Vec::new(),
                desired_aarnn_depth: 1,
                neuron_model: "aarnn".to_owned(),
                learning_rule: "aarnn".to_owned(),
                payload_bytes: 0,
                load_fingerprint: 0,
            })
            .await;
        {
            let state = downstream_worker.state.read().await;
            let network = state
                .networks
                .get("audio-brain")
                .expect("downstream network");
            network.write().await.playing = true;
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test worker RPC listener");
        let worker_address = listener.local_addr().expect("worker listener address");
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let worker_for_server = worker.clone();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(DistributedNeuromorphicServer::new(worker_for_server))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve test worker RPC");
        });

        let downstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind downstream worker RPC listener");
        let downstream_address = downstream_listener
            .local_addr()
            .expect("downstream worker listener address");
        let (downstream_shutdown_tx, downstream_shutdown_rx) =
            tokio::sync::oneshot::channel::<()>();
        let downstream_for_server = downstream_worker.clone();
        let downstream_server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(DistributedNeuromorphicServer::new(downstream_for_server))
                .serve_with_incoming_shutdown(
                    TcpListenerStream::new(downstream_listener),
                    async move {
                        let _ = downstream_shutdown_rx.await;
                    },
                )
                .await
                .expect("serve downstream worker RPC");
        });

        let orchestrator = DistributedNode::new("orchestrator-a".to_owned(), true);
        {
            let mut state = orchestrator.state.write().await;
            state
                .peers
                .insert("worker-a".to_owned(), format!("http://{worker_address}"));
            state.peers.insert(
                "worker-b".to_owned(),
                format!("http://{downstream_address}"),
            );
            state.network_registry.insert(
                "audio-brain".to_owned(),
                NetworkStatus {
                    network_id: "audio-brain".to_owned(),
                    distribution: HashMap::from([
                        (
                            "worker-a".to_owned(),
                            LayerRange {
                                layers: vec![1],
                                ..Default::default()
                            },
                        ),
                        (
                            "worker-b".to_owned(),
                            LayerRange {
                                layers: vec![0],
                                ..Default::default()
                            },
                        ),
                    ]),
                    // Live orchestrator registry entries can retain placement
                    // while omitting the payload; the bridge still owns the
                    // authoritative sensory width in its loaded Runner.
                    config_json: String::new(),
                    playing: true,
                    ..Default::default()
                },
            );
            state.network_expected_load_fingerprints.insert(
                "audio-brain".to_owned(),
                HashMap::from([("worker-b".to_owned(), 0)]),
            );
        }
        assert_eq!(
            orchestrator.has_external_sensory_ingress("audio-brain"),
            Some(false),
            "a connected placement owner is not ready until it reports the network loaded"
        );
        let waiting = orchestrator
            .inject_external_sensory_frame("audio-brain", "session-a", 0, 0, &[1])
            .await
            .expect_err("the route must wait for the assigned worker's load heartbeat");
        assert!(waiting.contains("has not reported network audio-brain as loaded"));

        orchestrator
            .state
            .write()
            .await
            .network_runtime_metrics
            .entry("audio-brain".to_owned())
            .or_default()
            .insert("worker-b".to_owned(), NetworkResources::default());
        assert_eq!(
            orchestrator.has_external_sensory_ingress("audio-brain"),
            Some(true),
            "the worker's hosted-network heartbeat makes the route eligible"
        );

        tokio::time::timeout(
            Duration::from_secs(2),
            orchestrator.inject_external_sensory_frame("audio-brain", "session-a", 0, 0, &[1]),
        )
        .await
        .expect("frame admission remains bounded")
        .expect("orchestrator forwards and receives an admission acknowledgement");
        {
            let state = worker.state.read().await;
            let ingress = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("worker ingress");
            let ingress = lock_external_sensory_ingress(ingress);
            assert!(
                ingress.committed.is_none(),
                "audio must be admitted by the configured sensory target owner"
            );
        }
        {
            let state = downstream_worker.state.read().await;
            let network = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("downstream ingress");
            let network = lock_external_sensory_ingress(network);
            assert!(
                network
                    .committed
                    .as_ref()
                    .is_some_and(|frame| frame.spikes.as_slice() == [1]),
                "sensory payloads go directly to the configured I/O bridge only"
            );
        }

        // Retrying the same sequence after a lost acknowledgement must not
        // queue the same sensory transition twice.
        orchestrator
            .inject_external_sensory_frame("audio-brain", "session-a", 0, 0, &[1])
            .await
            .expect("duplicate frame retry is idempotent");
        let changed_retry = orchestrator
            .inject_external_sensory_frame("audio-brain", "session-a", 0, 0, &[0])
            .await
            .expect_err("a reused frame sequence cannot change its spike payload");
        assert!(changed_retry.contains("reused with different spike values"));
        {
            let state = downstream_worker.state.read().await;
            let ingress = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("configured bridge ingress");
            let identity = lock_external_sensory_ingress(ingress)
                .committed
                .as_ref()
                .expect("committed first frame")
                .identity
                .clone();
            downstream_worker.finish_local_sensory_step(ingress, Some(&identity));
        }

        orchestrator
            .inject_external_sensory_indices("audio-brain", "session-a", 1, 1, &[0])
            .await
            .expect("sparse sensory indices are expanded by the loaded bridge");
        {
            let state = downstream_worker.state.read().await;
            let ingress = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("configured bridge ingress");
            let network = lock_external_sensory_ingress(ingress);
            assert!(
                network
                    .committed
                    .as_ref()
                    .is_some_and(|frame| frame.spikes.as_slice() == [1])
            );
            let identity = network
                .committed
                .as_ref()
                .expect("committed sparse frame")
                .identity
                .clone();
            drop(network);
            downstream_worker.finish_local_sensory_step(ingress, Some(&identity));
        }

        orchestrator
            .inject_external_sensory_indices("audio-brain", "session-a", 1, 1, &[0])
            .await
            .expect("retrying the same sparse frame is idempotent");
        let changed_sparse_retry = orchestrator
            .inject_external_sensory_indices("audio-brain", "session-a", 1, 1, &[])
            .await
            .expect_err("a sparse retry cannot change its admitted input");
        assert!(changed_sparse_retry.contains("reused with different spike values"));
        {
            let state = downstream_worker.state.read().await;
            let ingress = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("configured bridge ingress");
            let identity = lock_external_sensory_ingress(ingress)
                .recent_commits
                .last()
                .map(|(identity, _)| identity.clone())
                .expect("sparse frame identity retained");
            downstream_worker.finish_local_sensory_step(ingress, Some(&identity));
        }

        orchestrator
            .inject_external_sensory_indices("audio-brain", "session-a", 2, 2, &[])
            .await
            .expect("an empty sparse frame is a valid all-silent input");
        {
            let state = downstream_worker.state.read().await;
            let ingress_handle = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("configured bridge ingress");
            let ingress = lock_external_sensory_ingress(ingress_handle);
            assert!(
                ingress
                    .committed
                    .as_ref()
                    .is_some_and(|frame| frame.spikes.as_slice() == [0])
            );
            let identity = ingress
                .committed
                .as_ref()
                .expect("committed silent sparse frame")
                .identity
                .clone();
            drop(ingress);
            downstream_worker.finish_local_sensory_step(ingress_handle, Some(&identity));
        }

        let invalid_index = orchestrator
            .inject_external_sensory_indices("audio-brain", "session-a", 3, 3, &[1])
            .await
            .expect_err("indices beyond the loaded sensory width are rejected");
        assert!(invalid_index.contains("exceeds network sensory width"));

        // The IPC owner is itself a worker. It receives only the
        // orchestrator-published, load-verified route, not the orchestrator's
        // expected fingerprint map. It must still be able to send directly
        // to the selected bridge without holding its node-state lock across
        // the remote prepare/commit acknowledgement.
        {
            let mut state = worker.state.write().await;
            state.peers.insert(
                "worker-b".to_owned(),
                format!("http://{downstream_address}"),
            );
            state
                .network_sensory_ingress_node
                .insert("audio-brain".to_owned(), "worker-b".to_owned());
            assert!(state.network_expected_load_fingerprints.is_empty());
        }
        tokio::time::timeout(
            Duration::from_secs(2),
            worker.inject_external_sensory_frame("audio-brain", "ipc-session", 0, 0, &[1]),
        )
        .await
        .expect("worker-to-worker admission remains bounded")
        .expect("the published bridge accepts the IPC owner's first frame");
        {
            let state = downstream_worker.state.read().await;
            let ingress = state
                .sensory_ingress_mailboxes
                .get("audio-brain")
                .expect("configured bridge ingress");
            let frame = lock_external_sensory_ingress(ingress)
                .committed
                .clone()
                .expect("IPC owner frame committed at the selected bridge");
            assert_eq!(frame.identity.source_node_id, "worker-a");
            assert_eq!(frame.identity.sequence, 0);
            assert_eq!(frame.spikes, [1]);
        }

        let _ = shutdown_tx.send(());
        server.await.expect("join test worker RPC server");
        let _ = downstream_shutdown_tx.send(());
        downstream_server
            .await
            .expect("join downstream worker RPC server");
    }

    #[tokio::test]
    async fn heartbeat_publishes_sensory_bridge_after_worker_load_report() {
        let orchestrator = DistributedNode::new("orchestrator-a".to_owned(), true);
        {
            let mut state = orchestrator.state.write().await;
            state.nodes.insert(
                "observer".to_owned(),
                NodeStatus {
                    node_id: "observer".to_owned(),
                    ..Default::default()
                },
            );
            state
                .peers
                .insert("worker-a".to_owned(), "http://127.0.0.1:50075".to_owned());
            state
                .last_heartbeat
                .insert("worker-a".to_owned(), std::time::Instant::now());
            state.network_registry.insert(
                "audio-brain".to_owned(),
                NetworkStatus {
                    network_id: "audio-brain".to_owned(),
                    distribution: HashMap::from([(
                        "worker-a".to_owned(),
                        LayerRange {
                            layers: vec![0],
                            ..Default::default()
                        },
                    )]),
                    ..Default::default()
                },
            );
            state.network_expected_load_fingerprints.insert(
                "audio-brain".to_owned(),
                HashMap::from([("worker-a".to_owned(), 0)]),
            );
        }

        let request = || {
            Request::new(proto::HeartbeatRequest {
                node_id: "observer".to_owned(),
                load_payload_fetch: false,
                ..Default::default()
            })
        };
        let waiting = orchestrator
            .heartbeat(request())
            .await
            .expect("heartbeat before bridge load")
            .into_inner();
        assert_eq!(
            waiting
                .network_peers
                .get("audio-brain")
                .map(|route| route.sensory_ingress_node_id.as_str()),
            Some(""),
            "a connected worker must not be advertised as ready before loading"
        );

        orchestrator
            .state
            .write()
            .await
            .network_runtime_metrics
            .entry("audio-brain".to_owned())
            .or_default()
            .insert("worker-a".to_owned(), NetworkResources::default());
        let ready = orchestrator
            .heartbeat(request())
            .await
            .expect("heartbeat after bridge load")
            .into_inner();
        assert_eq!(
            ready
                .network_peers
                .get("audio-brain")
                .map(|route| route.sensory_ingress_node_id.as_str()),
            Some("worker-a"),
            "the loaded bridge is advertised after its heartbeat"
        );
    }

    #[tokio::test]
    async fn sensory_bridge_readiness_rejects_stale_worker_load_fingerprint() {
        let orchestrator = DistributedNode::new("orchestrator-a".to_owned(), true);
        {
            let mut state = orchestrator.state.write().await;
            state
                .peers
                .insert("worker-a".to_owned(), "http://127.0.0.1:50075".to_owned());
            state.network_expected_load_fingerprints.insert(
                "audio-brain".to_owned(),
                HashMap::from([("worker-a".to_owned(), 22)]),
            );
            state.network_runtime_metrics.insert(
                "audio-brain".to_owned(),
                HashMap::from([(
                    "worker-a".to_owned(),
                    NetworkResources {
                        load_fingerprint: 21,
                        ..Default::default()
                    },
                )]),
            );
            assert!(
                !sensory_ingress_owner_is_ready(&state, "audio-brain", "worker-a"),
                "a heartbeat for an older applied assignment must not open ingress"
            );
            state
                .network_runtime_metrics
                .get_mut("audio-brain")
                .expect("network metrics")
                .get_mut("worker-a")
                .expect("worker metrics")
                .load_fingerprint = 22;
            assert!(
                sensory_ingress_owner_is_ready(&state, "audio-brain", "worker-a"),
                "the route becomes ready once the worker applies the scheduled load"
            );
        }
    }

    #[tokio::test]
    async fn orchestrator_rejects_missing_sensory_owners_before_admission() {
        let orchestrator = DistributedNode::new("orchestrator-a".to_owned(), true);
        orchestrator.state.write().await.network_registry.insert(
            "audio-brain".to_owned(),
            NetworkStatus {
                network_id: "audio-brain".to_owned(),
                distribution: HashMap::from([(
                    "worker-missing".to_owned(),
                    LayerRange {
                        layers: vec![0],
                        ..Default::default()
                    },
                )]),
                playing: true,
                ..Default::default()
            },
        );
        assert_eq!(
            orchestrator.has_external_sensory_ingress("audio-brain"),
            Some(false)
        );
        let error = orchestrator
            .inject_external_sensory_frame("audio-brain", "session-a", 0, 0, &[1])
            .await
            .expect_err("a disconnected assigned worker must not be reported as routed");
        assert!(error.contains("worker-missing") && error.contains("disconnected"));
    }

    #[tokio::test]
    async fn spike_transport_defaults_to_persistent_when_available() {
        let node = DistributedNode::new("test-node".to_string(), false);
        let state = node.state.read().await;
        assert_eq!(
            state.choose_spike_transport("peer-a", true, false),
            SpikeTransportMethod::PersistentStream
        );
        assert_eq!(
            state.choose_spike_transport("peer-a", false, false),
            SpikeTransportMethod::BurstStream
        );
    }

    #[tokio::test]
    async fn spike_transport_fails_over_after_stream_failures() {
        let node = DistributedNode::new("test-node".to_string(), false);
        let mut state = node.state.write().await;
        for _ in 0..SPIKE_FAILOVER_STREAK {
            state.record_spike_transport_failure("peer-b", SpikeTransportMethod::PersistentStream);
        }
        assert_eq!(
            state.choose_spike_transport("peer-b", true, false),
            SpikeTransportMethod::BurstStream
        );
    }

    #[tokio::test]
    async fn spike_transport_prefers_lower_latency_path() {
        let node = DistributedNode::new("test-node".to_string(), false);
        let mut state = node.state.write().await;
        state.record_spike_transport_success(
            "peer-c",
            SpikeTransportMethod::PersistentStream,
            Duration::from_micros(800),
        );
        state.record_spike_transport_success(
            "peer-c",
            SpikeTransportMethod::BurstStream,
            Duration::from_micros(200),
        );
        assert_eq!(
            state.choose_spike_transport("peer-c", true, false),
            SpikeTransportMethod::BurstStream
        );
    }

    #[tokio::test]
    async fn spike_transport_prefers_mpi_when_lowest_latency() {
        let node = DistributedNode::new("test-node".to_string(), false);
        let mut state = node.state.write().await;
        state.record_spike_transport_success(
            "peer-d",
            SpikeTransportMethod::PersistentStream,
            Duration::from_micros(500),
        );
        state.record_spike_transport_success(
            "peer-d",
            SpikeTransportMethod::BurstStream,
            Duration::from_micros(300),
        );
        state.record_spike_transport_success(
            "peer-d",
            SpikeTransportMethod::Mpi,
            Duration::from_micros(120),
        );
        assert_eq!(
            state.choose_spike_transport("peer-d", true, true),
            SpikeTransportMethod::Mpi
        );
    }

    #[test]
    fn causal_certificate_binding_is_exact_and_uses_der_sha256() {
        let certificate = b"synthetic-mtls-leaf";
        let fingerprint = certificate_sha256_der(certificate);
        let enrolled =
            std::collections::BTreeMap::from([("node-a".to_owned(), fingerprint.clone())]);
        assert_eq!(fingerprint.len(), 64);
        assert!(
            enrolled
                .get("node-a")
                .is_some_and(|expected| expected == &fingerprint)
        );
        assert!(
            !enrolled
                .get("node-a")
                .is_some_and(|expected| expected == &certificate_sha256_der(b"other-leaf"))
        );
        assert!(!enrolled.contains_key("node-b"));
    }

    #[tokio::test]
    async fn phase0_seven_node_capture_matches_current_compatibility_behaviour() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../docs/architecture/baseline/phase0-seven-node-layer.json"
        ))
        .expect("valid seven-node Phase 0 fixture");
        let assignments = build_sharded_node_assignments(
            &[
                ("node-01".to_string(), 7.0),
                ("node-02".to_string(), 6.0),
                ("node-03".to_string(), 5.0),
                ("node-04".to_string(), 4.0),
                ("node-05".to_string(), 3.0),
                ("node-06".to_string(), 2.0),
                ("node-07".to_string(), 1.0),
            ],
            3,
        );
        let captured_assignments: Vec<serde_json::Value> = assignments
            .iter()
            .map(|(node_id, layers, redundant_layers)| {
                serde_json::json!({
                    "node_id": node_id,
                    "layers": layers,
                    "redundant_layers": redundant_layers,
                })
            })
            .collect();
        assert_eq!(
            serde_json::json!({
                "anchor_node": assignments[0].0,
                "assignments": captured_assignments,
            }),
            fixture["assignment_observation"]
        );

        let node = DistributedNode::new("fixture-node".to_string(), false);
        let initial_transport = node
            .state
            .read()
            .await
            .choose_spike_transport("fixture-peer", true, false)
            .as_str();
        let mut state = node.state.write().await;
        for _ in 0..SPIKE_FAILOVER_STREAK {
            state.record_spike_transport_failure(
                "fixture-peer",
                SpikeTransportMethod::PersistentStream,
            );
        }
        let fallback_transport = state
            .choose_spike_transport("fixture-peer", true, false)
            .as_str();
        assert_eq!(
            serde_json::json!({
                "burst_timeout_ms": spike_burst_timeout().as_millis(),
                "initial_preference_with_persistent_stream": initial_transport,
                "preference_after_three_persistent_failures": fallback_transport,
            }),
            fixture["transport_observation"]
        );
    }

    #[cfg(feature = "replicated_durability")]
    #[tokio::test]
    async fn live_causal_ingress_is_durable_before_channel_projection() {
        let root = std::env::temp_dir().join(format!(
            "aarnn-live-causal-ingress-{}-{}",
            std::process::id(),
            unix_timestamp_ms_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create causal test root");
        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 2;
        config.num_output_neurons = 1;
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let mut runner = Runner::new(lif, stdp, config.clone(), NeuronModel::Lif, Learning::Stdp);
        runner.layer_range = Some(0..1);
        let pre_ingress_biological_snapshot =
            serde_json::to_vec(&runner.snapshot()).expect("encode pre-ingress biological snapshot");
        let owner = crate::managed_durability::ManagedDurability::open(
            &root,
            "causal-live",
            "node-a",
            &runner,
            LeaseTerm::INITIAL,
            None,
        )
        .expect("open durable owner");
        let brain = crate::managed_durability::managed_brain_id("causal-live");
        let stream = crate::managed_durability::managed_stream_id("causal-live");
        let route = crate::managed_durability::managed_route_id("causal-live");
        let exchange = encode_exchange(0, 0, &[1, 0]);
        let ingress = CausalSpikeIngress {
            schema_version: CAUSAL_INGRESS_SCHEMA_VERSION,
            network_id: "causal-live".to_owned(),
            layer_index: 1,
            step_index: 0,
            is_backward: false,
            spike_indices: exchange.spike_indices,
            aer_payload: exchange.aer_payload,
            aer_base: exchange.aer_base,
            membrane_v: Vec::new(),
        };
        let frame = crate::causal_transport::proto::CausalEventEnvelope {
            schema_version: u32::from(crate::deterministic::SchemaVersion::CURRENT.raw()),
            brain_id: brain.raw(),
            stream_id: stream.raw(),
            sequence: 0,
            lease_term: LeaseTerm::INITIAL.raw(),
            route_id: route.raw(),
            partition_generation: crate::deterministic::PartitionGeneration::INITIAL.raw(),
            tag: Some(crate::causal_transport::proto::LogicalTag {
                tick: 0,
                microstep: 0,
            }),
            event_id: 1,
            stage: 1,
            source_id: 0,
            target_id: 0,
            payload: serde_json::to_vec(&ingress).expect("encode ingress"),
            deferred_from_nonconvergence: false,
            sender_node_id: String::new(),
        };
        let sensory_ingress = Arc::new(std::sync::Mutex::new(ExternalSensoryIngress::new(
            runner.net.num_sensory_neurons,
            runner.net.sensory_target_layer.unwrap_or(0) as u32,
            vec![0],
            true,
        )));
        let network = ManagedNetwork {
            id: "causal-live".to_owned(),
            runner,
            shard_runtime: None,
            #[cfg(feature = "stable_executor_live")]
            stable_executor: None,
            durable_owner: Some(owner),
            superdense: SuperdenseController::new(),
            assigned_layers: vec![0],
            redundant_layers: Vec::new(),
            remote_spikes_fwd: HashMap::new(),
            remote_spikes_bwd: HashMap::new(),
            remote_spike_steps_fwd: HashMap::new(),
            remote_spike_steps_bwd: HashMap::new(),
            remote_membrane_v: HashMap::new(),
            shard_lockstep_origin: None,
            external_sensory_spikes: None,
            external_sensory_ingress: sensory_ingress.clone(),
            display_activity: DisplayActivityHistory::default(),
            avg_step_time_ms: 0.0,
            desired_aarnn_depth: 1,
            playing: true,
            resource_paused: false,
            initial_config: config,
            initial_model: NeuronModel::Lif,
            initial_learning: Learning::Stdp,
            initial_lif: LIFParams::default(),
            initial_stdp: STDPParams::default(),
            last_config_fingerprint: None,
            workspace_binding: None,
            fpaa_link: FpaaLinkState::default(),
            capacity: NetworkCapacityStats::default(),
        };
        let node = DistributedNode::new("node-b".to_owned(), false);
        {
            let mut state = node.state.write().await;
            state
                .networks
                .insert("causal-live".to_owned(), Arc::new(RwLock::new(network)));
            state
                .sensory_ingress_mailboxes
                .insert("causal-live".to_owned(), sensory_ingress);
        }
        let causal = crate::data_plane::CausalEnvelope::try_from(frame.clone())
            .expect("wire frame converts");
        let ingress: CausalSpikeIngress =
            serde_json::from_slice(&causal.payload).expect("decode ingress");
        node.admit_causal_spike_ingress(&frame, causal, ingress)
            .await
            .expect("causal ingress commits");
        let network = node
            .state
            .read()
            .await
            .networks
            .get("causal-live")
            .cloned()
            .expect("network remains loaded");
        let network = network.read().await;
        let post_ingress_biological_snapshot = serde_json::to_vec(&network.runner.snapshot())
            .expect("encode post-ingress biological snapshot");
        assert_eq!(
            post_ingress_biological_snapshot, pre_ingress_biological_snapshot,
            "causal ingress must not mutate biological bytes before a shard step commits"
        );
        assert_eq!(network.remote_spikes_fwd.get(&1), Some(&vec![1, 0]));
        assert_eq!(
            network
                .durable_owner
                .as_ref()
                .expect("owner")
                .durable_sequence(),
            Some(0)
        );
        let owner = network.durable_owner.as_ref().expect("owner");
        let first_checkpoint = owner.checkpoint_payload().expect("checkpoint");
        assert_eq!(first_checkpoint.receipts.len(), 1);
        let first_channel_state = owner
            .authoritative_channel_state()
            .expect("durable channel state after first ingress");
        drop(network);

        let retry_causal = crate::data_plane::CausalEnvelope::try_from(frame.clone())
            .expect("retry wire frame converts");
        let retry_ingress: CausalSpikeIngress =
            serde_json::from_slice(&retry_causal.payload).expect("decode retry ingress");
        node.admit_causal_spike_ingress(&frame, retry_causal, retry_ingress)
            .await
            .expect("duplicate causal ingress is idempotent");

        let network = node
            .state
            .read()
            .await
            .networks
            .get("causal-live")
            .cloned()
            .expect("network remains loaded");
        let network = network.read().await;
        let owner = network.durable_owner.as_ref().expect("owner");
        let retry_checkpoint = owner.checkpoint_payload().expect("retry checkpoint");
        assert_eq!(retry_checkpoint.receipts.len(), 1);
        assert_eq!(
            owner
                .authoritative_channel_state()
                .expect("durable channel state after retry"),
            first_channel_state,
            "retry must not rewrite the durable channel projection"
        );
        assert_eq!(
            serde_json::to_vec(&network.runner.snapshot())
                .expect("encode retry biological snapshot"),
            pre_ingress_biological_snapshot,
            "retry must not mutate biological bytes"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod fpaa_link_tests {
    use super::*;
    use crate::field_events::FieldEvent;
    use crate::runner::LayerFieldSource;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    struct Quiet;

    impl LayerFieldSource for Quiet {
        fn due_events(&mut self, _: u64, _: f64) -> Vec<FieldEvent> {
            Vec::new()
        }
        fn observe(&mut self, _: u64, _: f64, _: f64, _: &[u32], _: &[u32]) {}
    }

    fn network() -> ManagedNetwork {
        let cfg = NetworkConfig::default();
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        ManagedNetwork::new(
            "fpaa-test".to_owned(),
            runner,
            cfg,
            NeuronModel::Lif,
            Learning::Stdp,
            LIFParams::default(),
            STDPParams::default(),
        )
    }

    /// Attaches a quiet source, counting the attaches.
    fn attaching(count: &AtomicUsize) -> impl FnOnce(&mut Runner) -> Option<String> + '_ {
        move |runner: &mut Runner| {
            count.fetch_add(1, Ordering::SeqCst);
            runner.attach_layer_field_source(Box::new(Quiet));
            Some("[fpaa] test link".to_owned())
        }
    }

    #[test]
    fn the_step_attaches_once_and_again_after_the_timeline_restarts() {
        let attaches = AtomicUsize::new(0);
        let now = Instant::now();
        let mut net = network();
        net.runner.t = 5;
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert!(net.runner.has_layer_field_source());
        assert_eq!(attaches.load(Ordering::SeqCst), 1);

        // Later ticks keep the same link.
        net.runner.t = 6;
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        net.runner.t = 900;
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert_eq!(attaches.load(Ordering::SeqCst), 1);

        // Reset/Repeat: the tick goes back, so a new orchestrator is
        // attached (the old one's clock only moves forward).
        net.runner.t = 0;
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert_eq!(attaches.load(Ordering::SeqCst), 2);
        assert!(net.runner.has_layer_field_source());

        // A replaced runner (New, Reset or a reload) has no link: attach.
        net.runner = network().runner;
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert_eq!(attaches.load(Ordering::SeqCst), 3);
        assert!(net.runner.has_layer_field_source());
    }

    #[test]
    fn a_warm_backup_holds_no_link_and_a_promotion_attaches_one() {
        let attaches = AtomicUsize::new(0);
        let now = Instant::now();
        let mut net = network();
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert!(net.runner.has_layer_field_source());

        // Demoted to a warm-only copy: the link (and its leases) goes.
        net.assigned_layers.clear();
        net.redundant_layers = vec![1];
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert!(!net.runner.has_layer_field_source());
        assert_eq!(attaches.load(Ordering::SeqCst), 1);

        // Promoted to own layer 1: attached again.
        net.assigned_layers = vec![1];
        net.redundant_layers.clear();
        net.ensure_fpaa_link_with(now, attaching(&attaches));
        assert!(net.runner.has_layer_field_source());
        assert_eq!(attaches.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failed_attach_waits_before_trying_again() {
        let tries = AtomicUsize::new(0);
        let failing = |tries: &AtomicUsize| {
            tries.fetch_add(1, Ordering::SeqCst);
            None
        };
        let now = Instant::now();
        let mut net = network();
        net.ensure_fpaa_link_with(now, |_| failing(&tries));
        net.runner.t = 1;
        net.ensure_fpaa_link_with(now + Duration::from_secs(1), |_| failing(&tries));
        assert_eq!(tries.load(Ordering::SeqCst), 1, "retried inside the wait");
        net.runner.t = 2;
        net.ensure_fpaa_link_with(now + FPAA_ATTACH_RETRY, |_| failing(&tries));
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        assert!(!net.runner.has_layer_field_source());
    }

    /// Reports how many times it was asked.
    struct Reporting(usize);

    impl LayerFieldSource for Reporting {
        fn due_events(&mut self, _: u64, _: f64) -> Vec<FieldEvent> {
            Vec::new()
        }
        fn observe(&mut self, _: u64, _: f64, _: f64, _: &[u32], _: &[u32]) {}
        fn report(&mut self) -> Option<String> {
            self.0 += 1;
            Some(format!("{{\"n\":{}}}", self.0))
        }
    }

    #[test]
    fn the_orchestrator_summary_is_logged_each_interval_and_when_the_link_goes() {
        let now = Instant::now();
        let mut net = network();
        let attach = |runner: &mut Runner| {
            runner.attach_layer_field_source(Box::new(Reporting(0)));
            Some("[fpaa] test link".to_owned())
        };
        assert!(net.ensure_fpaa_link_with(now, attach).is_empty());
        net.runner.t = 1;
        let early = now + FPAA_REPORT_EVERY - Duration::from_secs(1);
        assert!(net.ensure_fpaa_link_with(early, attach).is_empty());
        net.runner.t = 2;
        let lines = net.ensure_fpaa_link_with(now + FPAA_REPORT_EVERY, attach);
        assert_eq!(
            lines,
            vec![r#"[fpaa] network fpaa-test summary {"n":1}"#.to_owned()]
        );
        net.runner.t = 3;
        let next = now + FPAA_REPORT_EVERY + Duration::from_secs(1);
        assert!(
            net.ensure_fpaa_link_with(next, attach).is_empty(),
            "one per interval"
        );

        // Demoted to a warm backup: the last summary goes with the link.
        net.assigned_layers.clear();
        net.redundant_layers = vec![1];
        let lines = net.ensure_fpaa_link_with(next, attach);
        assert_eq!(
            lines,
            vec![r#"[fpaa] network fpaa-test summary {"n":2}"#.to_owned()]
        );
        assert!(!net.runner.has_layer_field_source());
    }
}

#[cfg(test)]
mod worker_supervision_tests {
    use super::*;

    fn handles(worker: tokio::task::JoinHandle<()>) -> NetworkWorkerHandles {
        let cfg = NetworkConfig::default();
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let net = ManagedNetwork::new(
            "supervision-test".to_owned(),
            runner,
            cfg,
            NeuronModel::Lif,
            Learning::Stdp,
            LIFParams::default(),
            STDPParams::default(),
        );
        let sensory_ingress = net.external_sensory_ingress.clone();
        NetworkWorkerHandles {
            network: Arc::new(RwLock::new(net)),
            sensory_ingress,
            worker,
            output: tokio::spawn(async {}),
            autosave: tokio::spawn(async {}),
        }
    }

    /// Wait until the workers that are meant to end have ended.
    async fn settle(workers: &HashMap<String, NetworkWorkerHandles>, ending: &[&str]) {
        for _ in 0..400 {
            if ending.iter().all(|id| workers[*id].worker.is_finished()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("workers {ending:?} did not end");
    }

    #[tokio::test]
    async fn a_panicked_worker_is_reported_and_others_are_left_or_restarted() {
        let mut workers = HashMap::new();
        workers.insert(
            "panicked".to_owned(),
            handles(tokio::spawn(async {
                panic!("index out of bounds: the len is 3 but the index is 3")
            })),
        );
        workers.insert("done".to_owned(), handles(tokio::spawn(async {})));
        workers.insert(
            "running".to_owned(),
            handles(tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            })),
        );
        settle(&workers, &["panicked", "done"]).await;

        let reaped = reap_finished_workers(&mut workers).await;
        assert_eq!(
            reaped,
            vec![(
                "panicked".to_owned(),
                "index out of bounds: the len is 3 but the index is 3".to_owned()
            )]
        );
        // The normally finished worker is taken out so the supervisor starts
        // it again; the running one is untouched.
        assert!(!workers.contains_key("done"));
        assert!(workers.contains_key("running"));
        assert!(reap_finished_workers(&mut workers).await.is_empty());
        workers.remove("running").unwrap().worker.abort();
    }
}

#[cfg(test)]
mod resource_pause_tests {
    use super::*;

    fn playing_network() -> ManagedNetwork {
        let cfg = NetworkConfig::default();
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Lif,
            Learning::Stdp,
        );
        let mut net = ManagedNetwork::new(
            "resource-pause-test".to_owned(),
            runner,
            cfg,
            NeuronModel::Lif,
            Learning::Stdp,
            LIFParams::default(),
            STDPParams::default(),
        );
        net.playing = true;
        lock_external_sensory_ingress(&net.external_sensory_ingress).sync_network_metadata(&net);
        net
    }

    fn ingress_playing(net: &ManagedNetwork) -> bool {
        lock_external_sensory_ingress(&net.external_sensory_ingress).playing
    }

    #[test]
    fn a_resource_pause_is_undone_when_memory_recovers() {
        let mut net = playing_network();
        pause_for_resources(&mut net, "test: memory critical");
        assert!(!net.playing);
        assert!(net.resource_paused);
        assert!(!ingress_playing(&net), "sensory input must see the pause");

        assert!(resume_after_resources(&mut net, "test: memory recovered"));
        assert!(net.playing);
        assert!(!net.resource_paused);
        assert!(ingress_playing(&net), "sensory input must see the resume");
    }

    #[test]
    fn an_operator_stop_during_a_resource_pause_is_kept() {
        let mut net = playing_network();
        pause_for_resources(&mut net, "test: memory critical");
        apply_control_to_managed_network(&mut net, proto::control_update::Action::Stop);

        assert!(!resume_after_resources(&mut net, "test: memory recovered"));
        assert!(!net.playing);
        assert!(!ingress_playing(&net));
    }

    #[test]
    fn a_stopped_network_is_not_started_by_the_pacer() {
        let mut net = playing_network();
        apply_control_to_managed_network(&mut net, proto::control_update::Action::Stop);
        pause_for_resources(&mut net, "test: memory critical");
        assert!(!net.resource_paused);

        assert!(!resume_after_resources(&mut net, "test: memory recovered"));
        assert!(!net.playing);
    }

    #[test]
    fn an_operator_start_during_a_resource_pause_clears_the_pending_resume() {
        let mut net = playing_network();
        pause_for_resources(&mut net, "test: memory critical");
        apply_control_to_managed_network(&mut net, proto::control_update::Action::Start);
        assert!(net.playing);
        assert!(!net.resource_paused);

        // A later operator stop must then survive the pacer's resume.
        apply_control_to_managed_network(&mut net, proto::control_update::Action::Stop);
        assert!(!resume_after_resources(&mut net, "test: memory recovered"));
        assert!(!net.playing);
    }
}
