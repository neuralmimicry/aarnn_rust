// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A self-contained executor for tests, demos and `aarnn-mcp --mock`.
//!
//! It is not AARNN: each hidden and output neuron is an independent
//! Izhikevich point neuron with no synapses, growth or neuromodulated
//! transmission. It exists so the job layer, the MCP server and the chat
//! can be exercised without the engine. Results say `executor: mock`.

use crate::artefacts::{RunArtefacts, RunStats};
use crate::error::ExperimentError;
use crate::library;
use crate::network::{EngineCapabilities, NetworkDescriptor, NeuronAddress, NeuronLayout};
use crate::program::{Probe, RunProgram, StepInputs};
use crate::service::{BoxFuture, ResolvedNetwork, RunControl, RunExecutor, RunJob};
use crate::spec::{NetworkRef, NeuronProperty, PopulationKind, Receptor};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Izhikevich (2003) regular-spiking parameters.
const A: f64 = 0.02;
const B: f64 = 0.2;
const C: f64 = -65.0;
const D: f64 = 8.0;
const PEAK_MV: f64 = 30.0;

/// The mock executor.
#[derive(Clone, Debug)]
pub struct MockExecutor {
    /// Steps per chunk between cancel checks and yields.
    pub chunk_steps: u64,
    /// Sleep after each chunk (simulates a slow engine in tests).
    pub chunk_delay: Duration,
    pub parallel_runs: u32,
}

impl Default for MockExecutor {
    fn default() -> Self {
        Self {
            chunk_steps: 500,
            chunk_delay: Duration::ZERO,
            parallel_runs: 4,
        }
    }
}

fn caps(parallel: u32) -> EngineCapabilities {
    let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    EngineCapabilities {
        executor: "mock".into(),
        stimuli: set(&[
            "constant_current",
            "linear_current",
            "pulse_current",
            "sinusoidal_current",
            "noise_current",
            "relative_constant_current",
            "relative_linear_current",
            "relative_noise_current",
            "poisson_spikes",
            "sinusoidal_poisson_spikes",
            "regular_spikes",
            "synchronous_spikes",
            "spike_replay",
            "sensory_drive",
            "neuromodulator_pulse",
        ]),
        recordings: set(&["spikes", "voltage", "neuromodulators", "population_rate"]),
        synaptic_manipulations: BTreeSet::new(),
        neuronal_manipulations: set(&["silence", "threshold_offset"]),
        embodiment_engines: BTreeSet::new(),
        labels: true,
        gpu: false,
        parallel_runs: parallel,
        cores_per_run: 1,
        node_class: "mock".into(),
    }
}

fn descriptor(
    id: &str,
    sensory: u32,
    hidden: Vec<u32>,
    output: u32,
    species: &str,
) -> NetworkDescriptor {
    NetworkDescriptor {
        id: id.into(),
        name: id.into(),
        species: Some(species.into()),
        neuron_model: "izh".into(),
        aarnn_depth: 1,
        dt_ms: 1.0,
        sensory,
        hidden_layers: hidden,
        output,
        synapses: 0,
        growth_enabled: true,
        labels: BTreeMap::new(),
        node_sets: BTreeMap::new(),
        digest: Some(crate::campaign::digest_value(&serde_json::json!([
            "mock", id
        ]))),
    }
}

fn label(
    descriptor: &mut NetworkDescriptor,
    layout: &mut NeuronLayout,
    property: NeuronProperty,
    key: &str,
    value: &str,
    neurons: Vec<NeuronAddress>,
) {
    descriptor
        .labels
        .entry(key.into())
        .or_default()
        .insert(value.into(), neurons.len() as u32);
    layout
        .labels
        .insert((property, value.to_lowercase()), neurons);
}

impl MockExecutor {
    fn network(
        &self,
        tenant: &str,
        network: &NetworkRef,
    ) -> Result<ResolvedNetwork, ExperimentError> {
        let mut descriptor = match network {
            NetworkRef::Template { template, .. } => {
                let found = library::template(template).ok_or_else(|| {
                    ExperimentError::NetworkNotFound {
                        network: template.clone(),
                    }
                })?;
                match found.body.as_deref().and_then(library::body) {
                    Some(body) => descriptor(
                        template,
                        body.sensory,
                        vec![64],
                        body.output,
                        &found.species,
                    ),
                    None if template == "single_cell" => {
                        descriptor(template, 1, vec![1], 1, &found.species)
                    }
                    None => descriptor(template, 16, vec![64, 32], 8, &found.species),
                }
            }
            NetworkRef::Workspace { workspace_id }
                if workspace_id.starts_with(&format!("{tenant}/")) =>
            {
                descriptor(workspace_id, 8, vec![32], 4, "human")
            }
            NetworkRef::Workspace { workspace_id } => {
                return Err(ExperimentError::NetworkNotFound {
                    network: workspace_id.clone(),
                });
            }
            NetworkRef::Imported { import_id } => {
                return Err(ExperimentError::NetworkNotFound {
                    network: import_id.clone(),
                });
            }
        };
        let mut layout = NeuronLayout::from_descriptor(&descriptor);
        if descriptor.species.as_deref() == Some("drosophila") {
            let sugar = (0..10)
                .map(|i| NeuronAddress::new(PopulationKind::Sensory, i))
                .collect();
            label(
                &mut descriptor,
                &mut layout,
                NeuronProperty::Modality,
                "modality",
                "sugar",
                sugar,
            );
            label(
                &mut descriptor,
                &mut layout,
                NeuronProperty::CellType,
                "cell_type",
                "MN9",
                vec![NeuronAddress::new(PopulationKind::Output, 0)],
            );
        }
        Ok(ResolvedNetwork { descriptor, layout })
    }
}

struct Cells {
    v: BTreeMap<NeuronAddress, f64>,
    u: BTreeMap<NeuronAddress, f64>,
    threshold: BTreeMap<NeuronAddress, f64>,
    modulators: [f64; 4],
}

impl Probe for Cells {
    fn voltage_mv(&self, neuron: NeuronAddress) -> f64 {
        self.v.get(&neuron).copied().unwrap_or(C)
    }

    fn synaptic(&self, _: NeuronAddress, _: Receptor) -> f64 {
        0.0
    }

    fn neuromodulators(&self) -> [f64; 4] {
        self.modulators
    }
}

/// Runs a compiled program on independent Izhikevich cells.
fn run_blocking(
    program: &mut RunProgram,
    layout: &NeuronLayout,
    control: &RunControl,
    chunk: u64,
    delay: Duration,
    quota_cpu_s: f64,
) -> Result<(), ExperimentError> {
    let mut cells = Cells {
        v: BTreeMap::new(),
        u: BTreeMap::new(),
        threshold: BTreeMap::new(),
        modulators: [0.0; 4],
    };
    for population in [PopulationKind::Hidden, PopulationKind::Output] {
        for i in 0..layout.population_len(population) {
            let n = NeuronAddress::new(population, i);
            let v0 = program.v_init_mv.unwrap_or(C);
            cells.v.insert(n, v0);
            cells.u.insert(n, B * v0);
        }
    }
    for (n, offset) in &program.threshold_offsets {
        cells.threshold.insert(*n, *offset);
    }
    for (i, level) in program.initial_neuromodulators.iter().enumerate() {
        if let Some(level) = level {
            cells.modulators[i] = *level;
        }
    }
    let total = program.development_steps + program.steps;
    let dt = program.dt_ms;
    let started = Instant::now();
    let mut inputs = StepInputs::default();
    let mut spikes = Vec::new();
    for global in 0..total {
        if global % chunk == 0 {
            control.progress(global, total);
            if control.cancelled() {
                return Err(ExperimentError::Cancelled);
            }
            if started.elapsed().as_secs_f64() > quota_cpu_s {
                return Err(ExperimentError::QuotaExceeded {
                    run: program.index,
                    resource: "CPU".into(),
                    limit: quota_cpu_s,
                });
            }
            if program.result_budget_exceeded() {
                return Err(ExperimentError::QuotaExceeded {
                    run: program.index,
                    resource: "result bytes".into(),
                    limit: program.recorded_bytes() as f64,
                });
            }
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
        }
        let in_experiment = global >= program.development_steps;
        let step = global.saturating_sub(program.development_steps);
        if in_experiment {
            program.inputs(step, &mut inputs);
        } else {
            inputs = StepInputs::default();
        }
        for (i, level) in inputs.neuromodulators.iter().enumerate() {
            if let Some(level) = level {
                cells.modulators[i] = *level;
            }
        }
        spikes.clear();
        spikes.extend(
            inputs
                .sensory_spikes
                .iter()
                .map(|&i| NeuronAddress::new(PopulationKind::Sensory, i)),
        );
        let keys: Vec<NeuronAddress> = cells.v.keys().copied().collect();
        for n in keys {
            let mut v = cells.v[&n];
            let mut u = cells.u[&n];
            let injected = inputs
                .current_na
                .get(&n)
                .map(|i| program.voltage_increment_mv(*i))
                .unwrap_or(0.0);
            // Two half steps for stability (as in Izhikevich 2003).
            for _ in 0..2 {
                v += 0.5 * dt * (0.04 * v * v + 5.0 * v + 140.0 - u);
            }
            v += injected;
            u += dt * A * (B * v - u);
            let peak = PEAK_MV + cells.threshold.get(&n).copied().unwrap_or(0.0);
            if v >= peak || inputs.forced_spikes.binary_search(&n).is_ok() {
                spikes.push(n);
                v = C;
                u += D;
            }
            if let Some((_, clamp)) = inputs.clamp_mv.iter().find(|(c, _)| *c == n) {
                v = *clamp;
            }
            cells.v.insert(n, v);
            cells.u.insert(n, u);
        }
        if in_experiment {
            program.record(step, &cells, &spikes);
        }
    }
    control.progress(total, total);
    if program.result_budget_exceeded() {
        return Err(ExperimentError::QuotaExceeded {
            run: program.index,
            resource: "result bytes".into(),
            limit: program.recorded_bytes() as f64,
        });
    }
    Ok(())
}

impl RunExecutor for MockExecutor {
    fn capabilities(&self) -> EngineCapabilities {
        caps(self.parallel_runs)
    }

    fn list_networks<'a>(
        &'a self,
        tenant: &'a str,
    ) -> BoxFuture<'a, Result<Vec<NetworkDescriptor>, ExperimentError>> {
        Box::pin(async move {
            Ok(vec![
                self.network(
                    tenant,
                    &NetworkRef::Workspace {
                        workspace_id: format!("{tenant}/demo"),
                    },
                )?
                .descriptor,
            ])
        })
    }

    fn resolve<'a>(
        &'a self,
        tenant: &'a str,
        network: &'a NetworkRef,
    ) -> BoxFuture<'a, Result<ResolvedNetwork, ExperimentError>> {
        Box::pin(async move { self.network(tenant, network) })
    }

    fn execute(
        &self,
        job: RunJob,
        control: RunControl,
    ) -> BoxFuture<'static, Result<RunArtefacts, ExperimentError>> {
        let chunk = self.chunk_steps.max(1);
        let delay = self.chunk_delay;
        Box::pin(async move {
            let started = Instant::now();
            let handle = tokio::task::spawn_blocking(move || {
                let sets =
                    crate::network::resolve_sets(&job.run.spec.neuron_sets, &job.resolved.layout)
                        .map_err(|e| ExperimentError::Engine {
                        message: e.to_string(),
                        retryable: false,
                    })?;
                // Izhikevich RS rheobase: ((5 - b)^2 / 0.16 - 140) mV/ms
                // times the capacitance.
                let capacitance = job
                    .run
                    .spec
                    .initialise
                    .membrane_capacitance_pf
                    .as_ref()
                    .map(|c| c.get())
                    .unwrap_or(crate::program::DEFAULT_CAPACITANCE_PF);
                let rheobase = ((5.0 - B) * (5.0 - B) / 0.16 - 140.0) * capacitance / 1000.0;
                let mut program = RunProgram::compile(
                    job.run.index,
                    &job.run.spec,
                    sets,
                    job.resolved.descriptor.dt_ms,
                    &|_| rheobase,
                );
                program.set_result_budget(job.max_result_bytes);
                run_blocking(
                    &mut program,
                    &job.resolved.layout,
                    &control,
                    chunk,
                    delay,
                    job.quota.cpu_seconds,
                )?;
                let mut artefacts = RunArtefacts {
                    index: job.run.index,
                    coordinates: job.run.coordinates.clone(),
                    run_digest: job.run.digest.clone(),
                    ..RunArtefacts::default()
                };
                program.take_recordings(&mut artefacts);
                artefacts.stats = RunStats {
                    executor: "mock".into(),
                    node: "local".into(),
                    node_class: "mock".into(),
                    development_steps: program.development_steps,
                    steps: program.steps,
                    sim_ms: program.steps as f64 * program.dt_ms,
                    ..RunStats::default()
                };
                artefacts.warnings.push(
                    "mock executor: independent point neurons without synapses, not an AARNN network".into(),
                );
                artefacts.seal();
                Ok::<_, ExperimentError>(artefacts)
            });
            let mut artefacts = handle.await.map_err(|e| ExperimentError::Internal {
                message: e.to_string(),
            })??;
            let seconds = started.elapsed().as_secs_f64();
            artefacts.stats.wall_seconds = seconds;
            artefacts.stats.cpu_seconds = seconds;
            Ok(artefacts)
        })
    }
}
