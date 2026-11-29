// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Read-only observation seam for the stable-ID executors.
//!
//! An observer sees what an executor has already committed, in canonical
//! commit order, and nothing else:
//!
//! - [`StableExecutionObserver::transition_committed`] is called once for
//!   every committed transition, after the executor has applied it and
//!   admitted its children. A transition that fails (overflow, queue bound,
//!   identity collision) is rolled back and never reported.
//! - [`StableExecutionObserver::tick_closed`] is called by executors that can
//!   prove a tick closed (no pending event at or before that tick anywhere in
//!   the complete fabric), with a read-only [`NeuronStateView`] for probes.
//!
//! Safety properties:
//!
//! - **Determinism (INV-008).** Callbacks happen in the executor's canonical
//!   commit order, so an observer's record is independent of thread
//!   scheduling. Observers receive values or shared references only and
//!   return nothing, so they cannot influence results: execution with and
//!   without an observer is bit-identical.
//! - **Single authoritative owner (INV-014).** No callback receives mutable
//!   access to neuron or synapse state; the executor remains the only writer.
//! - **No silent loss (INV-007).** [`TransitionLog`] is bounded and counts
//!   every transition it could not keep.
//! - **Zero cost when absent.** Executors are generic over the observer, and
//!   [`NoObserver`] declares `OBSERVES_TRANSITIONS = false`, so the
//!   construction of each [`ObservedTransition`] is compiled out of the
//!   unobserved path.

use crate::authoritative_shard::StableNeuronState;
use crate::deterministic::{EventId, EventStage, LogicalTag, NeuronId, RouteId, ShardId};
use serde::{Deserialize, Serialize};

/// Version of the observed-transition record.
pub const EXECUTION_OBSERVER_SCHEMA_VERSION: u32 = 1;

/// One committed transition, as reported to an observer.
///
/// All fields are copies of committed values; nothing here aliases executor
/// state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedTransition {
    /// Logical tag of the consumed event (its synaptic transition time).
    pub tag: LogicalTag,
    pub stage: EventStage,
    pub event: EventId,
    /// Presynaptic neuron, or `None` for an externally admitted input.
    pub source: Option<NeuronId>,
    pub target: NeuronId,
    /// Virtual shard that owns the target neuron.
    pub shard: ShardId,
    /// Route of the consumed event (`None` for component-local work).
    pub route: Option<RouteId>,
    /// Charge in kernel model units (the transition input's `charge`).
    pub charge: i64,
    /// Whether the target crossed its firing rule at this transition.
    pub fired: bool,
    /// Target membrane after the transition, in fixed-point units
    /// (`FIXED_POINT_SCALE` per model unit).
    pub membrane_after: i64,
    /// Number of child events admitted by this transition.
    pub emitted: u32,
}

/// Read-only access to committed neuron state, for probes.
pub trait NeuronStateView {
    fn neuron_state(&self, neuron: NeuronId) -> Option<StableNeuronState>;
}

/// Observer of committed stable-executor work. See the module documentation
/// for the guarantees an implementation can rely on.
pub trait StableExecutionObserver {
    /// `false` lets an executor skip building [`ObservedTransition`] records.
    const OBSERVES_TRANSITIONS: bool = true;

    /// One committed transition, in canonical commit order.
    fn transition_committed(&mut self, transition: &ObservedTransition);

    /// Every event at or before `tick` has been committed and no admission
    /// can add one. `state` reflects the committed state at that point.
    fn tick_closed(&mut self, _tick: u64, _state: &dyn NeuronStateView) {}
}

/// The absent observer. Executing with it is identical, instruction for
/// instruction in the observed sections, to executing without the seam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoObserver;

impl StableExecutionObserver for NoObserver {
    const OBSERVES_TRANSITIONS: bool = false;

    #[inline(always)]
    fn transition_committed(&mut self, _transition: &ObservedTransition) {}

    #[inline(always)]
    fn tick_closed(&mut self, _tick: u64, _state: &dyn NeuronStateView) {}
}

/// Bounded in-memory transition record. Transitions beyond `capacity` are
/// counted in `overflowed`, never silently discarded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionLog {
    capacity: usize,
    entries: Vec<ObservedTransition>,
    overflowed: u64,
    closed_ticks: Vec<u64>,
}

impl TransitionLog {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Vec::with_capacity(capacity.min(1 << 16)),
            overflowed: 0,
            closed_ticks: Vec::new(),
        }
    }

    pub fn entries(&self) -> &[ObservedTransition] {
        &self.entries
    }

    pub fn overflowed(&self) -> u64 {
        self.overflowed
    }

    /// `true` when every observed transition was kept.
    pub fn complete(&self) -> bool {
        self.overflowed == 0
    }

    pub fn closed_ticks(&self) -> &[u64] {
        &self.closed_ticks
    }

    /// Committed transitions whose target fired, in commit order.
    pub fn fired(&self) -> impl Iterator<Item = &ObservedTransition> {
        self.entries.iter().filter(|entry| entry.fired)
    }
}

impl StableExecutionObserver for TransitionLog {
    fn transition_committed(&mut self, transition: &ObservedTransition) {
        if self.entries.len() < self.capacity {
            self.entries.push(*transition);
        } else {
            self.overflowed = self.overflowed.saturating_add(1);
        }
    }

    fn tick_closed(&mut self, tick: u64, _state: &dyn NeuronStateView) {
        self.closed_ticks.push(tick);
    }
}

/// Fan one stream of callbacks out to two observers, first `A` then `B`.
#[derive(Debug, Default)]
pub struct ObserverPair<A, B>(pub A, pub B);

impl<A: StableExecutionObserver, B: StableExecutionObserver> StableExecutionObserver
    for ObserverPair<A, B>
{
    const OBSERVES_TRANSITIONS: bool = A::OBSERVES_TRANSITIONS || B::OBSERVES_TRANSITIONS;

    fn transition_committed(&mut self, transition: &ObservedTransition) {
        if A::OBSERVES_TRANSITIONS {
            self.0.transition_committed(transition);
        }
        if B::OBSERVES_TRANSITIONS {
            self.1.transition_committed(transition);
        }
    }

    fn tick_closed(&mut self, tick: u64, state: &dyn NeuronStateView) {
        self.0.tick_closed(tick, state);
        self.1.tick_closed(tick, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transition(fired: bool) -> ObservedTransition {
        ObservedTransition {
            tag: LogicalTag::ZERO,
            stage: EventStage::SynapticTransition,
            event: EventId::new(1).unwrap(),
            source: None,
            target: NeuronId::new(2).unwrap(),
            shard: ShardId::new(1).unwrap(),
            route: None,
            charge: 1,
            fired,
            membrane_after: 0,
            emitted: 0,
        }
    }

    #[test]
    fn bounded_log_counts_overflow_instead_of_dropping_silently() {
        let mut log = TransitionLog::with_capacity(2);
        for fired in [true, false, true] {
            log.transition_committed(&transition(fired));
        }
        assert_eq!(log.entries().len(), 2);
        assert_eq!(log.overflowed(), 1);
        assert!(!log.complete());
        assert_eq!(log.fired().count(), 1);
    }

    #[test]
    fn absent_observer_declares_no_transition_observation() {
        const {
            assert!(!NoObserver::OBSERVES_TRANSITIONS);
            assert!(TransitionLog::OBSERVES_TRANSITIONS);
            assert!(<ObserverPair<NoObserver, TransitionLog>>::OBSERVES_TRANSITIONS);
            assert!(!<ObserverPair<NoObserver, NoObserver>>::OBSERVES_TRANSITIONS);
        }
    }
}
