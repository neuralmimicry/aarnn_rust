// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Equivalence of the indexed `SparseShardExecutor` with the complete-fabric
//! reference `StableShardExecutor`: the same compiled plan, parameters and
//! inputs must give the same committed transitions in the same order, the
//! same neuron and synapse state and the same errors.

use aarnn_rust::authoritative_shard::{
    BIOLOGICAL_STATE_SCHEMA_VERSION, FIXED_POINT_SCALE, StableTransitionInput,
};
use aarnn_rust::causal::CausalEvent;
use aarnn_rust::deterministic::{
    BrainId, CanonicalEventKey, ComponentId, EventId, EventStage, LogicalTag, NeuronId,
    PartitionGeneration, ShardId, SynapseId, TopologyGeneration,
};
use aarnn_rust::execution_observer::{
    NeuronStateView, ObservedTransition, StableExecutionObserver, TransitionLog,
};
use aarnn_rust::shard_executor::{RoutedCausalEvent, ShardExecutionError, StableShardExecutor};
use aarnn_rust::sparse_shard_executor::{
    ExternalInput, SparseExecutionError, SparseExecutorLimits, SparseShardExecutor,
};
use aarnn_rust::topology_model::{
    CompiledExecutionPlan, NeuronRecord, OwnershipRecord, SynapseRecord, TopologyGenerationModel,
    VirtualShardAssignment, compile_execution_plan,
};
use std::collections::BTreeMap;

struct Fixture {
    topology: TopologyGenerationModel,
    plan: CompiledExecutionPlan,
    thresholds: BTreeMap<NeuronId, i64>,
    weights: BTreeMap<SynapseId, i64>,
    inputs: Vec<ExternalInput>,
}

#[derive(Clone, Copy)]
enum Ownership {
    Target,
    Source,
}

fn fixture(seed: u64, shards: u64, ownership: Ownership) -> Fixture {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = rng.usize(3..24);
    let mut ids = Vec::new();
    while ids.len() < n {
        let id = rng.u64(1..1_000_000);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let neurons = ids
        .iter()
        .map(|id| NeuronRecord {
            id: NeuronId::new(*id).unwrap(),
        })
        .collect::<Vec<_>>();
    let m = rng.usize(0..n * 4);
    let synapses = (0..m)
        .map(|index| SynapseRecord {
            id: SynapseId::new(index as u64 * 13 + 5).unwrap(),
            source: neurons[rng.usize(..n)].id,
            target: neurons[rng.usize(..n)].id,
            delay_ticks: [0, 0, 1, 1, 2, 3][rng.usize(..6)],
        })
        .collect::<Vec<_>>();
    let topology =
        TopologyGenerationModel::new(TopologyGeneration::INITIAL, neurons, synapses).unwrap();
    let graph = topology.zero_delay_components();
    let shard_ids = (1..=shards)
        .map(|id| ShardId::new(id * 10).unwrap())
        .collect::<Vec<_>>();
    let mut assignments = shard_ids
        .iter()
        .map(|shard| VirtualShardAssignment {
            shard: *shard,
            components: Vec::new(),
            load: 0,
        })
        .collect::<Vec<_>>();
    let mut owner_of = BTreeMap::new();
    for (index, component) in graph.components.iter().enumerate() {
        let slot = index % assignments.len();
        assignments[slot].components.push(component.id);
        assignments[slot].load += component.members.len() as u64;
        for member in &component.members {
            owner_of.insert(*member, assignments[slot].shard);
        }
    }
    let ownership_records = topology
        .synapses()
        .map(|synapse| {
            let owner = match ownership {
                Ownership::Target => owner_of[&synapse.target],
                Ownership::Source => owner_of[&synapse.source],
            };
            OwnershipRecord {
                synapse: synapse.id,
                terminal_owner: owner,
                weight_owner: owner,
                release_owner: owner,
                plasticity_owner: owner,
            }
        })
        .collect();
    let plan = compile_execution_plan(
        &topology,
        PartitionGeneration::INITIAL,
        assignments,
        ownership_records,
    )
    .unwrap();
    let thresholds = topology
        .neurons()
        .map(|neuron| {
            // Mostly whole model units, sometimes fractional.
            let units = rng.i64(1..5) * FIXED_POINT_SCALE;
            (neuron.id, units + rng.i64(0..2) * FIXED_POINT_SCALE / 2)
        })
        .collect();
    let weights = topology
        .synapses()
        .map(|synapse| {
            let units = rng.i64(-3..6) * FIXED_POINT_SCALE;
            // A truncated fractional part exercises `weight / SCALE`.
            (synapse.id, units + rng.i64(-1..2) * FIXED_POINT_SCALE / 3)
        })
        .collect();
    let neuron_ids = topology.neurons().map(|n| n.id).collect::<Vec<_>>();
    let inputs = (0..rng.usize(1..30))
        .map(|index| ExternalInput {
            event: EventId::new(1_000_000_000 + index as u64).unwrap(),
            target: neuron_ids[rng.usize(..neuron_ids.len())],
            tag: LogicalTag::new(rng.u64(0..8), 0),
            charge: rng.i64(-1..4),
        })
        .collect();
    Fixture {
        topology,
        plan,
        thresholds,
        weights,
        inputs,
    }
}

fn reference(fixture: &Fixture, queue: usize) -> StableShardExecutor {
    StableShardExecutor::from_topology_with_parameters(
        BrainId::new(77).unwrap(),
        &fixture.topology,
        fixture.plan.clone(),
        |id| fixture.thresholds[&id],
        |id| fixture.weights[&id],
        queue,
        1 << 20,
    )
    .unwrap()
}

fn sparse(fixture: &Fixture, queue: usize) -> SparseShardExecutor {
    SparseShardExecutor::from_plan(
        BrainId::new(77).unwrap(),
        &fixture.topology,
        &fixture.plan,
        |id| fixture.thresholds[&id],
        |id| fixture.weights[&id],
        SparseExecutorLimits {
            queue_capacity_per_shard: queue,
            max_transitions_per_tick: 1 << 20,
        },
    )
    .unwrap()
}

fn routed(input: &ExternalInput) -> RoutedCausalEvent {
    RoutedCausalEvent {
        route: None,
        event: CausalEvent {
            key: CanonicalEventKey::new(
                input.tag,
                EventStage::SynapticTransition,
                0,
                input.target.raw(),
                input.event.raw(),
            ),
            id: input.event,
            payload: serde_json::to_vec(&StableTransitionInput {
                schema_version: BIOLOGICAL_STATE_SCHEMA_VERSION,
                source: None,
                target: input.target,
                charge: input.charge,
                delay_ticks: 0,
            })
            .unwrap(),
            original_tag: input.tag,
            deferred_from_nonconvergence: false,
        },
    }
}

/// Run the reference through `last_tick`, stopping at its first error.
fn run_reference(
    executor: &mut StableShardExecutor,
    inputs: &[ExternalInput],
    last_tick: u64,
    log: &mut TransitionLog,
) -> Option<ShardExecutionError> {
    for input in inputs {
        executor.admit(routed(input)).unwrap();
    }
    while executor
        .next_pending_tag()
        .is_some_and(|tag| tag.tick <= last_tick)
    {
        if let Err(error) = executor.step_observed(log) {
            return Some(error);
        }
    }
    None
}

fn run_sparse(
    executor: &mut SparseShardExecutor,
    inputs: &[ExternalInput],
    last_tick: u64,
    log: &mut TransitionLog,
) -> Option<SparseExecutionError> {
    for input in inputs {
        executor.admit_external(*input).unwrap();
    }
    for tick in 0..=last_tick {
        if let Err(error) = executor.run_tick(tick, log) {
            return Some(error);
        }
    }
    None
}

fn assert_same_state(
    fixture: &Fixture,
    reference: &StableShardExecutor,
    sparse: &SparseShardExecutor,
) {
    for neuron in fixture.topology.neurons() {
        assert_eq!(
            reference.neuron_state(neuron.id),
            sparse.neuron_state(neuron.id),
            "neuron {}",
            neuron.id
        );
    }
    let mut sparse_synapses = BTreeMap::new();
    for index in 0..sparse.synapse_count() {
        let state = sparse.synapse_state(index).unwrap();
        sparse_synapses.insert(state.id, state);
    }
    for synapse in fixture.topology.synapses() {
        let owner = fixture.plan.ownership(synapse.id).unwrap().terminal_owner;
        let expected = reference
            .shard_state(owner)
            .unwrap()
            .synapse(synapse.id)
            .unwrap();
        assert_eq!(Some(expected), sparse_synapses.get(&synapse.id));
    }
    assert_eq!(reference.current_tag(), sparse.current_tag());
    assert_eq!(reference.total_pending(), sparse.total_pending());
    for shard in fixture.plan.shard_ids() {
        assert_eq!(
            reference.pending_count(shard).ok(),
            sparse.pending_count(shard)
        );
    }
}

#[test]
fn indexed_executor_matches_the_reference_on_random_networks() {
    let mut cases = 0;
    for seed in 0..120u64 {
        for (shards, ownership) in [
            (1, Ownership::Target),
            (3, Ownership::Target),
            (2, Ownership::Source),
        ] {
            let fixture = fixture(seed, shards, ownership);
            let last_tick = 12;
            let mut reference_executor = reference(&fixture, 1 << 20);
            let mut sparse_executor = sparse(&fixture, 1 << 20);
            let mut reference_log = TransitionLog::with_capacity(1 << 20);
            let mut sparse_log = TransitionLog::with_capacity(1 << 20);
            assert_eq!(
                run_reference(
                    &mut reference_executor,
                    &fixture.inputs,
                    last_tick,
                    &mut reference_log
                ),
                None,
                "seed {seed}"
            );
            assert_eq!(
                run_sparse(
                    &mut sparse_executor,
                    &fixture.inputs,
                    last_tick,
                    &mut sparse_log
                ),
                None,
                "seed {seed}"
            );
            assert!(reference_log.complete() && sparse_log.complete());
            assert_eq!(
                reference_log.entries(),
                sparse_log.entries(),
                "seed {seed}, {shards} shards"
            );
            assert_same_state(&fixture, &reference_executor, &sparse_executor);
            assert_eq!(
                sparse_log.closed_ticks(),
                (0..=last_tick).collect::<Vec<_>>()
            );
            cases += usize::from(sparse_log.fired().count() > 0);
        }
    }
    // The generator must exercise firing, not just silence.
    assert!(cases > 100, "only {cases} cases fired");
}

#[test]
fn observation_and_partition_do_not_change_results() {
    for seed in 200..240u64 {
        let one = fixture(seed, 1, Ownership::Target);
        let four = fixture(seed, 4, Ownership::Target);
        let mut observed = sparse(&one, 1 << 20);
        let mut plain = sparse(&one, 1 << 20);
        let mut partitioned = sparse(&four, 1 << 20);
        let mut log = TransitionLog::with_capacity(1 << 20);
        let mut partitioned_log = TransitionLog::with_capacity(1 << 20);
        for input in &one.inputs {
            observed.admit_external(*input).unwrap();
            plain.admit_external(*input).unwrap();
            partitioned.admit_external(*input).unwrap();
        }
        for tick in 0..10 {
            observed.run_tick(tick, &mut log).unwrap();
            plain.run_tick_unobserved(tick).unwrap();
            partitioned.run_tick(tick, &mut partitioned_log).unwrap();
        }
        assert_eq!(observed.biological_digest(), plain.biological_digest());
        assert_eq!(
            observed.biological_digest(),
            partitioned.biological_digest()
        );
        let strip = |entries: &[ObservedTransition]| {
            entries
                .iter()
                .map(|entry| {
                    (
                        entry.tag,
                        entry.event,
                        entry.target,
                        entry.fired,
                        entry.membrane_after,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(strip(log.entries()), strip(partitioned_log.entries()));
    }
}

#[test]
fn queue_bound_fails_at_the_same_transition_and_rolls_it_back() {
    let mut compared = 0;
    for seed in 300..420u64 {
        let fixture = fixture(seed, 2, Ownership::Target);
        let mut reference_executor = reference(&fixture, 6);
        let mut sparse_executor = sparse(&fixture, 6);
        let mut reference_log = TransitionLog::with_capacity(1 << 20);
        let mut sparse_log = TransitionLog::with_capacity(1 << 20);
        // Admission itself must respect the bound identically.
        for input in &fixture.inputs {
            let a = reference_executor.admit(routed(input)).is_ok();
            let b = sparse_executor.admit_external(*input).is_ok();
            assert_eq!(a, b, "seed {seed}");
        }
        let reference_error = run_reference(&mut reference_executor, &[], 12, &mut reference_log);
        let sparse_error = run_sparse(&mut sparse_executor, &[], 12, &mut sparse_log);
        assert_eq!(reference_log.entries(), sparse_log.entries(), "seed {seed}");
        match (reference_error, sparse_error) {
            (None, None) => {}
            (
                Some(ShardExecutionError::QueueFull {
                    shard: a,
                    capacity: x,
                }),
                Some(SparseExecutionError::QueueFull {
                    shard: b,
                    capacity: y,
                }),
            ) => {
                assert_eq!((a, x), (b, y));
                compared += 1;
            }
            other => panic!("seed {seed}: different outcomes {other:?}"),
        }
        assert_same_state(&fixture, &reference_executor, &sparse_executor);
    }
    assert!(
        compared > 5,
        "only {compared} queue-bound failures exercised"
    );
}

#[test]
fn external_admission_is_idempotent_bounded_and_tick_fenced() {
    let fixture = fixture(5, 2, Ownership::Target);
    let mut executor = sparse(&fixture, 1 << 20);
    let input = fixture.inputs[0];
    let at_two = ExternalInput {
        tag: LogicalTag::new(2, 0),
        ..input
    };
    executor.admit_external(at_two).unwrap();
    assert!(matches!(
        executor.admit_external(at_two),
        Ok(aarnn_rust::shard_executor::AdmissionOutcome::Duplicate { .. })
    ));
    assert!(matches!(
        executor.admit_external(ExternalInput {
            charge: at_two.charge + 1,
            ..at_two
        }),
        Err(SparseExecutionError::ConflictingDuplicate { .. })
    ));
    for tick in 0..=2 {
        executor.run_tick_unobserved(tick).unwrap();
    }
    assert!(matches!(
        executor.admit_external(ExternalInput {
            event: EventId::new(42).unwrap(),
            tag: LogicalTag::new(2, 0),
            ..input
        }),
        Err(SparseExecutionError::ClosedTick { tick: 2 }
            | SparseExecutionError::BackwardsTag { .. })
    ));
    assert!(matches!(
        executor.run_tick_unobserved(5),
        Err(SparseExecutionError::TickOrder {
            expected: 3,
            actual: 5
        })
    ));
    assert!(matches!(
        executor.set_synapse_weight(0, 0, 9),
        Err(SparseExecutionError::InvalidBoundary { .. })
            | Err(SparseExecutionError::UnknownSynapse(_))
    ));
}

/// A two-neuron excitatory zero-delay loop cannot run away within a tick
/// (refractoriness), and a per-tick budget is reported as non-convergence
/// with the unprocessed work kept pending.
#[test]
fn settling_budget_is_non_convergence_and_keeps_work_pending() {
    let a = NeuronId::new(1).unwrap();
    let b = NeuronId::new(2).unwrap();
    let topology = TopologyGenerationModel::new(
        TopologyGeneration::INITIAL,
        vec![NeuronRecord { id: a }, NeuronRecord { id: b }],
        vec![
            SynapseRecord {
                id: SynapseId::new(1).unwrap(),
                source: a,
                target: b,
                delay_ticks: 0,
            },
            SynapseRecord {
                id: SynapseId::new(2).unwrap(),
                source: b,
                target: a,
                delay_ticks: 0,
            },
        ],
    )
    .unwrap();
    let shard = ShardId::new(1).unwrap();
    let plan = compile_execution_plan(
        &topology,
        PartitionGeneration::INITIAL,
        vec![VirtualShardAssignment {
            shard,
            components: vec![ComponentId::new(1).unwrap()],
            load: 2,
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
    let build = |budget| {
        SparseShardExecutor::from_plan(
            BrainId::new(1).unwrap(),
            &topology,
            &plan,
            |_| FIXED_POINT_SCALE,
            |_| FIXED_POINT_SCALE,
            SparseExecutorLimits {
                queue_capacity_per_shard: 16,
                max_transitions_per_tick: budget,
            },
        )
        .unwrap()
    };
    let input = ExternalInput {
        event: EventId::new(9).unwrap(),
        target: a,
        tag: LogicalTag::ZERO,
        charge: 1,
    };
    let mut unbounded = build(100);
    unbounded.admit_external(input).unwrap();
    let summary = unbounded.run_tick_unobserved(0).unwrap();
    // a fires, b fires, a is refractory: three transitions, two spikes.
    assert_eq!((summary.transitions, summary.fired), (3, 2));
    assert_eq!(unbounded.total_pending(), 0);

    let mut bounded = build(2);
    bounded.admit_external(input).unwrap();
    assert_eq!(
        bounded.run_tick_unobserved(0),
        Err(SparseExecutionError::NonConvergence { tick: 0, budget: 2 })
    );
    assert_eq!(bounded.next_open_tick(), 0);
    assert_eq!(bounded.total_pending(), 1);
}

#[test]
fn weight_change_is_visible_from_its_boundary_tick() {
    let a = NeuronId::new(1).unwrap();
    let b = NeuronId::new(2).unwrap();
    let topology = TopologyGenerationModel::new(
        TopologyGeneration::INITIAL,
        vec![NeuronRecord { id: a }, NeuronRecord { id: b }],
        vec![SynapseRecord {
            id: SynapseId::new(1).unwrap(),
            source: a,
            target: b,
            delay_ticks: 1,
        }],
    )
    .unwrap();
    let shard = ShardId::new(1).unwrap();
    let graph = topology.zero_delay_components();
    let plan = compile_execution_plan(
        &topology,
        PartitionGeneration::INITIAL,
        vec![VirtualShardAssignment {
            shard,
            components: graph.components.iter().map(|c| c.id).collect(),
            load: 2,
        }],
        vec![OwnershipRecord {
            synapse: SynapseId::new(1).unwrap(),
            terminal_owner: shard,
            weight_owner: shard,
            release_owner: shard,
            plasticity_owner: shard,
        }],
    )
    .unwrap();
    let mut executor = SparseShardExecutor::from_plan(
        BrainId::new(1).unwrap(),
        &topology,
        &plan,
        |_| FIXED_POINT_SCALE,
        |_| FIXED_POINT_SCALE,
        SparseExecutorLimits::default(),
    )
    .unwrap();
    for tick in [0, 2] {
        executor
            .admit_external(ExternalInput {
                event: EventId::new(100 + tick).unwrap(),
                target: a,
                tag: LogicalTag::new(tick, 0),
                charge: 1,
            })
            .unwrap();
    }
    let mut log = TransitionLog::with_capacity(64);
    executor.run_tick(0, &mut log).unwrap();
    // Silence a's output from tick 1: the child already pending for tick 1
    // keeps its charge; the spike at tick 2 emits a zero-charge child.
    let synapse = executor.outgoing(executor.neuron_index(a).unwrap()).start;
    assert_eq!(
        executor.set_synapse_weight(synapse, 0, 1).unwrap(),
        FIXED_POINT_SCALE
    );
    for tick in 1..=3 {
        executor.run_tick(tick, &mut log).unwrap();
    }
    let into_b = log
        .entries()
        .iter()
        .filter(|entry| entry.target == b)
        .map(|entry| (entry.tag.tick, entry.charge, entry.fired))
        .collect::<Vec<_>>();
    assert_eq!(into_b, vec![(1, 1, true), (3, 0, false)]);
}

struct CountingObserver(u64);

impl StableExecutionObserver for CountingObserver {
    fn transition_committed(&mut self, _transition: &ObservedTransition) {
        self.0 += 1;
    }
}

#[test]
fn reference_seam_reports_the_same_count_as_its_results() {
    let fixture = fixture(9, 2, Ownership::Target);
    let mut executor = reference(&fixture, 1 << 20);
    for input in &fixture.inputs {
        executor.admit(routed(input)).unwrap();
    }
    let mut counter = CountingObserver(0);
    let results = executor.settle_observed(64, &mut counter).unwrap();
    assert_eq!(counter.0, results.len() as u64);
}
