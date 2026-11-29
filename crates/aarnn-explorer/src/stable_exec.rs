// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The `stable-sparse` execution backend.
//!
//! An `aarnn-explorer-sparse-v1` document with declared stable-kernel
//! parameters (`dynamics.stable`) is compiled into the stable executor's own
//! topology model (`TopologyGenerationModel`) and plan
//! (`CompiledExecutionPlan`), then executed by the indexed
//! `aarnn_rust::sparse_shard_executor::SparseShardExecutor`. Memory and time
//! scale with synapses and committed events; there is no dense matrix.
//!
//! The trial protocol is the dense backend's (`exec`): 2 ms frames, the same
//! deterministic phase-accumulator encoder and background-noise draws,
//! ticks `2f` (encoded spikes) and `2f + 1` (no input), and outputs read per
//! tick as 0.5 per output spike. Recording goes through the executor's
//! read-only observer seam (`aarnn_rust::execution_observer`), so observation
//! cannot change results.
//!
//! Identities:
//! - neurons: the dataset's integer IDs when every ID is a positive integer
//!   (FlyWire / BANC root IDs), otherwise a 64-bit FNV-1a hash of the ID
//!   string; a collision is an error;
//! - synapses: a hash of (pre, post) with a deterministic salt for parallel
//!   edges or collisions;
//! - trace events keep the explorer's generation-bound global index.
//!
//! What is not executed is reported, never substituted: gap junctions,
//! plasticity and neuromodulation are `Unsupported`; AARNN `cell_types` are
//! ignored by this backend and recorded as such in the source assumptions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use aarnn_rust::authoritative_shard::{
    BIOLOGICAL_STATE_SCHEMA_VERSION, FIXED_POINT_SCALE, StableTransitionInput,
};
use aarnn_rust::causal::CausalEvent;
use aarnn_rust::deterministic::{
    BrainId, CanonicalEventKey, ComponentId, EventId, EventStage, LogicalTag, NeuronId,
    PartitionGeneration, ShardId, SynapseId, TopologyGeneration,
};
use aarnn_rust::execution_observer::{
    NeuronStateView, ObservedTransition, StableExecutionObserver,
};
use aarnn_rust::shard_executor::{RoutedCausalEvent, StableShardExecutor};
use aarnn_rust::sparse_shard_executor::{
    ExternalInput, SparseExecutionError, SparseExecutorLimits, SparseMemoryReport,
    SparseShardExecutor,
};
use aarnn_rust::topology_model::{
    CompiledExecutionPlan, ComponentGraph, NeuronRecord, OwnershipRecord, ShardCapacity,
    SynapseRecord, TopologyGenerationModel, compile_execution_plan, plan_virtual_shards,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ExplorerError, Result, invalid};
use crate::exec::{FrameEncoder, RunOutput, RunSpec, Silence, digest_of, percentile};
use crate::gnat::{Event, EventKind};
use crate::model::{Role, StableKernelDecl, SynClass, Topology};

pub const BACKEND: &str = "stable-sparse";

/// Resource options of a compiled program (not biological parameters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StableOptions {
    /// Virtual shards of the compiled plan. Results do not depend on it.
    pub shards: u32,
    pub limits: SparseExecutorLimits,
    /// Also keep the inputs of the complete-fabric reference executor
    /// (`StableShardExecutor`), for equivalence checks on small networks.
    pub keep_reference: bool,
}

impl Default for StableOptions {
    fn default() -> Self {
        Self {
            shards: 8,
            limits: SparseExecutorLimits {
                // 2^27 pending events in total (4 GiB) across the default
                // shards; admission beyond it is rejected, never dropped.
                queue_capacity_per_shard: 1 << 24,
                max_transitions_per_tick: 1 << 34,
            },
            keep_reference: false,
        }
    }
}

/// Construction measurements, reported by `bench-stable` and the doctor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompileStats {
    pub neurons: u64,
    pub synapses: u64,
    pub shards: u64,
    pub components: u64,
    pub topology_ms: f64,
    pub plan_ms: f64,
    pub executor_ms: f64,
    pub executor_memory: Option<SparseMemoryReport>,
}

struct ReferenceParts {
    model: TopologyGenerationModel,
    plan: CompiledExecutionPlan,
    thresholds: HashMap<NeuronId, i64>,
    weights: HashMap<SynapseId, i64>,
}

/// A compiled stable-sparse network, ready to run any number of trials.
pub struct StableProgram {
    template: SparseShardExecutor,
    /// Topology global index of each executor neuron.
    global_of_exec: Vec<u32>,
    role_of_exec: Vec<Role>,
    /// Index within its role (sensory channel, hidden or output dense index).
    dense_of_exec: Vec<u32>,
    sensory_exec: Vec<u32>,
    hidden_exec: Vec<u32>,
    sensory_names: Vec<String>,
    output_names: Vec<String>,
    counts: (usize, usize, usize),
    plasticity_declared: bool,
    reference: Option<ReferenceParts>,
    stats: CompileStats,
}

fn fnv(domain: &[u8], parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in domain.iter().chain(parts.iter().flat_map(|p| p.iter())) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Stable neuron identities for the executor (see the module docs).
fn neuron_ids(topo: &Topology) -> Result<Vec<NeuronId>> {
    let numeric: Option<Vec<u64>> = topo
        .neurons
        .iter()
        .map(|n| n.id.parse::<u64>().ok().filter(|&x| x > 0))
        .collect();
    if let Some(raw) = numeric {
        let mut seen = HashSet::with_capacity(raw.len());
        if raw.iter().all(|x| seen.insert(*x)) {
            return raw
                .into_iter()
                .map(|x| Ok(NeuronId::new(x)?))
                .collect::<std::result::Result<Vec<_>, aarnn_rust::deterministic::PrimitiveError>>()
                .map_err(|e| ExplorerError::Internal(e.to_string()));
        }
    }
    let mut seen = HashSet::with_capacity(topo.neurons.len());
    let mut out = Vec::with_capacity(topo.neurons.len());
    for n in &topo.neurons {
        let h = fnv(b"aarnn-explorer:neuron:v1\0", &[n.id.as_bytes()]).max(1);
        if !seen.insert(h) {
            return invalid(format!(
                "neuron {}: its 64-bit identity hash collides with another neuron; give the dataset integer IDs",
                n.id
            ));
        }
        out.push(NeuronId::new(h).map_err(|e| ExplorerError::Internal(e.to_string()))?);
    }
    Ok(out)
}

fn quantise(x: f64, quantum: f64, what: &str) -> Result<i64> {
    let units = (x * quantum).round_ties_even();
    let max = (i64::MAX / FIXED_POINT_SCALE) as f64;
    if !units.is_finite() || units.abs() > max {
        return invalid(format!(
            "{what} = {x}: outside the stable kernel's fixed-point range at charge quantum {quantum}"
        ));
    }
    Ok(units as i64)
}

fn exec_error(e: SparseExecutionError) -> ExplorerError {
    match e {
        SparseExecutionError::QueueFull { .. } | SparseExecutionError::NonConvergence { .. } => {
            ExplorerError::Budget(e.to_string())
        }
        SparseExecutionError::Overflow(_) => ExplorerError::InvalidInput(e.to_string()),
        e => ExplorerError::Internal(e.to_string()),
    }
}

impl StableProgram {
    /// Compile a stable-sparse executable document (as stored on import).
    pub fn from_document(
        doc: &Value,
        options: &StableOptions,
    ) -> Result<(Topology, StableProgram)> {
        let (topo, decl) = crate::model::stable_source(doc)?;
        let program = StableProgram::compile(&topo, &decl, options)?;
        Ok((topo, program))
    }

    /// Compile a declared topology for the stable reference kernel.
    pub fn compile(
        topo: &Topology,
        decl: &StableKernelDecl,
        options: &StableOptions,
    ) -> Result<StableProgram> {
        decl.validate()?;
        if options.shards == 0 {
            return invalid("stable-sparse: at least one virtual shard is required");
        }
        let t0 = Instant::now();
        let q = decl.charge_quantum;
        let ids = neuron_ids(topo)?;
        let mut thresholds = HashMap::with_capacity(ids.len());
        let mut records = Vec::with_capacity(ids.len());
        for (n, id) in topo.neurons.iter().zip(&ids) {
            let units = if n.role == Role::Sensory {
                1
            } else {
                quantise(decl.threshold_of(&n.type_name), q, "threshold")?
            };
            thresholds.insert(*id, units * FIXED_POINT_SCALE);
            records.push(NeuronRecord { id: *id });
        }
        let mut weights = HashMap::with_capacity(topo.synapses.len());
        let mut synapses = Vec::with_capacity(topo.synapses.len());
        for s in &topo.synapses {
            if s.class == SynClass::Electrical {
                if s.weight != 0.0 {
                    return Err(ExplorerError::Unsupported(format!(
                        "electrical synapse {}: the stable reference kernel has no gap junctions",
                        s.id
                    )));
                }
                continue;
            }
            if !s.weight.is_finite() {
                return Err(ExplorerError::Unsupported(format!(
                    "synapse {} has an unknown weight: structural-only",
                    s.id
                )));
            }
            let (pre, post) = (ids[s.pre as usize], ids[s.post as usize]);
            let mut salt = 0u64;
            let id = loop {
                let h = fnv(
                    b"aarnn-explorer:synapse:v1\0",
                    &[
                        &pre.raw().to_be_bytes(),
                        &post.raw().to_be_bytes(),
                        &salt.to_be_bytes(),
                    ],
                )
                .max(1);
                let id = SynapseId::new(h).map_err(|e| ExplorerError::Internal(e.to_string()))?;
                if !weights.contains_key(&id) {
                    break id;
                }
                salt += 1;
            };
            weights.insert(id, quantise(s.weight, q, "weight")? * FIXED_POINT_SCALE);
            synapses.push(SynapseRecord {
                id,
                source: pre,
                target: post,
                delay_ticks: u64::from(s.delay_ticks),
            });
        }
        let model = TopologyGenerationModel::new(TopologyGeneration::INITIAL, records, synapses)
            .map_err(|e| ExplorerError::InvalidInput(format!("stable topology: {e}")))?;
        let topology_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let components = model.zero_delay_component_members();
        let component_weights: BTreeMap<ComponentId, u64> = components
            .iter()
            .map(|c| (c.id, c.members.len() as u64))
            .collect();
        let total = ids.len().max(1) as u64;
        let capacities = (1..=u64::from(options.shards))
            .map(|i| {
                Ok(ShardCapacity {
                    shard: ShardId::new(i).map_err(|e| ExplorerError::Internal(e.to_string()))?,
                    capacity: total,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let n_components = components.len() as u64;
        let graph = ComponentGraph {
            components,
            edges: Vec::new(),
        };
        let assignments = plan_virtual_shards(&graph, &component_weights, capacities)
            .map_err(|e| ExplorerError::Internal(format!("stable shard plan: {e}")))?;
        let mut shard_of_component = HashMap::with_capacity(graph.components.len());
        for a in &assignments {
            for c in &a.components {
                shard_of_component.insert(*c, a.shard);
            }
        }
        let mut shard_of_neuron = HashMap::with_capacity(ids.len());
        for c in &graph.components {
            for m in &c.members {
                shard_of_neuron.insert(*m, shard_of_component[&c.id]);
            }
        }
        drop(graph);
        // Recommended rule (specification 3.3, 9.2): the target shard owns
        // the terminal, weight, release state and plasticity trace.
        let ownership = model
            .synapses()
            .map(|s| {
                let owner = shard_of_neuron[&s.target];
                OwnershipRecord {
                    synapse: s.id,
                    terminal_owner: owner,
                    weight_owner: owner,
                    release_owner: owner,
                    plasticity_owner: owner,
                }
            })
            .collect();
        drop(shard_of_neuron);
        let plan =
            compile_execution_plan(&model, PartitionGeneration::INITIAL, assignments, ownership)
                .map_err(|e| ExplorerError::Internal(format!("stable execution plan: {e}")))?;
        let plan_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let template = SparseShardExecutor::from_plan(
            BrainId::new(1).map_err(|e| ExplorerError::Internal(e.to_string()))?,
            &model,
            &plan,
            |id| thresholds[&id],
            |id| weights[&id],
            options.limits,
        )
        .map_err(exec_error)?;
        let executor_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let n = template.neuron_count();
        let mut global_of_exec = vec![0u32; n];
        let mut role_of_exec = vec![Role::Hidden; n];
        let mut dense_of_exec = vec![0u32; n];
        let (s, h, o) = (
            topo.count(Role::Sensory),
            topo.count(Role::Hidden),
            topo.count(Role::Output),
        );
        let mut sensory_exec = vec![0u32; s];
        let mut hidden_exec = vec![0u32; h];
        for (g, (neuron, id)) in topo.neurons.iter().zip(&ids).enumerate() {
            let e = template.neuron_index(*id).ok_or_else(|| {
                ExplorerError::Internal(format!("neuron {} not compiled", neuron.id))
            })?;
            global_of_exec[e] = g as u32;
            role_of_exec[e] = neuron.role;
            dense_of_exec[e] = neuron.dense;
            match neuron.role {
                Role::Sensory => sensory_exec[neuron.dense as usize] = e as u32,
                Role::Hidden => hidden_exec[neuron.dense as usize] = e as u32,
                Role::Output => {}
            }
        }
        let names = |r: Role| {
            topo.neurons
                .iter()
                .filter(|n| n.role == r)
                .map(|n| n.id.clone())
                .collect::<Vec<_>>()
        };
        let stats = CompileStats {
            neurons: n as u64,
            synapses: template.synapse_count() as u64,
            shards: template.shard_count() as u64,
            components: n_components,
            topology_ms,
            plan_ms,
            executor_ms,
            executor_memory: Some(template.memory_report()),
        };
        let plasticity_declared = [
            "aarnn_plasticity_enabled",
            "growth_enabled",
            "morpho_growth_enabled",
        ]
        .iter()
        .any(|k| topo.model_flags.get(*k).and_then(Value::as_bool) == Some(true));
        let reference = options.keep_reference.then_some(ReferenceParts {
            model,
            plan,
            thresholds,
            weights,
        });
        Ok(StableProgram {
            template,
            global_of_exec,
            role_of_exec,
            dense_of_exec,
            sensory_exec,
            hidden_exec,
            sensory_names: names(Role::Sensory),
            output_names: names(Role::Output),
            counts: (s, h, o),
            plasticity_declared,
            reference,
            stats,
        })
    }

    pub fn stats(&self) -> &CompileStats {
        &self.stats
    }

    pub fn sensory_names(&self) -> &[String] {
        &self.sensory_names
    }

    pub fn output_names(&self) -> &[String] {
        &self.output_names
    }

    /// A fresh cold-start executor (shares the immutable compiled graph).
    pub fn executor(&self) -> SparseShardExecutor {
        self.template.clone()
    }

    /// Run one trial (see [`crate::exec::run_with`]).
    pub fn run_with(
        &self,
        spec: &RunSpec,
        n_frames: usize,
        input: &mut dyn FnMut(usize, &[f32]) -> Vec<f32>,
    ) -> Result<RunOutput> {
        self.run_probed(spec, n_frames, input, &[])
    }

    /// As [`Self::run_with`], also recording, at every closed tick, the
    /// membrane (model units) of the given hidden cells (dense indices).
    pub fn run_probed(
        &self,
        spec: &RunSpec,
        n_frames: usize,
        input: &mut dyn FnMut(usize, &[f32]) -> Vec<f32>,
        probes: &[u32],
    ) -> Result<RunOutput> {
        let mut engine = self.template.clone();
        self.drive(&mut engine, spec, n_frames, input, probes)
    }

    /// Run one trial on the complete-fabric reference executor instead of
    /// the indexed one (small networks; requires `keep_reference`).
    /// Silencing is not available on the reference engine.
    pub fn run_reference(
        &self,
        spec: &RunSpec,
        n_frames: usize,
        input: &mut dyn FnMut(usize, &[f32]) -> Vec<f32>,
    ) -> Result<RunOutput> {
        let parts = self.reference.as_ref().ok_or_else(|| {
            ExplorerError::Unsupported("the program was compiled without reference inputs".into())
        })?;
        let executor = StableShardExecutor::from_topology_with_parameters(
            self.template.brain_id(),
            &parts.model,
            parts.plan.clone(),
            |id| parts.thresholds[&id],
            |id| parts.weights[&id],
            self.template.limits().queue_capacity_per_shard,
            usize::MAX,
        )
        .map_err(|e| ExplorerError::Internal(e.to_string()))?;
        let mut engine = ReferenceEngine { executor };
        self.drive(&mut engine, spec, n_frames, input, &[])
    }

    fn drive<E: StableEngine>(
        &self,
        engine: &mut E,
        spec: &RunSpec,
        n_frames: usize,
        input: &mut dyn FnMut(usize, &[f32]) -> Vec<f32>,
        probes: &[u32],
    ) -> Result<RunOutput> {
        match spec.plasticity_policy.as_str() {
            "frozen" => {}
            "source" if self.plasticity_declared => {
                return Err(ExplorerError::Unsupported(
                    "plasticity_policy = source: the source declares plasticity or growth, which the stable reference kernel does not implement".into(),
                ));
            }
            "source" => {}
            p => {
                return Err(ExplorerError::InvalidInput(format!(
                    "plasticity policy {p:?}"
                )));
            }
        }
        let (s, h, o) = self.counts;
        for sl in &spec.silence {
            if sl.hidden as usize >= h || sl.end_tick <= sl.start_tick {
                return Err(ExplorerError::InvalidInput(format!(
                    "silence {sl:?}: bad cell or interval"
                )));
            }
        }
        let probe_ids = probes
            .iter()
            .map(|&j| {
                self.hidden_exec
                    .get(j as usize)
                    .and_then(|&e| self.template.neuron_id(e as usize))
                    .ok_or_else(|| {
                        ExplorerError::InvalidInput(format!("probe {j}: no such hidden cell"))
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut obs = TrialObserver {
            program: self,
            record: spec.record_events,
            out_fired: vec![false; o],
            hidden_spikes: 0,
            transitions: 0,
            events: Vec::new(),
            probes: probe_ids,
            probe_rows: Vec::new(),
        };
        let mut encoder = FrameEncoder::new(s, spec);
        let mut series: Vec<Vec<f32>> = Vec::with_capacity(n_frames);
        let mut step_ns = Vec::with_capacity(n_frames * 2);
        let mut saved: Vec<Option<Vec<(usize, i64)>>> = vec![None; spec.silence.len()];
        let no_outputs = vec![0.0f32; o];
        let started = Instant::now();
        for f in 0..n_frames {
            let values = input(
                f,
                series.last().map(|v| v.as_slice()).unwrap_or(&no_outputs),
            );
            if values.len() != s {
                return Err(ExplorerError::InvalidInput(format!(
                    "frame {f} has {} channels; the network has {s} sensory channels",
                    values.len()
                )));
            }
            let frame = encoder.encode(&values);
            let mut out_acc = vec![0.0f32; o];
            for sub in 0..2u64 {
                let tick = f as u64 * 2 + sub;
                apply_silence(
                    engine,
                    &self.template,
                    &self.hidden_exec,
                    &spec.silence,
                    &mut saved,
                    tick,
                )?;
                if sub == 0 {
                    for (i, &x) in frame.iter().enumerate() {
                        if x != 0 {
                            let id = fnv(
                                b"aarnn-explorer:input:v1\0",
                                &[&tick.to_be_bytes(), &(i as u64).to_be_bytes()],
                            )
                            .max(1);
                            engine.admit_input(ExternalInput {
                                event: EventId::new(id)
                                    .map_err(|e| ExplorerError::Internal(e.to_string()))?,
                                target: self
                                    .template
                                    .neuron_id(self.sensory_exec[i] as usize)
                                    .expect("compiled sensory neuron"),
                                tag: LogicalTag::new(tick, 0),
                                charge: 1,
                            })?;
                        }
                    }
                }
                obs.out_fired.fill(false);
                let t0 = Instant::now();
                engine.close_tick(tick, &mut obs)?;
                step_ns.push(t0.elapsed().as_nanos() as u64);
                for (k, fired) in obs.out_fired.iter().enumerate() {
                    if *fired {
                        out_acc[k] += 0.5;
                    }
                }
            }
            series.push(out_acc);
        }
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut raw = std::mem::take(&mut obs.events);
        raw.sort_unstable();
        let events: Vec<Event> = raw
            .into_iter()
            .enumerate()
            .map(|(seq, (tick, micro, neuron))| Event {
                id: seq as u64,
                tick,
                micro,
                neuron,
                kind: EventKind::Spike,
            })
            .collect();
        let mut ns = step_ns;
        Ok(RunOutput {
            frames: n_frames,
            ticks: n_frames as u64 * 2,
            sensory: s,
            hidden: h,
            outputs: o,
            digest: digest_of(&series, &[]),
            events_digest: digest_of(&[], &events),
            output_series: series,
            events,
            excluded_events: 0,
            exclusion_reasons: Vec::new(),
            step_ns_p50: percentile(&mut ns, 0.5),
            step_ns_p95: percentile(&mut ns, 0.95),
            step_ns_p99: percentile(&mut ns, 0.99),
            wall_ms,
            hidden_spikes: obs.hidden_spikes,
            graded_cells: 0,
            backend: Some(BACKEND.into()),
            committed_transitions: Some(obs.transitions),
            probe_series: (!probes.is_empty()).then_some(obs.probe_rows),
        })
    }
}

/// Silence windows: at `start_tick` the cell's outgoing weights are set to
/// zero (saving them), at `end_tick` restored, both at the tick boundary
/// before the tick is processed. The stable kernel reads a weight when the
/// presynaptic cell fires, so a spike fired inside the window carries no
/// charge and a spike fired before it keeps its charge (emission-time
/// semantics; the dense runner reads weights at delivery).
fn apply_silence<E: StableEngine>(
    engine: &mut E,
    template: &SparseShardExecutor,
    hidden_exec: &[u32],
    silence: &[Silence],
    saved: &mut [Option<Vec<(usize, i64)>>],
    tick: u64,
) -> Result<()> {
    for (k, sl) in silence.iter().enumerate() {
        let cell = hidden_exec[sl.hidden as usize] as usize;
        if tick == sl.start_tick && saved[k].is_none() {
            let mut old = Vec::new();
            for syn in template.outgoing(cell) {
                old.push((syn, engine.set_synapse_weight(syn, 0, tick)?));
            }
            saved[k] = Some(old);
        }
        if tick == sl.end_tick {
            if let Some(old) = saved[k].take() {
                for (syn, w) in old {
                    engine.set_synapse_weight(syn, w, tick)?;
                }
            }
        }
    }
    Ok(())
}

struct TrialObserver<'a> {
    program: &'a StableProgram,
    record: bool,
    out_fired: Vec<bool>,
    hidden_spikes: u64,
    transitions: u64,
    events: Vec<(u64, u32, u32)>,
    probes: Vec<NeuronId>,
    probe_rows: Vec<Vec<f32>>,
}

impl StableExecutionObserver for TrialObserver<'_> {
    fn transition_committed(&mut self, t: &ObservedTransition) {
        self.transitions += 1;
        if !t.fired {
            return;
        }
        let Some(e) = self.program.template.neuron_index(t.target) else {
            return;
        };
        match self.program.role_of_exec[e] {
            Role::Sensory => {}
            Role::Hidden => self.hidden_spikes += 1,
            Role::Output => self.out_fired[self.program.dense_of_exec[e] as usize] = true,
        }
        if self.record {
            self.events
                .push((t.tag.tick, t.tag.microstep, self.program.global_of_exec[e]));
        }
    }

    fn tick_closed(&mut self, _tick: u64, state: &dyn NeuronStateView) {
        if self.probes.is_empty() {
            return;
        }
        self.probe_rows.push(
            self.probes
                .iter()
                .map(|id| {
                    state
                        .neuron_state(*id)
                        .map(|n| n.membrane as f64 / FIXED_POINT_SCALE as f64)
                        .unwrap_or(f64::NAN) as f32
                })
                .collect(),
        );
    }
}

/// The operations the trial driver needs from a stable executor.
trait StableEngine {
    fn admit_input(&mut self, input: ExternalInput) -> Result<()>;
    fn close_tick<O: StableExecutionObserver>(&mut self, tick: u64, observer: &mut O)
    -> Result<()>;
    fn set_synapse_weight(&mut self, synapse: usize, weight: i64, tick: u64) -> Result<i64>;
}

impl StableEngine for SparseShardExecutor {
    fn admit_input(&mut self, input: ExternalInput) -> Result<()> {
        self.admit_external(input).map(|_| ()).map_err(exec_error)
    }

    fn close_tick<O: StableExecutionObserver>(
        &mut self,
        tick: u64,
        observer: &mut O,
    ) -> Result<()> {
        self.run_tick(tick, observer)
            .map(|_| ())
            .map_err(exec_error)
    }

    fn set_synapse_weight(&mut self, synapse: usize, weight: i64, tick: u64) -> Result<i64> {
        SparseShardExecutor::set_synapse_weight(self, synapse, weight, tick).map_err(exec_error)
    }
}

struct ReferenceEngine {
    executor: StableShardExecutor,
}

impl StableEngine for ReferenceEngine {
    fn admit_input(&mut self, input: ExternalInput) -> Result<()> {
        let payload = serde_json::to_vec(&StableTransitionInput {
            schema_version: BIOLOGICAL_STATE_SCHEMA_VERSION,
            source: None,
            target: input.target,
            charge: input.charge,
            delay_ticks: 0,
        })?;
        self.executor
            .admit(RoutedCausalEvent {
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
                    payload,
                    original_tag: input.tag,
                    deferred_from_nonconvergence: false,
                },
            })
            .map(|_| ())
            .map_err(|e| ExplorerError::Internal(e.to_string()))
    }

    fn close_tick<O: StableExecutionObserver>(
        &mut self,
        tick: u64,
        observer: &mut O,
    ) -> Result<()> {
        while self
            .executor
            .next_pending_tag()
            .is_some_and(|tag| tag.tick <= tick)
        {
            self.executor
                .step_observed(observer)
                .map_err(|e| ExplorerError::Internal(e.to_string()))?;
        }
        observer.tick_closed(tick, &self.executor);
        Ok(())
    }

    fn set_synapse_weight(&mut self, _synapse: usize, _weight: i64, _tick: u64) -> Result<i64> {
        Err(ExplorerError::Unsupported(
            "silencing on the reference engine (the complete-fabric executor has no parameter-change boundary)".into(),
        ))
    }
}
