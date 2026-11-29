// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Versioned topology, conservative zero-delay components and ownership maps.

use crate::deterministic::{
    ComponentId, LogicalTag, NeuronId, PartitionGeneration, PrimitiveError, RouteId, ShardId,
    StateDigest, SynapseId, TopologyGeneration,
};
use serde::{Deserialize, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use thiserror::Error;

/// Serialise the values of an ordered map as a JSON array without first
/// collecting references (identical bytes to serialising a `Vec<&V>`).
struct MapValues<'a, K, V>(&'a BTreeMap<K, V>);

impl<K, V: Serialize> Serialize for MapValues<'_, K, V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.values())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeuronRecord {
    pub id: NeuronId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynapseRecord {
    pub id: SynapseId,
    pub source: NeuronId,
    pub target: NeuronId,
    pub delay_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TopologyError {
    #[error("duplicate topology identity {0}")]
    DuplicateIdentity(u64),
    #[error("synapse {synapse} references a missing neuron")]
    MissingNeuron { synapse: SynapseId },
    #[error("topology proposal belongs to generation {actual}, expected {expected}")]
    StaleGeneration {
        expected: TopologyGeneration,
        actual: TopologyGeneration,
    },
    #[error("topology proposal is not at a logical boundary")]
    InvalidBoundary,
    #[error("zero-capacity shard {0}")]
    ZeroCapacityShard(ShardId),
    #[error("at least one shard is required")]
    NoShards,
    #[error("shard {0} appears more than once in the capacity inventory")]
    DuplicateShard(ShardId),
    #[error("ownership map repeats synapse {0}")]
    DuplicateOwnership(SynapseId),
    #[error("synapse {0} has no ownership record")]
    MissingOwnership(SynapseId),
    #[error("shard {shard} planned load {load} exceeds capacity {capacity}")]
    CapacityExceeded {
        shard: ShardId,
        load: u64,
        capacity: u64,
    },
    #[error("topology planner counter or load overflow")]
    NumericOverflow,
    #[error("ownership record refers to synapse {0}, which is not in the topology")]
    UnexpectedOwnership(SynapseId),
    #[error("component {0} is assigned to more than one shard")]
    DuplicateComponentAssignment(ComponentId),
    #[error("component {0} has no shard assignment")]
    MissingComponentAssignment(ComponentId),
    #[error("shard {0} is not present in the partition plan")]
    UnknownShard(ShardId),
    #[error("route {route} does not match its endpoint components")]
    RouteEndpointMismatch { route: RouteId },
    #[error("route {0} is missing from the compiled route table")]
    MissingRoute(RouteId),
    #[error(transparent)]
    Primitive(#[from] PrimitiveError),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExecutionPlanError {
    #[error("execution plan is not valid: {0}")]
    Invalid(#[from] TopologyError),
    #[error("event belongs to topology generation {actual}, expected {expected}")]
    StaleTopologyGeneration {
        expected: TopologyGeneration,
        actual: TopologyGeneration,
    },
    #[error("event belongs to partition generation {actual}, expected {expected}")]
    StalePartitionGeneration {
        expected: PartitionGeneration,
        actual: PartitionGeneration,
    },
    #[error("component {0} is not owned by the active execution plan")]
    UnknownComponent(ComponentId),
    #[error("event targets component {target}, but this executor owns {local}")]
    EventNotForComponent {
        local: ComponentId,
        target: ComponentId,
    },
    #[error("a local event cannot connect component {from} to component {to} without a route")]
    MissingLocalRoute { from: ComponentId, to: ComponentId },
    #[error("route {route} is not valid for {from} -> {to}")]
    InvalidRoute {
        route: RouteId,
        from: ComponentId,
        to: ComponentId,
    },
    #[error("execution plan activation must occur at microstep zero")]
    InvalidActivationBoundary,
    #[error("execution plan activation tag {effective} is before current tag {current}")]
    ActivationMovedBackwards {
        current: LogicalTag,
        effective: LogicalTag,
    },
    #[error("a pending execution plan is already waiting for activation")]
    PendingActivation,
    #[error("execution plan has no pending activation at {0}")]
    NoPendingActivation(LogicalTag),
    #[error("execution plan generation did not advance")]
    GenerationDidNotAdvance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroDelayComponent {
    pub id: ComponentId,
    pub members: Vec<NeuronId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentEdge {
    pub from: ComponentId,
    pub to: ComponentId,
    pub synapses: Vec<SynapseId>,
    pub positive_delay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentGraph {
    pub components: Vec<ZeroDelayComponent>,
    pub edges: Vec<ComponentEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDefinition {
    pub id: RouteId,
    pub partition_generation: PartitionGeneration,
    pub synapse: SynapseId,
    pub from: ComponentId,
    pub to: ComponentId,
    pub delay_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopologyGenerationModel {
    pub generation: TopologyGeneration,
    neurons: BTreeMap<NeuronId, NeuronRecord>,
    synapses: BTreeMap<SynapseId, SynapseRecord>,
}

impl TopologyGenerationModel {
    pub fn new(
        generation: TopologyGeneration,
        neurons: Vec<NeuronRecord>,
        synapses: Vec<SynapseRecord>,
    ) -> Result<Self, TopologyError> {
        // Validate in input order, so the first offending record is the one
        // reported, then bulk-build the ordered maps (full B-tree nodes:
        // about half the memory of one-by-one insertion at whole-brain size).
        let mut neuron_ids = HashSet::with_capacity(neurons.len());
        for neuron in &neurons {
            if !neuron_ids.insert(neuron.id) {
                return Err(TopologyError::DuplicateIdentity(neuron.id.raw()));
            }
        }
        let mut synapse_ids = HashSet::with_capacity(synapses.len());
        for synapse in &synapses {
            if !neuron_ids.contains(&synapse.source) || !neuron_ids.contains(&synapse.target) {
                return Err(TopologyError::MissingNeuron {
                    synapse: synapse.id,
                });
            }
            if !synapse_ids.insert(synapse.id) {
                return Err(TopologyError::DuplicateIdentity(synapse.id.raw()));
            }
        }
        drop(synapse_ids);
        drop(neuron_ids);
        Ok(Self {
            generation,
            neurons: neurons
                .into_iter()
                .map(|neuron| (neuron.id, neuron))
                .collect(),
            synapses: synapses
                .into_iter()
                .map(|synapse| (synapse.id, synapse))
                .collect(),
        })
    }

    pub fn neuron_count(&self) -> usize {
        self.neurons.len()
    }

    pub fn synapse_count(&self) -> usize {
        self.synapses.len()
    }

    pub fn neurons(&self) -> impl Iterator<Item = &NeuronRecord> {
        self.neurons.values()
    }

    pub fn synapses(&self) -> impl Iterator<Item = &SynapseRecord> {
        self.synapses.values()
    }

    /// Return the canonical identity of the biological topology generation.
    ///
    /// The digest is deliberately independent of dense runner layout and
    /// insertion order.  Bootstrap manifests use it to prove that the
    /// topology used to compile a stable execution plan is the topology that
    /// was authorised for the immutable checkpoint being reopened.
    pub fn digest(&self) -> StateDigest {
        #[derive(Serialize)]
        struct TopologyMaterial<'a> {
            generation: TopologyGeneration,
            neurons: MapValues<'a, NeuronId, NeuronRecord>,
            synapses: MapValues<'a, SynapseId, SynapseRecord>,
        }

        // Streamed: at whole-brain size the JSON material is gigabytes.
        crate::deterministic::single_domain_state_digest("topology-generation:v1", |writer| {
            serde_json::to_writer(
                writer,
                &TopologyMaterial {
                    generation: self.generation,
                    neurons: MapValues(&self.neurons),
                    synapses: MapValues(&self.synapses),
                },
            )
            .map_err(std::io::Error::other)
        })
        .expect("topology contains only serialisable primitives")
    }

    /// The zero-delay strongly connected components (the partition only),
    /// with each neuron's component. SCCs are unique, so this iterative
    /// Kosaraju pass yields the same partition, and therefore the same
    /// component identities, as any correct traversal; it needs no
    /// recursion, so arbitrarily long zero-delay chains cannot exhaust the
    /// stack.
    fn zero_delay_partition(&self) -> (Vec<ZeroDelayComponent>, BTreeMap<NeuronId, ComponentId>) {
        let nodes = self.neurons.keys().copied().collect::<Vec<_>>();
        let index_of = |id: NeuronId| {
            nodes
                .binary_search(&id)
                .expect("synapse endpoints were validated at construction")
        };
        let mut forward = vec![Vec::<u32>::new(); nodes.len()];
        let mut reverse = vec![Vec::<u32>::new(); nodes.len()];
        for synapse in self
            .synapses
            .values()
            .filter(|synapse| synapse.delay_ticks == 0)
        {
            let (source, target) = (index_of(synapse.source), index_of(synapse.target));
            forward[source].push(target as u32);
            reverse[target].push(source as u32);
        }
        for values in forward.iter_mut().chain(reverse.iter_mut()) {
            values.sort_unstable();
        }

        let mut visited = vec![false; nodes.len()];
        let mut order = Vec::with_capacity(nodes.len());
        let mut stack: Vec<(u32, usize)> = Vec::new();
        for root in 0..nodes.len() {
            if visited[root] {
                continue;
            }
            visited[root] = true;
            stack.push((root as u32, 0));
            while let Some((node, next)) = stack.last_mut() {
                let children = &forward[*node as usize];
                if let Some(&child) = children.get(*next) {
                    *next += 1;
                    if !visited[child as usize] {
                        visited[child as usize] = true;
                        stack.push((child, 0));
                    }
                } else {
                    order.push(*node);
                    stack.pop();
                }
            }
        }

        visited.fill(false);
        let mut groups = Vec::<Vec<NeuronId>>::new();
        let mut pending = Vec::new();
        while let Some(node) = order.pop() {
            if visited[node as usize] {
                continue;
            }
            visited[node as usize] = true;
            let mut group = Vec::new();
            pending.push(node);
            while let Some(member) = pending.pop() {
                group.push(nodes[member as usize]);
                for &source in &reverse[member as usize] {
                    if !visited[source as usize] {
                        visited[source as usize] = true;
                        pending.push(source);
                    }
                }
            }
            group.sort_unstable();
            groups.push(group);
        }
        groups.sort_by_key(|group| group[0]);
        let mut component_for = BTreeMap::new();
        let components = groups
            .into_iter()
            .enumerate()
            .map(|(index, members)| {
                let id = ComponentId::new(index as u64 + 1).expect("component index is non-zero");
                for member in &members {
                    component_for.insert(*member, id);
                }
                ZeroDelayComponent { id, members }
            })
            .collect::<Vec<_>>();
        (components, component_for)
    }

    /// The zero-delay components without the inter-component edge list
    /// (which holds every cross-component synapse and is large at
    /// whole-brain size). Identical to `zero_delay_components().components`.
    pub fn zero_delay_component_members(&self) -> Vec<ZeroDelayComponent> {
        self.zero_delay_partition().0
    }

    pub fn zero_delay_components(&self) -> ComponentGraph {
        let (components, component_for) = self.zero_delay_partition();

        let mut edges = BTreeMap::<(ComponentId, ComponentId), ComponentEdge>::new();
        for synapse in self.synapses.values() {
            let from = component_for[&synapse.source];
            let to = component_for[&synapse.target];
            if from == to && synapse.delay_ticks == 0 {
                continue;
            }
            let edge = edges.entry((from, to)).or_insert_with(|| ComponentEdge {
                from,
                to,
                synapses: Vec::new(),
                positive_delay: false,
            });
            edge.synapses.push(synapse.id);
            edge.positive_delay |= synapse.delay_ticks > 0;
        }
        let mut edges = edges.into_values().collect::<Vec<_>>();
        for edge in &mut edges {
            edge.synapses.sort_unstable();
        }
        ComponentGraph { components, edges }
    }

    pub fn apply_proposal(&self, proposal: TopologyProposal) -> Result<Self, TopologyError> {
        if proposal.base_generation != self.generation {
            return Err(TopologyError::StaleGeneration {
                expected: self.generation,
                actual: proposal.base_generation,
            });
        }
        if proposal.effective_tag.microstep != 0 {
            return Err(TopologyError::InvalidBoundary);
        }
        let mut neurons = self.neurons.values().cloned().collect::<Vec<_>>();
        neurons.extend(proposal.add_neurons);
        let mut synapses = self.synapses.values().cloned().collect::<Vec<_>>();
        synapses.extend(proposal.add_synapses);
        Self::new(
            TopologyGeneration::new(self.generation.raw().checked_add(1).ok_or(
                PrimitiveError::LogicalTimeOverflow {
                    operation: "advancing topology generation",
                },
            )?)?,
            neurons,
            synapses,
        )
    }

    /// Compile only cross-component edges into stable route identities.
    pub fn compile_routes(
        &self,
        partition_generation: PartitionGeneration,
    ) -> Vec<RouteDefinition> {
        let (_, component_for) = self.zero_delay_partition();
        let mut routes = self
            .synapses
            .values()
            .filter_map(|synapse| {
                let from = component_for[&synapse.source];
                let to = component_for[&synapse.target];
                (from != to).then_some((synapse.id, from, to, synapse.delay_ticks))
            })
            .collect::<Vec<_>>();
        routes.sort_by_key(|route| route.0);
        routes
            .into_iter()
            .map(|(synapse, from, to, delay_ticks)| RouteDefinition {
                // A route is the transport identity of a synapse.  It must
                // not be renumbered merely because a partition generation
                // was recompiled.
                id: RouteId::new(synapse.raw()).expect("synapse identity is non-zero"),
                partition_generation,
                synapse,
                from,
                to,
                delay_ticks,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopologyProposal {
    pub base_generation: TopologyGeneration,
    pub effective_tag: LogicalTag,
    pub add_neurons: Vec<NeuronRecord>,
    pub add_synapses: Vec<SynapseRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardCapacity {
    pub shard: ShardId,
    pub capacity: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualShardAssignment {
    pub shard: ShardId,
    pub components: Vec<ComponentId>,
    pub load: u64,
}

/// The immutable, generation-fenced plan consumed by the reference executor.
///
/// The plan deliberately contains both biological identities and virtual
/// execution identities.  Dense array indices remain an implementation detail
/// of a runner and cannot be used as an ownership or route key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledExecutionPlan {
    topology_generation: TopologyGeneration,
    topology_digest: StateDigest,
    partition_generation: PartitionGeneration,
    assignments: Vec<VirtualShardAssignment>,
    component_owners: BTreeMap<ComponentId, ShardId>,
    neuron_components: BTreeMap<NeuronId, ComponentId>,
    neuron_owners: BTreeMap<NeuronId, ShardId>,
    ownership: BTreeMap<SynapseId, OwnershipRecord>,
    routes: BTreeMap<RouteId, RouteDefinition>,
}

impl CompiledExecutionPlan {
    pub fn topology_generation(&self) -> TopologyGeneration {
        self.topology_generation
    }

    pub fn partition_generation(&self) -> PartitionGeneration {
        self.partition_generation
    }

    pub fn topology_digest(&self) -> StateDigest {
        self.topology_digest
    }

    pub fn assignments(&self) -> &[VirtualShardAssignment] {
        &self.assignments
    }

    pub fn component_owner(&self, component: ComponentId) -> Option<ShardId> {
        self.component_owners.get(&component).copied()
    }

    pub fn neuron_owner(&self, neuron: NeuronId) -> Option<ShardId> {
        self.neuron_owners.get(&neuron).copied()
    }

    /// Return the zero-delay component containing a stable neuron identity.
    /// Component membership is part of the compiled plan, so callers do not
    /// need to reconstruct SCC state from dense runner indices.
    pub fn component_for_neuron(&self, neuron: NeuronId) -> Option<ComponentId> {
        self.neuron_components.get(&neuron).copied()
    }

    pub fn ownership(&self, synapse: SynapseId) -> Option<&OwnershipRecord> {
        self.ownership.get(&synapse)
    }

    pub fn ownership_records(&self) -> impl Iterator<Item = &OwnershipRecord> {
        self.ownership.values()
    }

    pub fn route(&self, route: RouteId) -> Option<&RouteDefinition> {
        self.routes.get(&route)
    }

    pub fn route_for_synapse(&self, synapse: SynapseId) -> Option<&RouteDefinition> {
        // Routes are compiled with the synapse's identity as their identity
        // (`TopologyGenerationModel::compile_routes`), so this is a keyed
        // lookup; the synapse check keeps the old contract exactly.
        RouteId::new(synapse.raw())
            .ok()
            .and_then(|route| self.routes.get(&route))
            .filter(|route| route.synapse == synapse)
    }

    pub fn shard_ids(&self) -> impl Iterator<Item = ShardId> + '_ {
        self.assignments.iter().map(|assignment| assignment.shard)
    }

    /// Return the canonical identity of the topology/partition ownership
    /// decision. This digest intentionally excludes physical node placement;
    /// moving a stable virtual shard must not change its biological plan.
    pub fn digest(&self) -> StateDigest {
        #[derive(Serialize)]
        struct PlanMaterial<'a> {
            topology_generation: TopologyGeneration,
            topology_digest: StateDigest,
            partition_generation: PartitionGeneration,
            assignments: &'a [VirtualShardAssignment],
            component_owners: &'a BTreeMap<ComponentId, ShardId>,
            neuron_components: &'a BTreeMap<NeuronId, ComponentId>,
            neuron_owners: &'a BTreeMap<NeuronId, ShardId>,
            ownership: &'a BTreeMap<SynapseId, OwnershipRecord>,
            routes: &'a BTreeMap<RouteId, RouteDefinition>,
        }
        let mut assignments = self.assignments.clone();
        for assignment in &mut assignments {
            assignment.components.sort_unstable();
        }
        assignments.sort_by_key(|assignment| assignment.shard);
        let material = PlanMaterial {
            topology_generation: self.topology_generation,
            topology_digest: self.topology_digest,
            partition_generation: self.partition_generation,
            assignments: &assignments,
            component_owners: &self.component_owners,
            neuron_components: &self.neuron_components,
            neuron_owners: &self.neuron_owners,
            ownership: &self.ownership,
            routes: &self.routes,
        };
        crate::deterministic::single_domain_state_digest("compiled-execution-plan:v1", |writer| {
            serde_json::to_writer(writer, &material).map_err(std::io::Error::other)
        })
        .expect("compiled execution plan contains only serialisable primitives")
    }

    pub fn synapse_count(&self) -> usize {
        self.ownership.len()
    }

    /// Validate an event admission against both generations and its route.
    /// `route == None` is reserved for work local to one component.
    pub fn validate_event(
        &self,
        topology_generation: TopologyGeneration,
        partition_generation: PartitionGeneration,
        from: ComponentId,
        to: ComponentId,
        route: Option<RouteId>,
    ) -> Result<(), ExecutionPlanError> {
        if topology_generation != self.topology_generation {
            return Err(ExecutionPlanError::StaleTopologyGeneration {
                expected: self.topology_generation,
                actual: topology_generation,
            });
        }
        if partition_generation != self.partition_generation {
            return Err(ExecutionPlanError::StalePartitionGeneration {
                expected: self.partition_generation,
                actual: partition_generation,
            });
        }
        if self.component_owner(from).is_none() {
            return Err(ExecutionPlanError::UnknownComponent(from));
        }
        if self.component_owner(to).is_none() {
            return Err(ExecutionPlanError::UnknownComponent(to));
        }
        match route {
            None if from == to => Ok(()),
            None => Err(ExecutionPlanError::MissingLocalRoute { from, to }),
            Some(route_id) => {
                let Some(route) = self.route(route_id) else {
                    return Err(ExecutionPlanError::InvalidRoute {
                        route: route_id,
                        from,
                        to,
                    });
                };
                if route.from != from
                    || route.to != to
                    || route.partition_generation != partition_generation
                {
                    return Err(ExecutionPlanError::InvalidRoute {
                        route: route_id,
                        from,
                        to,
                    });
                }
                Ok(())
            }
        }
    }
}

/// Compile and validate one complete topology/partition ownership plan.
pub fn compile_execution_plan(
    topology: &TopologyGenerationModel,
    partition_generation: PartitionGeneration,
    assignments: Vec<VirtualShardAssignment>,
    ownership: Vec<OwnershipRecord>,
) -> Result<CompiledExecutionPlan, TopologyError> {
    let (components, _) = topology.zero_delay_partition();
    let known_components = components
        .iter()
        .map(|component| component.id)
        .collect::<BTreeSet<_>>();
    let mut shard_ids = BTreeSet::new();
    let mut component_owners = BTreeMap::new();
    for assignment in &assignments {
        if !shard_ids.insert(assignment.shard) {
            return Err(TopologyError::DuplicateShard(assignment.shard));
        }
        for component in &assignment.components {
            if !known_components.contains(component) {
                return Err(TopologyError::MissingComponentAssignment(*component));
            }
            if component_owners
                .insert(*component, assignment.shard)
                .is_some()
            {
                return Err(TopologyError::DuplicateComponentAssignment(*component));
            }
        }
    }
    for component in &components {
        if !component_owners.contains_key(&component.id) {
            return Err(TopologyError::MissingComponentAssignment(component.id));
        }
    }

    let mut neuron_components = BTreeMap::new();
    let mut neuron_owners = BTreeMap::new();
    for component in &components {
        let shard = component_owners[&component.id];
        for neuron in &component.members {
            neuron_components.insert(*neuron, component.id);
            neuron_owners.insert(*neuron, shard);
        }
    }

    validate_complete_ownership(topology.synapses(), &ownership)?;
    for record in &ownership {
        for owner in [
            record.terminal_owner,
            record.weight_owner,
            record.release_owner,
            record.plasticity_owner,
        ] {
            if !shard_ids.contains(&owner) {
                return Err(TopologyError::UnknownShard(owner));
            }
        }
    }
    // Synapse identities are unique (validated above): bulk-build the map.
    let ownership_map = ownership
        .into_iter()
        .map(|record| (record.synapse, record))
        .collect::<BTreeMap<_, _>>();

    let routes = topology
        .compile_routes(partition_generation)
        .into_iter()
        .map(|route| (route.id, route))
        .collect::<BTreeMap<_, _>>();
    for route in routes.values() {
        if route.partition_generation != partition_generation
            || !component_owners.contains_key(&route.from)
            || !component_owners.contains_key(&route.to)
        {
            return Err(TopologyError::RouteEndpointMismatch { route: route.id });
        }
    }

    Ok(CompiledExecutionPlan {
        topology_generation: topology.generation,
        topology_digest: topology.digest(),
        partition_generation,
        assignments,
        component_owners,
        neuron_components,
        neuron_owners,
        ownership: ownership_map,
        routes,
    })
}

/// A small atomic activation state machine for plans.  A pending plan is not
/// visible to event admission until its declared logical boundary.
#[derive(Debug, Clone)]
pub struct ExecutionPlanRegistry {
    active: CompiledExecutionPlan,
    pending: Option<(LogicalTag, CompiledExecutionPlan)>,
}

impl ExecutionPlanRegistry {
    pub fn new(active: CompiledExecutionPlan) -> Self {
        Self {
            active,
            pending: None,
        }
    }

    pub fn active(&self) -> &CompiledExecutionPlan {
        &self.active
    }

    pub fn propose(
        &mut self,
        effective_tag: LogicalTag,
        current_tag: LogicalTag,
        plan: CompiledExecutionPlan,
    ) -> Result<(), ExecutionPlanError> {
        if effective_tag.microstep != 0 {
            return Err(ExecutionPlanError::InvalidActivationBoundary);
        }
        if effective_tag < current_tag {
            return Err(ExecutionPlanError::ActivationMovedBackwards {
                current: current_tag,
                effective: effective_tag,
            });
        }
        if plan.topology_generation < self.active.topology_generation
            || plan.partition_generation < self.active.partition_generation
        {
            return Err(ExecutionPlanError::GenerationDidNotAdvance);
        }
        if plan.topology_generation == self.active.topology_generation
            && plan.partition_generation == self.active.partition_generation
        {
            return Err(ExecutionPlanError::GenerationDidNotAdvance);
        }
        if self.pending.is_some() {
            return Err(ExecutionPlanError::PendingActivation);
        }
        self.pending = Some((effective_tag, plan));
        Ok(())
    }

    pub fn activate_at(&mut self, tag: LogicalTag) -> Result<bool, ExecutionPlanError> {
        if tag.microstep != 0 {
            return Err(ExecutionPlanError::InvalidActivationBoundary);
        }
        let Some((effective_tag, _)) = self.pending.as_ref() else {
            return Ok(false);
        };
        if *effective_tag > tag {
            return Ok(false);
        }
        let (_, plan) = self.pending.take().expect("pending plan was checked");
        self.active = plan;
        Ok(true)
    }

    pub fn validate_event(
        &self,
        topology_generation: TopologyGeneration,
        partition_generation: PartitionGeneration,
        from: ComponentId,
        to: ComponentId,
        route: Option<RouteId>,
    ) -> Result<(), ExecutionPlanError> {
        self.active
            .validate_event(topology_generation, partition_generation, from, to, route)
    }
}

/// Deterministic weighted greedy planner. It is a placement plan only; it does
/// not claim to alter biological ownership.
pub fn plan_virtual_shards(
    graph: &ComponentGraph,
    weights: &BTreeMap<ComponentId, u64>,
    mut capacities: Vec<ShardCapacity>,
) -> Result<Vec<VirtualShardAssignment>, TopologyError> {
    capacities.sort_by_key(|capacity| capacity.shard);
    if capacities.is_empty() {
        return Err(TopologyError::NoShards);
    }
    for capacity in &capacities {
        if capacity.capacity == 0 {
            return Err(TopologyError::ZeroCapacityShard(capacity.shard));
        }
    }
    for pair in capacities.windows(2) {
        if pair[0].shard == pair[1].shard {
            return Err(TopologyError::DuplicateShard(pair[0].shard));
        }
    }
    let mut assignments = capacities
        .iter()
        .map(|capacity| VirtualShardAssignment {
            shard: capacity.shard,
            components: Vec::new(),
            load: 0,
        })
        .collect::<Vec<_>>();
    let mut component_order = graph
        .components
        .iter()
        .map(|component| component.id)
        .collect::<Vec<_>>();
    component_order.sort_by(|left, right| {
        weights
            .get(right)
            .unwrap_or(&1)
            .cmp(weights.get(left).unwrap_or(&1))
            .then_with(|| left.cmp(right))
    });
    for component in component_order {
        let weight = *weights.get(&component).unwrap_or(&1);
        let chosen = (0..assignments.len())
            .min_by(|left, right| {
                let left_capacity = capacities[*left].capacity as u128;
                let right_capacity = capacities[*right].capacity as u128;
                let left_load = assignments[*left].load as u128;
                let right_load = assignments[*right].load as u128;
                (left_load * right_capacity)
                    .cmp(&(right_load * left_capacity))
                    .then_with(|| assignments[*left].shard.cmp(&assignments[*right].shard))
            })
            .expect("at least one shard is required");
        assignments[chosen].components.push(component);
        assignments[chosen].load = assignments[chosen]
            .load
            .checked_add(weight)
            .ok_or(TopologyError::NumericOverflow)?;
        if assignments[chosen].load > capacities[chosen].capacity {
            return Err(TopologyError::CapacityExceeded {
                shard: assignments[chosen].shard,
                load: assignments[chosen].load,
                capacity: capacities[chosen].capacity,
            });
        }
    }
    Ok(assignments)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipRecord {
    pub synapse: SynapseId,
    pub terminal_owner: ShardId,
    pub weight_owner: ShardId,
    pub release_owner: ShardId,
    pub plasticity_owner: ShardId,
}

pub fn validate_ownership(records: &[OwnershipRecord]) -> Result<(), TopologyError> {
    let mut seen = BTreeSet::new();
    for record in records {
        if !seen.insert(record.synapse) {
            return Err(TopologyError::DuplicateOwnership(record.synapse));
        }
        if record.terminal_owner.raw() == 0
            || record.weight_owner.raw() == 0
            || record.release_owner.raw() == 0
            || record.plasticity_owner.raw() == 0
        {
            return Err(TopologyError::Primitive(PrimitiveError::ZeroId));
        }
    }
    Ok(())
}

pub fn validate_complete_ownership<'a, I>(
    synapses: I,
    records: &[OwnershipRecord],
) -> Result<(), TopologyError>
where
    I: IntoIterator<Item = &'a SynapseRecord>,
{
    validate_ownership(records)?;
    let expected = synapses
        .into_iter()
        .map(|synapse| synapse.id)
        .collect::<BTreeSet<_>>();
    let actual = records
        .iter()
        .map(|record| record.synapse)
        .collect::<BTreeSet<_>>();
    if let Some(synapse) = actual.difference(&expected).next().copied() {
        return Err(TopologyError::UnexpectedOwnership(synapse));
    }
    expected
        .difference(&actual)
        .next()
        .copied()
        .map_or(Ok(()), |synapse| {
            Err(TopologyError::MissingOwnership(synapse))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deterministic::StateDigestBuilder;

    /// The previous recursive Kosaraju partition, kept as an oracle.
    fn recursive_partition(topology: &TopologyGenerationModel) -> Vec<Vec<NeuronId>> {
        let nodes = topology.neurons().map(|n| n.id).collect::<Vec<_>>();
        let mut forward = BTreeMap::<NeuronId, Vec<NeuronId>>::new();
        let mut reverse = BTreeMap::<NeuronId, Vec<NeuronId>>::new();
        for synapse in topology.synapses().filter(|s| s.delay_ticks == 0) {
            forward
                .entry(synapse.source)
                .or_default()
                .push(synapse.target);
            reverse
                .entry(synapse.target)
                .or_default()
                .push(synapse.source);
        }
        for values in forward.values_mut().chain(reverse.values_mut()) {
            values.sort_unstable();
        }
        fn visit(
            node: NeuronId,
            graph: &BTreeMap<NeuronId, Vec<NeuronId>>,
            seen: &mut BTreeSet<NeuronId>,
            out: &mut Vec<NeuronId>,
        ) {
            if !seen.insert(node) {
                return;
            }
            for next in graph.get(&node).into_iter().flatten() {
                visit(*next, graph, seen, out);
            }
            out.push(node);
        }
        let mut seen = BTreeSet::new();
        let mut order = Vec::new();
        for node in &nodes {
            visit(*node, &forward, &mut seen, &mut order);
        }
        seen.clear();
        let mut groups = Vec::new();
        while let Some(node) = order.pop() {
            if seen.contains(&node) {
                continue;
            }
            let mut group = Vec::new();
            let mut stack = vec![node];
            seen.insert(node);
            while let Some(member) = stack.pop() {
                group.push(member);
                for next in reverse.get(&member).into_iter().flatten() {
                    if seen.insert(*next) {
                        stack.push(*next);
                    }
                }
            }
            group.sort_unstable();
            groups.push(group);
        }
        groups.sort_by_key(|group| group[0]);
        groups
    }

    fn random_topology(seed: u64, neurons: u64, synapses: u64) -> TopologyGenerationModel {
        let mut rng = fastrand::Rng::with_seed(seed);
        let ids = (1..=neurons)
            .map(|id| NeuronId::new(id * 3 + 1).unwrap())
            .collect::<Vec<_>>();
        TopologyGenerationModel::new(
            TopologyGeneration::INITIAL,
            ids.iter().map(|id| NeuronRecord { id: *id }).collect(),
            (1..=synapses)
                .map(|id| SynapseRecord {
                    id: SynapseId::new(id * 7).unwrap(),
                    source: ids[rng.usize(..ids.len())],
                    target: ids[rng.usize(..ids.len())],
                    delay_ticks: if rng.bool() { 0 } else { rng.u64(1..4) },
                })
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn iterative_partition_matches_the_recursive_oracle() {
        for seed in 0..40 {
            let topology = random_topology(seed, 1 + seed % 23, seed * 3 % 61);
            let (components, component_for) = topology.zero_delay_partition();
            let groups = components
                .iter()
                .map(|component| component.members.clone())
                .collect::<Vec<_>>();
            assert_eq!(groups, recursive_partition(&topology), "seed {seed}");
            for component in &components {
                for member in &component.members {
                    assert_eq!(component_for[member], component.id);
                }
            }
        }
    }

    #[test]
    fn long_zero_delay_cycle_does_not_recurse() {
        let n = 200_000u64;
        let topology = TopologyGenerationModel::new(
            TopologyGeneration::INITIAL,
            (1..=n)
                .map(|id| NeuronRecord {
                    id: NeuronId::new(id).unwrap(),
                })
                .collect(),
            (1..=n)
                .map(|id| SynapseRecord {
                    id: SynapseId::new(id).unwrap(),
                    source: NeuronId::new(id).unwrap(),
                    target: NeuronId::new(id % n + 1).unwrap(),
                    delay_ticks: 0,
                })
                .collect(),
        )
        .unwrap();
        let (components, _) = topology.zero_delay_partition();
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].members.len(), n as usize);
    }

    #[test]
    fn streamed_topology_digest_matches_the_materialised_digest() {
        let topology = random_topology(9, 17, 40);
        #[derive(Serialize)]
        struct Material<'a> {
            generation: TopologyGeneration,
            neurons: Vec<&'a NeuronRecord>,
            synapses: Vec<&'a SynapseRecord>,
        }
        let bytes = serde_json::to_vec(&Material {
            generation: topology.generation,
            neurons: topology.neurons().collect(),
            synapses: topology.synapses().collect(),
        })
        .unwrap();
        let mut digest = StateDigestBuilder::default();
        digest.add_domain("topology-generation:v1", bytes);
        assert_eq!(topology.digest(), digest.finish());
    }

    #[test]
    fn construction_reports_the_first_invalid_record_in_input_order() {
        let a = NeuronId::new(1).unwrap();
        let b = NeuronId::new(2).unwrap();
        let missing = NeuronId::new(9).unwrap();
        let record = |id: u64, source, target| SynapseRecord {
            id: SynapseId::new(id).unwrap(),
            source,
            target,
            delay_ticks: 1,
        };
        let neurons = vec![NeuronRecord { id: a }, NeuronRecord { id: b }];
        assert_eq!(
            TopologyGenerationModel::new(
                TopologyGeneration::INITIAL,
                neurons.clone(),
                vec![record(5, a, missing), record(4, a, b), record(4, a, b)],
            )
            .unwrap_err(),
            TopologyError::MissingNeuron {
                synapse: SynapseId::new(5).unwrap()
            }
        );
        assert_eq!(
            TopologyGenerationModel::new(
                TopologyGeneration::INITIAL,
                neurons,
                vec![record(4, a, b), record(4, b, a), record(5, a, missing)],
            )
            .unwrap_err(),
            TopologyError::DuplicateIdentity(4)
        );
        assert_eq!(
            TopologyGenerationModel::new(
                TopologyGeneration::INITIAL,
                vec![NeuronRecord { id: b }, NeuronRecord { id: b }],
                Vec::new(),
            )
            .unwrap_err(),
            TopologyError::DuplicateIdentity(2)
        );
    }

    #[test]
    fn keyed_route_lookup_matches_a_scan() {
        let topology = random_topology(11, 12, 50);
        let (components, _) = topology.zero_delay_partition();
        let shard = ShardId::new(1).unwrap();
        let plan = compile_execution_plan(
            &topology,
            PartitionGeneration::INITIAL,
            vec![VirtualShardAssignment {
                shard,
                components: components.iter().map(|component| component.id).collect(),
                load: components.len() as u64,
            }],
            topology
                .synapses()
                .map(|synapse| OwnershipRecord {
                    synapse: synapse.id,
                    terminal_owner: shard,
                    weight_owner: shard,
                    release_owner: shard,
                    plasticity_owner: shard,
                })
                .collect(),
        )
        .unwrap();
        for synapse in topology.synapses() {
            assert_eq!(
                plan.route_for_synapse(synapse.id),
                plan.routes
                    .values()
                    .find(|route| route.synapse == synapse.id)
            );
        }
    }
}
