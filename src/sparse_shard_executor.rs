// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Indexed (CSR) whole-brain-scale executor of the stable reference kernel.
//!
//! [`crate::shard_executor::StableShardExecutor`] is the complete-fabric
//! reference oracle. It clones the whole fabric before every event, scans
//! every synapse to find a neuron's inputs and outputs, encodes payloads as
//! JSON and keeps its deduplication window and commit history for life.
//! That is the right shape for an oracle and the wrong one for a connectome
//! of 10^5 neurons and 10^7-10^8 synapses.
//!
//! This executor applies the same transition rule over the same compiled
//! [`CompiledExecutionPlan`], with memory and time that scale with synapses
//! and committed events:
//!
//! - **State layout.** Stable identities map to generation-scoped dense
//!   indices (specification 9.4) in ascending identity order, so dense order
//!   is canonical order. Neuron state is a structure of arrays. Outgoing
//!   synapses are stored in compressed sparse rows by source.
//! - **Transition rule (unchanged).** `membrane += charge × FIXED_POINT_SCALE`
//!   (checked); the target fires when `tag >= refractory_until` and
//!   `membrane >= threshold`, then resets to 0, becomes refractory until
//!   `(tick + 1, 0)` and gains `FIXED_POINT_SCALE` adaptation. Every synapse
//!   into the target records the transition (`release_state += charge`,
//!   `plasticity_trace += FIXED_POINT_SCALE`). A firing emits one child per
//!   outgoing synapse at `tag.advance(delay)` carrying
//!   `weight / FIXED_POINT_SCALE`, with the reference's child identity.
//! - **Bookkeeping groups.** Every transition into a target adds the same
//!   amounts to every synapse into it, so those fields are stored once per
//!   (target, owner shard) group. Each group has exactly one owner shard
//!   (INV-014); a synapse's fields are the group's values.
//! - **Order.** Events wait in per-tag buckets and are committed in
//!   canonical `(tag, stage, source, target, event)` order. A transition
//!   only emits to strictly later tags, so a tag's set of events is fixed
//!   before it is processed.
//! - **Atomic transitions.** Every check (arithmetic, tag overflow, queue
//!   bounds) runs before any mutation, so a failed transition leaves the
//!   executor unchanged and stays pending; earlier transitions stay
//!   committed, exactly as in the reference.
//! - **Closure.** [`SparseShardExecutor::run_tick`] commits every event of
//!   one tick and then proves the tick closed: the executor holds the
//!   complete fabric and admits nothing at a closed tick. Exceeding the
//!   per-tick transition budget is reported as non-convergence; the
//!   unprocessed events stay pending (INV-006).
//! - **Bounded memory.** Pending events are bounded per shard (as the
//!   reference's queue capacity). There is no lifetime deduplication window
//!   or commit history; committed work is reported through the observer
//!   seam ([`crate::execution_observer`]) instead.
//!
//! Deliberate differences from the reference, outside the transition rule:
//!
//! - an external input whose tick is already closed is rejected
//!   (`ClosedTick`), where the reference would recognise an exact
//!   retransmission of a committed event as a duplicate;
//! - a child-identity collision is detected where it could make the order
//!   ambiguous (same tag, source and target), not against every event ever
//!   admitted; with 64-bit identities neither check is expected to trigger;
//! - there is no lifetime deduplication capacity, so the reference's
//!   `DedupeWindowFull` never occurs here.
//!
//! Equivalence with the reference is tested in
//! `tests/sparse_shard_executor.rs`.

use crate::authoritative_shard::{FIXED_POINT_SCALE, StableNeuronState, StableSynapseState};
use crate::deterministic::{
    BrainId, EventId, EventStage, LogicalTag, NeuronId, PartitionGeneration, PrimitiveError,
    RouteId, ShardId, StateDigest, StreamingStateDigest, SynapseId, TopologyGeneration,
};
use crate::execution_observer::{
    NeuronStateView, NoObserver, ObservedTransition, StableExecutionObserver,
};
use crate::shard_executor::{AdmissionOutcome, child_event_id_finish, child_event_id_prefix};
use crate::topology_model::{CompiledExecutionPlan, TopologyGenerationModel};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use thiserror::Error;

pub const SPARSE_SHARD_EXECUTOR_SCHEMA_VERSION: u32 = 1;

const EXTERNAL: u32 = u32::MAX;

/// Resource bounds of one executor. Both are admission/settling limits, not
/// biological parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseExecutorLimits {
    /// Pending events per virtual shard (the reference's queue capacity).
    pub queue_capacity_per_shard: usize,
    /// Committed transitions per tick before the tick is reported as
    /// non-convergent.
    pub max_transitions_per_tick: u64,
}

impl Default for SparseExecutorLimits {
    fn default() -> Self {
        Self {
            queue_capacity_per_shard: 1 << 26,
            max_transitions_per_tick: 1 << 32,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SparseExecutionError {
    #[error("executor limits must be positive")]
    InvalidLimits,
    #[error(
        "synapse {synapse} has split mutable-field ownership, which this kernel cannot safely combine"
    )]
    SplitSynapseOwnership { synapse: SynapseId },
    #[error("compiled plan does not match the topology: {0}")]
    PlanMismatch(String),
    #[error("{0} exceeds the 32-bit dense index range of this executor")]
    IndexOverflow(&'static str),
    #[error("synapse {synapse} has delay {delay} ticks, beyond the supported 32-bit range")]
    DelayOutOfRange { synapse: SynapseId, delay: u64 },
    #[error("neuron {0} is not present in the compiled topology")]
    UnknownNeuron(NeuronId),
    #[error("synapse index {0} is out of range")]
    UnknownSynapse(usize),
    #[error("shard {shard} pending queue reached its bound {capacity}")]
    QueueFull { shard: ShardId, capacity: usize },
    #[error("event {event} was reused with different content")]
    ConflictingDuplicate { event: EventId },
    #[error("event tag {received} precedes executor tag {current}")]
    BackwardsTag {
        current: LogicalTag,
        received: LogicalTag,
    },
    #[error("tick {tick} is already closed")]
    ClosedTick { tick: u64 },
    #[error("ticks must be closed in order: the next open tick is {expected}, not {actual}")]
    TickOrder { expected: u64, actual: u64 },
    #[error("a parameter change must take effect at the next open tick {expected}, not {actual}")]
    InvalidBoundary { expected: u64, actual: u64 },
    #[error(
        "generated child event ID {0} collides with another event at the same tag, source and target"
    )]
    EventIdCollision(EventId),
    #[error(
        "tick {tick} exceeded its settling budget of {budget} transitions: non-convergence, not quiescence"
    )]
    NonConvergence { tick: u64, budget: u64 },
    #[error("stable biology arithmetic overflow at event {0}")]
    Overflow(EventId),
    #[error("stable primitive rejected the event: {0}")]
    Primitive(#[from] PrimitiveError),
}

/// An input admitted from outside the fabric (for example a sensory spike).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalInput {
    pub event: EventId,
    pub target: NeuronId,
    pub tag: LogicalTag,
    /// Charge in kernel model units.
    pub charge: i64,
}

/// What one closed tick committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickSummary {
    pub tick: u64,
    pub transitions: u64,
    pub fired: u64,
    pub emitted: u64,
}

/// Measured resident bytes of the executor's owned arrays (specification
/// 9.5). Capacities are counted, so this is what the allocator holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseMemoryReport {
    pub graph_bytes: u64,
    pub weight_bytes: u64,
    pub neuron_state_bytes: u64,
    pub synapse_group_bytes: u64,
    pub pending_bytes: u64,
}

impl SparseMemoryReport {
    pub fn total(&self) -> u64 {
        self.graph_bytes
            + self.weight_bytes
            + self.neuron_state_bytes
            + self.synapse_group_bytes
            + self.pending_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingEvent {
    /// Dense source index, or `EXTERNAL`.
    source: u32,
    target: u32,
    /// Dense synapse index, or `EXTERNAL`.
    synapse: u32,
    event: EventId,
    charge: i64,
}

impl PendingEvent {
    /// Canonical order within one tag. All events here are
    /// `SynapticTransition`s, so the stage is constant; dense order is
    /// identity order, and an external source (identity 0) sorts first.
    #[inline]
    fn key(&self) -> (u64, u32, u64) {
        let source = if self.source == EXTERNAL {
            0
        } else {
            u64::from(self.source) + 1
        };
        (source, self.target, self.event.raw())
    }
}

/// Immutable compiled graph, shared between clones.
#[derive(Debug)]
struct SparseGraph {
    brain_id: BrainId,
    topology_generation: TopologyGeneration,
    partition_generation: PartitionGeneration,
    neuron_ids: Vec<NeuronId>,
    neuron_shard: Vec<u32>,
    shard_ids: Vec<ShardId>,
    /// `out_offsets[n]..out_offsets[n + 1]` are the outgoing synapses of
    /// neuron `n`, ordered by (delay, target, synapse identity).
    out_offsets: Vec<u64>,
    syn_target: Vec<u32>,
    syn_id: Vec<SynapseId>,
    syn_delay: Vec<u32>,
    /// The synapse crosses zero-delay components, so its events carry the
    /// route whose identity is the synapse identity.
    syn_routed: Vec<bool>,
    syn_owner: Vec<u32>,
    /// Bookkeeping groups are ordered by (target, owner), so the groups of
    /// neuron `n` are `in_group_offsets[n]..in_group_offsets[n + 1]`.
    in_group_offsets: Vec<u32>,
    group_owner: Vec<u32>,
}

impl SparseGraph {
    fn out_range(&self, neuron: usize) -> Range<usize> {
        self.out_offsets[neuron] as usize..self.out_offsets[neuron + 1] as usize
    }

    fn groups_of(&self, neuron: usize) -> Range<usize> {
        self.in_group_offsets[neuron] as usize..self.in_group_offsets[neuron + 1] as usize
    }

    fn bytes(&self) -> u64 {
        fn cap<T>(values: &Vec<T>) -> u64 {
            (values.capacity() * std::mem::size_of::<T>()) as u64
        }
        cap(&self.neuron_ids)
            + cap(&self.neuron_shard)
            + cap(&self.shard_ids)
            + cap(&self.out_offsets)
            + cap(&self.syn_target)
            + cap(&self.syn_id)
            + cap(&self.syn_delay)
            + cap(&self.syn_routed)
            + cap(&self.syn_owner)
            + cap(&self.in_group_offsets)
            + cap(&self.group_owner)
    }
}

/// Indexed executor of the stable reference kernel. See the module
/// documentation.
#[derive(Debug, Clone)]
pub struct SparseShardExecutor {
    graph: Arc<SparseGraph>,
    weights: Arc<Vec<i64>>,
    membrane: Vec<i64>,
    threshold: Vec<i64>,
    refractory_until: Vec<LogicalTag>,
    adaptation: Vec<i64>,
    group_release: Vec<i64>,
    group_trace: Vec<i64>,
    shard_committed: Vec<LogicalTag>,
    pending: BTreeMap<LogicalTag, Vec<PendingEvent>>,
    pending_per_shard: Vec<usize>,
    pending_external: BTreeMap<EventId, ExternalInput>,
    current_tag: LogicalTag,
    next_open_tick: u64,
    committed_transitions: u64,
    limits: SparseExecutorLimits,
    scratch_children: Vec<(LogicalTag, PendingEvent)>,
    scratch_needed: Vec<usize>,
    scratch_touched: Vec<u32>,
}

impl SparseShardExecutor {
    /// Compile the executor from a topology and its validated plan. The
    /// thresholds and weights are the kernel's fixed-point initial
    /// parameters, exactly as
    /// [`crate::shard_executor::StableShardExecutor::from_topology_with_parameters`]
    /// takes them.
    pub fn from_plan(
        brain_id: BrainId,
        topology: &TopologyGenerationModel,
        plan: &CompiledExecutionPlan,
        threshold_of: impl Fn(NeuronId) -> i64,
        weight_of: impl Fn(SynapseId) -> i64,
        limits: SparseExecutorLimits,
    ) -> Result<Self, SparseExecutionError> {
        if limits.queue_capacity_per_shard == 0 || limits.max_transitions_per_tick == 0 {
            return Err(SparseExecutionError::InvalidLimits);
        }
        if plan.topology_generation() != topology.generation {
            return Err(SparseExecutionError::PlanMismatch(format!(
                "plan topology generation {} differs from topology generation {}",
                plan.topology_generation(),
                topology.generation
            )));
        }
        if plan.synapse_count() != topology.synapse_count() {
            return Err(SparseExecutionError::PlanMismatch(format!(
                "plan owns {} synapses, topology has {}",
                plan.synapse_count(),
                topology.synapse_count()
            )));
        }
        let neuron_ids = topology.neurons().map(|n| n.id).collect::<Vec<_>>();
        if neuron_ids.len() >= EXTERNAL as usize {
            return Err(SparseExecutionError::IndexOverflow("neuron count"));
        }
        let synapse_count = topology.synapse_count();
        if synapse_count >= EXTERNAL as usize {
            return Err(SparseExecutionError::IndexOverflow("synapse count"));
        }
        let mut shard_ids = plan.shard_ids().collect::<Vec<_>>();
        shard_ids.sort_unstable();
        shard_ids.dedup();
        if shard_ids.len() >= EXTERNAL as usize {
            return Err(SparseExecutionError::IndexOverflow("shard count"));
        }
        let shard_index = |shard: ShardId| {
            shard_ids
                .binary_search(&shard)
                .map(|index| index as u32)
                .map_err(|_| {
                    SparseExecutionError::PlanMismatch(format!("shard {shard} is not planned"))
                })
        };
        let mut neuron_shard = Vec::with_capacity(neuron_ids.len());
        let mut neuron_component = Vec::with_capacity(neuron_ids.len());
        for id in &neuron_ids {
            let owner = plan.neuron_owner(*id).ok_or_else(|| {
                SparseExecutionError::PlanMismatch(format!("neuron {id} has no owner"))
            })?;
            neuron_shard.push(shard_index(owner)?);
            neuron_component.push(plan.component_for_neuron(*id).ok_or_else(|| {
                SparseExecutionError::PlanMismatch(format!("neuron {id} has no component"))
            })?);
        }
        let index_of = |id: NeuronId| {
            neuron_ids
                .binary_search(&id)
                .map(|index| index as u32)
                .map_err(|_| SparseExecutionError::UnknownNeuron(id))
        };

        // Compressed rows by source, then (delay, target, identity) within a
        // row so a firing's children for one delay are contiguous.
        let mut out_degree = vec![0u64; neuron_ids.len() + 1];
        for synapse in topology.synapses() {
            out_degree[index_of(synapse.source)? as usize + 1] += 1;
        }
        let mut out_offsets = out_degree;
        for index in 1..out_offsets.len() {
            out_offsets[index] += out_offsets[index - 1];
        }
        let mut cursor = out_offsets.clone();
        let mut syn_target = vec![0u32; synapse_count];
        let mut syn_id = vec![SynapseId::new(1)?; synapse_count];
        let mut syn_delay = vec![0u32; synapse_count];
        let mut syn_routed = vec![false; synapse_count];
        let mut syn_owner = vec![0u32; synapse_count];
        for synapse in topology.synapses() {
            let source = index_of(synapse.source)? as usize;
            let target = index_of(synapse.target)?;
            let slot = cursor[source] as usize;
            cursor[source] += 1;
            let ownership = plan.ownership(synapse.id).ok_or_else(|| {
                SparseExecutionError::PlanMismatch(format!(
                    "synapse {} has no ownership record",
                    synapse.id
                ))
            })?;
            if ownership.terminal_owner != ownership.weight_owner
                || ownership.terminal_owner != ownership.release_owner
                || ownership.terminal_owner != ownership.plasticity_owner
            {
                return Err(SparseExecutionError::SplitSynapseOwnership {
                    synapse: synapse.id,
                });
            }
            let from = neuron_component[source];
            let to = neuron_component[target as usize];
            let routed = from != to;
            if routed {
                let route_id = RouteId::new(synapse.id.raw())?;
                plan.validate_event(
                    plan.topology_generation(),
                    plan.partition_generation(),
                    from,
                    to,
                    Some(route_id),
                )
                .map_err(|error| SparseExecutionError::PlanMismatch(error.to_string()))?;
            }
            syn_target[slot] = target;
            syn_id[slot] = synapse.id;
            syn_delay[slot] = u32::try_from(synapse.delay_ticks).map_err(|_| {
                SparseExecutionError::DelayOutOfRange {
                    synapse: synapse.id,
                    delay: synapse.delay_ticks,
                }
            })?;
            syn_routed[slot] = routed;
            syn_owner[slot] = shard_index(ownership.terminal_owner)?;
        }
        drop(cursor);
        for neuron in 0..neuron_ids.len() {
            let range = out_offsets[neuron] as usize..out_offsets[neuron + 1] as usize;
            if range.len() < 2 {
                continue;
            }
            let mut order = range.clone().collect::<Vec<_>>();
            order.sort_unstable_by_key(|&slot| (syn_delay[slot], syn_target[slot], syn_id[slot]));
            let permute = |values: &mut [u32]| {
                let copy = order.iter().map(|&slot| values[slot]).collect::<Vec<_>>();
                values[range.clone()].copy_from_slice(&copy);
            };
            permute(&mut syn_target);
            permute(&mut syn_delay);
            permute(&mut syn_owner);
            let ids = order.iter().map(|&slot| syn_id[slot]).collect::<Vec<_>>();
            syn_id[range.clone()].copy_from_slice(&ids);
            let routed = order
                .iter()
                .map(|&slot| syn_routed[slot])
                .collect::<Vec<_>>();
            syn_routed[range.clone()].copy_from_slice(&routed);
        }

        // One bookkeeping group per (target, owner shard).
        let mut pairs = syn_target
            .iter()
            .zip(&syn_owner)
            .map(|(&target, &owner)| (u64::from(target) << 32) | u64::from(owner))
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        pairs.dedup();
        let mut in_group_offsets = vec![0u32; neuron_ids.len() + 1];
        let mut group_owner = Vec::with_capacity(pairs.len());
        for pair in &pairs {
            in_group_offsets[(pair >> 32) as usize + 1] += 1;
            group_owner.push(*pair as u32);
        }
        for index in 1..in_group_offsets.len() {
            in_group_offsets[index] += in_group_offsets[index - 1];
        }
        drop(pairs);

        let weights = syn_id.iter().map(|id| weight_of(*id)).collect::<Vec<_>>();
        let threshold = neuron_ids
            .iter()
            .map(|id| threshold_of(*id))
            .collect::<Vec<_>>();
        let neuron_count = neuron_ids.len();
        let group_count = group_owner.len();
        let shard_count = shard_ids.len();
        let graph = SparseGraph {
            brain_id,
            topology_generation: topology.generation,
            partition_generation: plan.partition_generation(),
            neuron_ids,
            neuron_shard,
            shard_ids,
            out_offsets,
            syn_target,
            syn_id,
            syn_delay,
            syn_routed,
            syn_owner,
            in_group_offsets,
            group_owner,
        };
        Ok(Self {
            graph: Arc::new(graph),
            weights: Arc::new(weights),
            membrane: vec![0; neuron_count],
            threshold,
            refractory_until: vec![LogicalTag::ZERO; neuron_count],
            adaptation: vec![0; neuron_count],
            group_release: vec![FIXED_POINT_SCALE; group_count],
            group_trace: vec![0; group_count],
            shard_committed: vec![LogicalTag::ZERO; shard_count],
            pending: BTreeMap::new(),
            pending_per_shard: vec![0; shard_count],
            pending_external: BTreeMap::new(),
            current_tag: LogicalTag::ZERO,
            next_open_tick: 0,
            committed_transitions: 0,
            limits,
            scratch_children: Vec::new(),
            scratch_needed: vec![0; shard_count],
            scratch_touched: Vec::new(),
        })
    }

    pub fn brain_id(&self) -> BrainId {
        self.graph.brain_id
    }

    pub fn topology_generation(&self) -> TopologyGeneration {
        self.graph.topology_generation
    }

    pub fn partition_generation(&self) -> PartitionGeneration {
        self.graph.partition_generation
    }

    pub fn limits(&self) -> SparseExecutorLimits {
        self.limits
    }

    pub fn neuron_count(&self) -> usize {
        self.graph.neuron_ids.len()
    }

    pub fn synapse_count(&self) -> usize {
        self.graph.syn_id.len()
    }

    pub fn shard_count(&self) -> usize {
        self.graph.shard_ids.len()
    }

    pub fn current_tag(&self) -> LogicalTag {
        self.current_tag
    }

    /// Every tick before this one is closed.
    pub fn next_open_tick(&self) -> u64 {
        self.next_open_tick
    }

    pub fn committed_transitions(&self) -> u64 {
        self.committed_transitions
    }

    pub fn total_pending(&self) -> usize {
        self.pending_per_shard.iter().sum()
    }

    pub fn pending_count(&self, shard: ShardId) -> Option<usize> {
        let index = self.graph.shard_ids.binary_search(&shard).ok()?;
        Some(self.pending_per_shard[index])
    }

    /// Tag of the next event in canonical order, if any is pending.
    pub fn next_pending_tag(&self) -> Option<LogicalTag> {
        self.pending.keys().next().copied()
    }

    /// Generation-scoped dense index of a stable neuron identity.
    pub fn neuron_index(&self, neuron: NeuronId) -> Option<usize> {
        self.graph.neuron_ids.binary_search(&neuron).ok()
    }

    pub fn neuron_id(&self, index: usize) -> Option<NeuronId> {
        self.graph.neuron_ids.get(index).copied()
    }

    pub fn shard_of(&self, index: usize) -> Option<ShardId> {
        let shard = *self.graph.neuron_shard.get(index)?;
        Some(self.graph.shard_ids[shard as usize])
    }

    pub fn neuron_state_at(&self, index: usize) -> Option<StableNeuronState> {
        Some(StableNeuronState {
            id: *self.graph.neuron_ids.get(index)?,
            membrane: self.membrane[index],
            threshold: self.threshold[index],
            refractory_until: self.refractory_until[index],
            adaptation: self.adaptation[index],
        })
    }

    /// Dense indices of the outgoing synapses of neuron `index`.
    pub fn outgoing(&self, index: usize) -> Range<usize> {
        if index >= self.neuron_count() {
            return 0..0;
        }
        self.graph.out_range(index)
    }

    pub fn synapse_id(&self, synapse: usize) -> Option<SynapseId> {
        self.graph.syn_id.get(synapse).copied()
    }

    pub fn synapse_weight(&self, synapse: usize) -> Option<i64> {
        self.weights.get(synapse).copied()
    }

    /// The complete state of one synapse, in the reference's representation.
    pub fn synapse_state(&self, synapse: usize) -> Option<StableSynapseState> {
        let graph = &*self.graph;
        let id = *graph.syn_id.get(synapse)?;
        let target = graph.syn_target[synapse] as usize;
        let owner = graph.syn_owner[synapse];
        let group = graph
            .groups_of(target)
            .find(|&group| graph.group_owner[group] == owner)
            .expect("every synapse belongs to its (target, owner) group");
        let source = graph
            .out_offsets
            .partition_point(|&offset| offset as usize <= synapse)
            - 1;
        Some(StableSynapseState {
            id,
            source: graph.neuron_ids[source],
            target: graph.neuron_ids[target],
            weight: self.weights[synapse],
            delay_ticks: u64::from(graph.syn_delay[synapse]),
            release_state: self.group_release[group],
            plasticity_trace: self.group_trace[group],
        })
    }

    pub fn memory_report(&self) -> SparseMemoryReport {
        fn cap<T>(values: &Vec<T>) -> u64 {
            (values.capacity() * std::mem::size_of::<T>()) as u64
        }
        let pending = self
            .pending
            .values()
            .map(|bucket| cap(bucket) + 48)
            .sum::<u64>()
            + (self.pending_external.len() * (std::mem::size_of::<ExternalInput>() + 16)) as u64;
        SparseMemoryReport {
            graph_bytes: self.graph.bytes(),
            weight_bytes: cap(&*self.weights),
            neuron_state_bytes: cap(&self.membrane)
                + cap(&self.threshold)
                + cap(&self.refractory_until)
                + cap(&self.adaptation)
                + cap(&self.shard_committed)
                + cap(&self.pending_per_shard),
            synapse_group_bytes: cap(&self.group_release) + cap(&self.group_trace),
            pending_bytes: pending,
        }
    }

    /// Admit an external input before its tick is processed. An exact
    /// retransmission of a pending input is idempotent; reuse of its
    /// identity with different content is rejected before any mutation.
    pub fn admit_external(
        &mut self,
        input: ExternalInput,
    ) -> Result<AdmissionOutcome, SparseExecutionError> {
        let target = self
            .neuron_index(input.target)
            .ok_or(SparseExecutionError::UnknownNeuron(input.target))?;
        let shard_index = self.graph.neuron_shard[target] as usize;
        let shard = self.graph.shard_ids[shard_index];
        if let Some(previous) = self.pending_external.get(&input.event) {
            if *previous == input {
                return Ok(AdmissionOutcome::Duplicate { shard });
            }
            return Err(SparseExecutionError::ConflictingDuplicate { event: input.event });
        }
        if input.tag < self.current_tag {
            return Err(SparseExecutionError::BackwardsTag {
                current: self.current_tag,
                received: input.tag,
            });
        }
        if input.tag.tick < self.next_open_tick {
            return Err(SparseExecutionError::ClosedTick {
                tick: input.tag.tick,
            });
        }
        if self.pending_per_shard[shard_index] >= self.limits.queue_capacity_per_shard {
            return Err(SparseExecutionError::QueueFull {
                shard,
                capacity: self.limits.queue_capacity_per_shard,
            });
        }
        self.pending
            .entry(input.tag)
            .or_default()
            .push(PendingEvent {
                source: EXTERNAL,
                target: target as u32,
                synapse: EXTERNAL,
                event: input.event,
                charge: input.charge,
            });
        self.pending_per_shard[shard_index] += 1;
        self.pending_external.insert(input.event, input);
        Ok(AdmissionOutcome::Accepted { shard })
    }

    /// Change one synapse's weight at the next tick boundary. The change is
    /// visible to transitions at tags `>= (tick, 0)` (INV-009): children
    /// emitted from then on carry the new weight, and children already
    /// pending keep the charge they were emitted with. Returns the previous
    /// weight.
    pub fn set_synapse_weight(
        &mut self,
        synapse: usize,
        weight: i64,
        effective_tick: u64,
    ) -> Result<i64, SparseExecutionError> {
        if effective_tick != self.next_open_tick {
            return Err(SparseExecutionError::InvalidBoundary {
                expected: self.next_open_tick,
                actual: effective_tick,
            });
        }
        if synapse >= self.synapse_count() {
            return Err(SparseExecutionError::UnknownSynapse(synapse));
        }
        let weights = Arc::make_mut(&mut self.weights);
        Ok(std::mem::replace(&mut weights[synapse], weight))
    }

    /// Commit every event of `tick` (including its zero-delay microstep
    /// cascades) in canonical order, then close the tick.
    pub fn run_tick<O: StableExecutionObserver>(
        &mut self,
        tick: u64,
        observer: &mut O,
    ) -> Result<TickSummary, SparseExecutionError> {
        if tick != self.next_open_tick {
            return Err(SparseExecutionError::TickOrder {
                expected: self.next_open_tick,
                actual: tick,
            });
        }
        let mut summary = TickSummary {
            tick,
            transitions: 0,
            fired: 0,
            emitted: 0,
        };
        loop {
            let Some(entry) = self.pending.first_entry() else {
                break;
            };
            if entry.key().tick > tick {
                break;
            }
            let tag = *entry.key();
            let mut events = entry.remove();
            events.sort_unstable_by_key(PendingEvent::key);
            if let Some(pair) = events
                .windows(2)
                .find(|pair| pair[0].key() == pair[1].key())
            {
                let event = pair[1].event;
                self.pending.insert(tag, events);
                return Err(SparseExecutionError::EventIdCollision(event));
            }
            for index in 0..events.len() {
                if summary.transitions >= self.limits.max_transitions_per_tick {
                    self.pending.insert(tag, events.split_off(index));
                    return Err(SparseExecutionError::NonConvergence {
                        tick,
                        budget: self.limits.max_transitions_per_tick,
                    });
                }
                match self.commit_transition(tag, events[index], observer) {
                    Ok((fired, emitted)) => {
                        summary.transitions += 1;
                        summary.fired += u64::from(fired);
                        summary.emitted += emitted;
                    }
                    Err(error) => {
                        self.pending.insert(tag, events.split_off(index));
                        return Err(error);
                    }
                }
            }
        }
        self.next_open_tick = tick
            .checked_add(1)
            .ok_or(PrimitiveError::LogicalTimeOverflow {
                operation: "closing a tick",
            })?;
        observer.tick_closed(tick, &*self);
        Ok(summary)
    }

    /// As [`Self::run_tick`] without an observer.
    pub fn run_tick_unobserved(&mut self, tick: u64) -> Result<TickSummary, SparseExecutionError> {
        self.run_tick(tick, &mut NoObserver)
    }

    /// Validate, then apply, one transition. Nothing is mutated unless every
    /// check passes.
    fn commit_transition<O: StableExecutionObserver>(
        &mut self,
        tag: LogicalTag,
        event: PendingEvent,
        observer: &mut O,
    ) -> Result<(bool, u64), SparseExecutionError> {
        let graph: &SparseGraph = &self.graph;
        let target = event.target as usize;
        let overflow = || SparseExecutionError::Overflow(event.event);
        let delta = event
            .charge
            .checked_mul(FIXED_POINT_SCALE)
            .ok_or_else(overflow)?;
        let mut membrane = self.membrane[target]
            .checked_add(delta)
            .ok_or_else(overflow)?;
        let fired = tag >= self.refractory_until[target] && membrane >= self.threshold[target];
        let (refractory, adaptation) = if fired {
            membrane = 0;
            (
                tag.positive_delay(1).map_err(|_| overflow())?,
                self.adaptation[target]
                    .checked_add(FIXED_POINT_SCALE)
                    .ok_or_else(overflow)?,
            )
        } else {
            (self.refractory_until[target], self.adaptation[target])
        };
        let groups = graph.groups_of(target);
        for group in groups.clone() {
            self.group_release[group]
                .checked_add(event.charge)
                .ok_or_else(overflow)?;
            self.group_trace[group]
                .checked_add(FIXED_POINT_SCALE)
                .ok_or_else(overflow)?;
        }

        let target_shard = graph.neuron_shard[target] as usize;
        self.scratch_children.clear();
        if fired {
            // Rows are ordered by delay: the child tag and the shared part
            // of the child identity change only when the delay does.
            let mut current: Option<(u32, LogicalTag, u64)> = None;
            for synapse in graph.out_range(target) {
                let delay = graph.syn_delay[synapse];
                let (child_tag, prefix) = match current {
                    Some((d, child_tag, prefix)) if d == delay => (child_tag, prefix),
                    _ => match tag.advance(u64::from(delay)) {
                        Ok(child_tag) => {
                            let prefix = child_event_id_prefix(event.event.raw(), child_tag);
                            current = Some((delay, child_tag, prefix));
                            (child_tag, prefix)
                        }
                        Err(error) => {
                            reset_counts(&mut self.scratch_needed, &mut self.scratch_touched);
                            return Err(error.into());
                        }
                    },
                };
                let child_target = graph.syn_target[synapse];
                let child_event = EventId::new(child_event_id_finish(
                    prefix,
                    graph.syn_id[synapse].raw(),
                    graph.neuron_ids[child_target as usize].raw(),
                    child_tag.tick,
                ))?;
                self.scratch_children.push((
                    child_tag,
                    PendingEvent {
                        source: event.target,
                        target: child_target,
                        synapse: synapse as u32,
                        event: child_event,
                        charge: self.weights[synapse] / FIXED_POINT_SCALE,
                    },
                ));
                let shard = graph.neuron_shard[child_target as usize];
                if self.scratch_needed[shard as usize] == 0 {
                    self.scratch_touched.push(shard);
                }
                self.scratch_needed[shard as usize] += 1;
            }
            let capacity = self.limits.queue_capacity_per_shard;
            let full = self.scratch_touched.iter().copied().find(|&shard| {
                let shard = shard as usize;
                self.pending_per_shard[shard] - usize::from(shard == target_shard)
                    + self.scratch_needed[shard]
                    > capacity
            });
            if full.is_some() {
                reset_counts(&mut self.scratch_needed, &mut self.scratch_touched);
                // Report the queue the reference reports: the first child, in
                // its admission order (owner shard, then synapse identity),
                // that finds its target shard full. Failure path only.
                let mut order = self
                    .scratch_children
                    .iter()
                    .map(|(_, child)| {
                        let synapse = child.synapse as usize;
                        (
                            graph.syn_owner[synapse],
                            graph.syn_id[synapse],
                            graph.neuron_shard[child.target as usize] as usize,
                        )
                    })
                    .collect::<Vec<_>>();
                order.sort_unstable();
                let mut queued = self.pending_per_shard.clone();
                queued[target_shard] -= 1;
                let shard = order
                    .into_iter()
                    .find_map(|(_, _, shard)| {
                        if queued[shard] >= capacity {
                            Some(shard)
                        } else {
                            queued[shard] += 1;
                            None
                        }
                    })
                    .expect("a full shard was found above");
                return Err(SparseExecutionError::QueueFull {
                    shard: graph.shard_ids[shard],
                    capacity,
                });
            }
        }

        // Commit.
        self.membrane[target] = membrane;
        self.refractory_until[target] = refractory;
        self.adaptation[target] = adaptation;
        for group in groups {
            self.group_release[group] += event.charge;
            self.group_trace[group] += FIXED_POINT_SCALE;
        }
        self.shard_committed[target_shard] = tag;
        self.pending_per_shard[target_shard] -= 1;
        for &shard in &self.scratch_touched {
            self.pending_per_shard[shard as usize] += self.scratch_needed[shard as usize];
        }
        reset_counts(&mut self.scratch_needed, &mut self.scratch_touched);
        let emitted = self.scratch_children.len() as u64;
        let mut index = 0;
        while index < self.scratch_children.len() {
            let child_tag = self.scratch_children[index].0;
            let end = self.scratch_children[index..]
                .iter()
                .position(|(tag, _)| *tag != child_tag)
                .map_or(self.scratch_children.len(), |offset| index + offset);
            self.pending.entry(child_tag).or_default().extend(
                self.scratch_children[index..end]
                    .iter()
                    .map(|(_, child)| *child),
            );
            index = end;
        }
        if event.source == EXTERNAL {
            self.pending_external.remove(&event.event);
        }
        self.current_tag = self.current_tag.max(tag);
        self.committed_transitions += 1;

        if O::OBSERVES_TRANSITIONS {
            let route = if event.synapse != EXTERNAL && graph.syn_routed[event.synapse as usize] {
                RouteId::new(graph.syn_id[event.synapse as usize].raw()).ok()
            } else {
                None
            };
            observer.transition_committed(&ObservedTransition {
                tag,
                stage: EventStage::SynapticTransition,
                event: event.event,
                source: (event.source != EXTERNAL).then(|| graph.neuron_ids[event.source as usize]),
                target: graph.neuron_ids[target],
                shard: graph.shard_ids[target_shard],
                route,
                charge: event.charge,
                fired,
                membrane_after: membrane,
                emitted: u32::try_from(emitted).unwrap_or(u32::MAX),
            });
        }
        Ok((fired, emitted))
    }

    /// Digest of the biological state and pending work, independent of the
    /// virtual-shard partition: neuron states in identity order, synapse
    /// states in compiled row order, pending events in canonical order.
    pub fn biological_digest(&self) -> StateDigest {
        let mut digest = StreamingStateDigest::new();
        digest.update(b"aarnn:sparse-shard-executor:v1\0");
        digest.update(&self.graph.topology_generation.raw().to_be_bytes());
        digest.update(&self.current_tag.tick.to_be_bytes());
        digest.update(&self.current_tag.microstep.to_be_bytes());
        digest.update(&self.next_open_tick.to_be_bytes());
        for index in 0..self.neuron_count() {
            digest.update(&self.graph.neuron_ids[index].raw().to_be_bytes());
            digest.update(&self.membrane[index].to_be_bytes());
            digest.update(&self.threshold[index].to_be_bytes());
            digest.update(&self.refractory_until[index].tick.to_be_bytes());
            digest.update(&self.refractory_until[index].microstep.to_be_bytes());
            digest.update(&self.adaptation[index].to_be_bytes());
        }
        for synapse in 0..self.synapse_count() {
            let state = self
                .synapse_state(synapse)
                .expect("synapse index is in range");
            digest.update(&state.id.raw().to_be_bytes());
            digest.update(&state.weight.to_be_bytes());
            digest.update(&state.release_state.to_be_bytes());
            digest.update(&state.plasticity_trace.to_be_bytes());
        }
        for (tag, bucket) in &self.pending {
            let mut ordered = bucket.clone();
            ordered.sort_unstable_by_key(PendingEvent::key);
            for event in ordered {
                digest.update(&tag.tick.to_be_bytes());
                digest.update(&tag.microstep.to_be_bytes());
                digest.update(&event.key().0.to_be_bytes());
                digest.update(&event.target.to_be_bytes());
                digest.update(&event.event.raw().to_be_bytes());
                digest.update(&event.charge.to_be_bytes());
            }
        }
        digest.finish()
    }
}

fn reset_counts(needed: &mut [usize], touched: &mut Vec<u32>) {
    for &shard in touched.iter() {
        needed[shard as usize] = 0;
    }
    touched.clear();
}

impl NeuronStateView for SparseShardExecutor {
    fn neuron_state(&self, neuron: NeuronId) -> Option<StableNeuronState> {
        self.neuron_state_at(self.neuron_index(neuron)?)
    }
}
