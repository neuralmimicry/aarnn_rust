// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Local experiment executor: runs `aarnn-experiment` campaigns on private
//! AARNN [`Runner`] instances built from library templates.
//!
//! Each run builds its own network (growth, pruning and neuromodulation on,
//! as configured by the template), so experiments never touch a tenant's
//! stored workspaces, the shared brain or its robot links. Runs execute on
//! blocking threads in chunks, checking cancellation and the CPU quota
//! between chunks; the experiment service bounds how many run at once. This
//! executor sits behind the [`RunExecutor`] trait so the orchestrator can
//! take over placement later without changing the job API.
//!
//! Not yet: workspace snapshots and imported networks (they need the
//! non-blocking runtime export and the SONATA importer), synaptic
//! manipulations and embodiment engines. The capabilities say so and the
//! validator reports them as unsupported.

use crate::config::NetworkConfig;
use crate::engine::EngineSpec;
use crate::runner::Runner;
use aarnn_experiment::artefacts::{RunArtefacts, RunStats};
use aarnn_experiment::error::ExperimentError;
use aarnn_experiment::library;
use aarnn_experiment::network::{
    EngineCapabilities, NetworkDescriptor, NeuronAddress, NeuronLayout,
};
use aarnn_experiment::program::{Probe, RunProgram, StepInputs};
use aarnn_experiment::service::{BoxFuture, ResolvedNetwork, RunControl, RunExecutor, RunJob};
use aarnn_experiment::spec::{NetworkRef, PopulationKind, Receptor};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Executor settings.
#[derive(Clone, Debug)]
pub struct RunnerExecutorConfig {
    /// Runs executed at once by this process.
    pub parallel_runs: u32,
    /// Steps between cancellation and quota checks.
    pub chunk_steps: u64,
    /// Largest network (neurons) a run may build here.
    pub max_neurons: u64,
    /// Node class for cost accounting.
    pub node_class: String,
}

impl RunnerExecutorConfig {
    /// `NM_EXPERIMENT_PARALLEL_RUNS` (default: half the cores, at least 1),
    /// `NM_EXPERIMENT_CHUNK_STEPS` (200), `NM_EXPERIMENT_MAX_NEURONS`
    /// (20000), `NM_EXPERIMENT_NODE_CLASS` (`local`).
    pub fn from_env() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(2);
        let get = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
        };
        Self {
            parallel_runs: get("NM_EXPERIMENT_PARALLEL_RUNS")
                .map(|v| v as u32)
                .unwrap_or((cores / 2).max(1))
                .clamp(1, 64),
            chunk_steps: get("NM_EXPERIMENT_CHUNK_STEPS")
                .unwrap_or(200)
                .clamp(1, 100_000),
            max_neurons: get("NM_EXPERIMENT_MAX_NEURONS").unwrap_or(20_000).max(1),
            node_class: std::env::var("NM_EXPERIMENT_NODE_CLASS")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "local".into()),
        }
    }
}

/// The template a network reference builds.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct TemplateKey {
    template: String,
    variant: Option<String>,
}

/// Runs experiments on private Runner instances.
pub struct RunnerExecutor {
    config: RunnerExecutorConfig,
    resolved: Mutex<HashMap<TemplateKey, Arc<ResolvedNetwork>>>,
}

fn engine_error(message: impl Into<String>) -> ExperimentError {
    ExperimentError::Engine {
        message: message.into(),
        retryable: false,
    }
}

/// The network configuration a template builds: the defaults, overlaid
/// with the body profile's generated configuration when the template has a
/// body, and the Izhikevich class for single cells.
fn template_spec(key: &TemplateKey) -> Result<EngineSpec, ExperimentError> {
    let template =
        library::template(&key.template).ok_or_else(|| ExperimentError::NetworkNotFound {
            network: key.template.clone(),
        })?;
    let mut net =
        serde_json::to_value(NetworkConfig::default()).map_err(|e| ExperimentError::Internal {
            message: e.to_string(),
        })?;
    let overlay: Option<Value> = match (key.template.as_str(), template.body.as_deref()) {
        ("single_cell", _) => Some(json!({
            "num_sensory_neurons": 1,
            "num_hidden_layers": 1,
            "num_hidden_per_layer_initial": 1,
            "num_output_neurons": 1,
        })),
        (_, Some(body)) => body_config(body),
        _ => None,
    };
    if let (Some(Value::Object(overlay)), Value::Object(base)) = (overlay, &mut net) {
        for (k, v) in overlay {
            base.insert(k, v);
        }
    }
    if let (Some(variant), Value::Object(base)) = (&key.variant, &mut net)
        && let Some(Value::Object(bio)) = base.get_mut("aarnn_bio")
    {
        bio.insert("izh_preset".into(), json!(variant.to_uppercase()));
    }
    let net: NetworkConfig =
        serde_json::from_value(net).map_err(|e| engine_error(format!("template config: {e}")))?;
    Ok(EngineSpec {
        net,
        ..EngineSpec::default()
    })
}

/// The generated network configuration of a body profile.
fn body_config(body: &str) -> Option<Value> {
    let text = match body {
        "celegans" => include_str!("../sim/content/embodiments/generated/celegans.config.json"),
        "drosophila_banc" => {
            include_str!("../sim/content/embodiments/generated/drosophila_banc.config.json")
        }
        "hexapod" => include_str!("../sim/content/embodiments/generated/hexapod.config.json"),
        "nao" => include_str!("../sim/content/embodiments/generated/nao.config.json"),
        "zebrafish" => include_str!("../sim/content/embodiments/generated/zebrafish.config.json"),
        _ => return None,
    };
    serde_json::from_str(text).ok()
}

fn total_neurons(spec: &EngineSpec) -> u64 {
    let net = &spec.net;
    (net.num_sensory_neurons + net.num_output_neurons) as u64
        + (net.num_hidden_layers as u64) * (net.num_hidden_per_layer_initial as u64)
}

fn build_runner(spec: &EngineSpec, seed: u64) -> Result<Runner, ExperimentError> {
    // The Runner forks its generator from the thread's; seed it so reruns
    // of the same spec give the same result.
    fastrand::seed(seed);
    let runner = Runner::new(
        spec.lif,
        spec.stdp,
        spec.net.clone(),
        spec.neuron_model()
            .map_err(|e| engine_error(e.to_string()))?,
        spec.learning().map_err(|e| engine_error(e.to_string()))?,
    );
    // Morphology evolves on the stepping thread. Asynchronous morphology
    // (the `ui` default) applies a result when its own thread finishes, so
    // two runs of the same seeded spec could differ by timing alone.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    let runner = {
        let mut runner = runner;
        runner.set_morpho_async(false);
        runner
    };
    Ok(runner)
}

fn describe(key: &TemplateKey, spec: &EngineSpec, runner: &Runner) -> NetworkDescriptor {
    let template = library::template(&key.template);
    let hidden: Vec<u32> = (0..runner.net.num_hidden_layers)
        .map(|layer| runner.layer_size(layer) as u32)
        .collect();
    let id = match &key.variant {
        Some(variant) => format!("{}:{}", key.template, variant),
        None => key.template.clone(),
    };
    NetworkDescriptor {
        name: template
            .as_ref()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| id.clone()),
        id: id.clone(),
        species: template.as_ref().map(|t| t.species.clone()),
        neuron_model: spec.neuron_model.clone(),
        aarnn_depth: runner.net.aarnn_layer_depth as u8,
        dt_ms: runner.lif.dt,
        sensory: runner.net.num_sensory_neurons as u32,
        hidden_layers: hidden,
        output: runner.net.num_output_neurons as u32,
        synapses: 0,
        growth_enabled: runner.net.growth_enabled,
        labels: BTreeMap::new(),
        node_sets: BTreeMap::new(),
        digest: Some(aarnn_experiment::campaign::digest_value(&json!([
            "aarnn-template",
            id,
            serde_json::to_value(spec).unwrap_or(Value::Null),
        ]))),
    }
}

/// Reads voltages and modulators from a Runner.
struct RunnerProbe<'a> {
    runner: &'a Runner,
    layout: &'a NeuronLayout,
}

impl Probe for RunnerProbe<'_> {
    fn voltage_mv(&self, neuron: NeuronAddress) -> f64 {
        match neuron.population {
            PopulationKind::Hidden => self
                .layout
                .split_hidden(neuron.index)
                .and_then(|(layer, i)| self.runner.v_h.get(layer).and_then(|v| v.get(i)))
                .copied()
                .unwrap_or(f64::NAN),
            PopulationKind::Output => self
                .runner
                .v_o
                .get(neuron.index as usize)
                .copied()
                .unwrap_or(f64::NAN),
            PopulationKind::Sensory => f64::NAN,
        }
    }

    fn synaptic(&self, _: NeuronAddress, _: Receptor) -> f64 {
        f64::NAN
    }

    fn neuromodulators(&self) -> [f64; 4] {
        [
            self.runner.neuromod_dopamine as f64,
            self.runner.neuromod_ach as f64,
            self.runner.neuromod_serotonin as f64,
            self.runner.neuromod_noradrenaline as f64,
        ]
    }
}

fn voltage_mut<'a>(
    runner: &'a mut Runner,
    layout: &NeuronLayout,
    neuron: NeuronAddress,
) -> Option<&'a mut f64> {
    match neuron.population {
        PopulationKind::Hidden => {
            let (layer, i) = layout.split_hidden(neuron.index)?;
            runner.v_h.get_mut(layer)?.get_mut(i)
        }
        PopulationKind::Output => runner.v_o.get_mut(neuron.index as usize),
        PopulationKind::Sensory => None,
    }
}

fn set_modulators(runner: &mut Runner, levels: &[Option<f64>; 4]) {
    if let Some(level) = levels[0] {
        runner.neuromod_dopamine = level as f32;
    }
    if let Some(level) = levels[1] {
        runner.neuromod_ach = level as f32;
    }
    if let Some(level) = levels[2] {
        runner.neuromod_serotonin = level as f32;
    }
    if let Some(level) = levels[3] {
        runner.neuromod_noradrenaline = level as f32;
    }
}

/// A forced spike drives the membrane well past threshold for one step.
const FORCED_SPIKE_MV: f64 = 60.0;

/// Ends the run once its recordings reach the job's result budget (the
/// program stops recording there, so memory stays bounded).
fn result_budget(program: &RunProgram) -> Result<(), ExperimentError> {
    if program.result_budget_exceeded() {
        Err(ExperimentError::QuotaExceeded {
            run: program.index,
            resource: "result bytes".into(),
            limit: program.recorded_bytes() as f64,
        })
    } else {
        Ok(())
    }
}

fn run_blocking(
    program: &mut RunProgram,
    runner: &mut Runner,
    layout: &NeuronLayout,
    control: &RunControl,
    chunk: u64,
    quota_cpu_s: f64,
) -> Result<(), ExperimentError> {
    if let Some(v0) = program.v_init_mv {
        for layer in runner.v_h.iter_mut() {
            layer.fill(v0);
        }
        runner.v_o.fill(v0);
    }
    for (neuron, offset) in program.threshold_offsets.clone() {
        match neuron.population {
            PopulationKind::Hidden => {
                if let Some((layer, i)) = layout.split_hidden(neuron.index)
                    && let Some(slot) = runner
                        .thr_offset_h
                        .get_mut(layer)
                        .and_then(|t| t.get_mut(i))
                {
                    *slot += offset;
                }
            }
            PopulationKind::Output => {
                if let Some(slot) = runner.thr_offset_o.get_mut(neuron.index as usize) {
                    *slot += offset;
                }
            }
            PopulationKind::Sensory => {}
        }
    }
    set_modulators(runner, &program.initial_neuromodulators);
    let sensory_len = runner.net.num_sensory_neurons;
    let total = program.development_steps + program.steps;
    let started = Instant::now();
    let mut inputs = StepInputs::default();
    let mut sensory = vec![0i8; sensory_len];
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
            result_budget(program)?;
        }
        let in_experiment = global >= program.development_steps;
        let step = global.saturating_sub(program.development_steps);
        sensory.fill(0);
        if in_experiment {
            program.inputs(step, &mut inputs);
            set_modulators(runner, &inputs.neuromodulators);
            for &i in &inputs.sensory_spikes {
                if let Some(slot) = sensory.get_mut(i as usize) {
                    *slot = 1;
                }
            }
            for n in &inputs.forced_spikes {
                if n.population == PopulationKind::Sensory {
                    if let Some(slot) = sensory.get_mut(n.index as usize) {
                        *slot = 1;
                    }
                } else if let Some(v) = voltage_mut(runner, layout, *n) {
                    *v = v.max(FORCED_SPIKE_MV);
                }
            }
            for (n, current) in &inputs.current_na {
                let dv = program.voltage_increment_mv(*current);
                if let Some(v) = voltage_mut(runner, layout, *n) {
                    *v += dv;
                }
            }
            for (n, clamp) in &inputs.clamp_mv {
                if let Some(v) = voltage_mut(runner, layout, *n) {
                    *v = *clamp;
                }
            }
        }
        let out = runner.step(Some(&sensory));
        if in_experiment {
            for (n, clamp) in &inputs.clamp_mv {
                if let Some(v) = voltage_mut(runner, layout, *n) {
                    *v = *clamp;
                }
            }
            spikes.clear();
            spikes.extend(
                sensory
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| **s != 0)
                    .map(|(i, _)| NeuronAddress::new(PopulationKind::Sensory, i as u32)),
            );
            let mut offset = 0u32;
            for layer in &out.spk_h {
                spikes.extend(
                    layer
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| **s != 0)
                        .map(|(i, _)| {
                            NeuronAddress::new(PopulationKind::Hidden, offset + i as u32)
                        }),
                );
                offset += layer.len() as u32;
            }
            spikes.extend(
                out.spk_o
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| **s != 0)
                    .map(|(i, _)| NeuronAddress::new(PopulationKind::Output, i as u32)),
            );
            program.record(step, &RunnerProbe { runner, layout }, &spikes);
        }
    }
    control.progress(total, total);
    result_budget(program)
}

impl RunnerExecutor {
    pub fn new(config: RunnerExecutorConfig) -> Self {
        Self {
            config,
            resolved: Mutex::new(HashMap::new()),
        }
    }

    pub fn from_env() -> Self {
        Self::new(RunnerExecutorConfig::from_env())
    }

    fn key(network: &NetworkRef) -> Result<TemplateKey, ExperimentError> {
        match network {
            NetworkRef::Template { template, variant } => Ok(TemplateKey {
                template: template.clone(),
                variant: variant.clone(),
            }),
            NetworkRef::Workspace { workspace_id } => Err(ExperimentError::Unsupported {
                message: format!(
                    "experiments on stored workspaces (`{workspace_id}`) are not available on this server yet; use a template"
                ),
            }),
            NetworkRef::Imported { import_id } => Err(ExperimentError::Unsupported {
                message: format!(
                    "imported networks (`{import_id}`) are not available on this server yet"
                ),
            }),
        }
    }

    async fn resolve_key(&self, key: TemplateKey) -> Result<Arc<ResolvedNetwork>, ExperimentError> {
        if let Some(found) = self.resolved.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return Ok(found);
        }
        let spec = template_spec(&key)?;
        if total_neurons(&spec) > self.config.max_neurons {
            return Err(ExperimentError::Unsupported {
                message: format!(
                    "template `{}` has more than {} neurons, the limit on this server",
                    key.template, self.config.max_neurons
                ),
            });
        }
        let key_for_build = key.clone();
        // Building a Runner allocates the whole network: off the runtime.
        let resolved = tokio::task::spawn_blocking(move || {
            let runner = build_runner(&spec, 0)?;
            let descriptor = describe(&key_for_build, &spec, &runner);
            let layout = NeuronLayout::from_descriptor(&descriptor);
            Ok::<_, ExperimentError>(ResolvedNetwork { descriptor, layout })
        })
        .await
        .map_err(|e| ExperimentError::Internal {
            message: e.to_string(),
        })??;
        let resolved = Arc::new(resolved);
        if let Ok(mut map) = self.resolved.lock() {
            map.insert(key, resolved.clone());
        }
        Ok(resolved)
    }
}

impl RunExecutor for RunnerExecutor {
    fn capabilities(&self) -> EngineCapabilities {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        EngineCapabilities {
            executor: "aarnn-local".into(),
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
            labels: false,
            gpu: false,
            parallel_runs: self.config.parallel_runs,
            cores_per_run: 1,
            node_class: self.config.node_class.clone(),
        }
    }

    fn list_networks<'a>(
        &'a self,
        _tenant: &'a str,
    ) -> BoxFuture<'a, Result<Vec<NetworkDescriptor>, ExperimentError>> {
        // Stored workspaces are listed once this executor can run them;
        // templates are in the library.
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn resolve<'a>(
        &'a self,
        _tenant: &'a str,
        network: &'a NetworkRef,
    ) -> BoxFuture<'a, Result<ResolvedNetwork, ExperimentError>> {
        Box::pin(async move {
            let key = Self::key(network)?;
            Ok((*self.resolve_key(key).await?).clone())
        })
    }

    fn execute(
        &self,
        job: RunJob,
        control: RunControl,
    ) -> BoxFuture<'static, Result<RunArtefacts, ExperimentError>> {
        let chunk = self.config.chunk_steps;
        let node_class = self.config.node_class.clone();
        let key = Self::key(&job.network);
        Box::pin(async move {
            let key = key?;
            let spec = template_spec(&key)?;
            let started = Instant::now();
            let handle = tokio::task::spawn_blocking(move || {
                let sets = aarnn_experiment::network::resolve_sets(
                    &job.run.spec.neuron_sets,
                    &job.resolved.layout,
                )
                .map_err(|e| engine_error(e.to_string()))?;
                let mut runner = build_runner(&spec, job.run.spec.initialise.random_seed.get())?;
                // Izhikevich rheobase for the cell class: ((5 - b)^2 / 0.16
                // - 140) mV/ms times the capacitance (pF) gives pA.
                let b = crate::config::IzhikevichParams::from_preset(
                    &spec.net.aarnn_bio.izh_preset,
                    spec.lif.dt,
                )
                .recovery_sensitivity_b;
                let capacitance = job
                    .run
                    .spec
                    .initialise
                    .membrane_capacitance_pf
                    .as_ref()
                    .map(|c| c.get())
                    .unwrap_or(aarnn_experiment::program::DEFAULT_CAPACITANCE_PF);
                let rheobase =
                    (((5.0 - b) * (5.0 - b) / 0.16 - 140.0) * capacitance / 1000.0).max(0.01);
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
                    &mut runner,
                    &job.resolved.layout,
                    &control,
                    chunk,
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
                    executor: "aarnn-local".into(),
                    node: "local".into(),
                    node_class,
                    development_steps: program.development_steps,
                    steps: program.steps,
                    sim_ms: program.steps as f64 * program.dt_ms,
                    estimated_cpu_seconds: job.estimated_cpu_seconds,
                    engine_digest: Some(format!("aarnn_rust {}", env!("CARGO_PKG_VERSION"))),
                    ..RunStats::default()
                };
                Ok::<_, ExperimentError>(artefacts)
            });
            let mut artefacts = handle.await.map_err(|e| ExperimentError::Internal {
                message: e.to_string(),
            })??;
            let wall = started.elapsed().as_secs_f64();
            artefacts.stats.wall_seconds = wall;
            artefacts.stats.cpu_seconds = wall;
            artefacts.seal();
            Ok(artefacts)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aarnn_experiment::estimate::CostModel;
    use aarnn_experiment::service::{ExperimentState, SubmitRequest};
    use aarnn_experiment::{ExperimentService, ServiceConfig};
    use std::time::Duration;

    fn executor() -> RunnerExecutor {
        RunnerExecutor::new(RunnerExecutorConfig {
            parallel_runs: 2,
            chunk_steps: 50,
            max_neurons: 20_000,
            node_class: "test".into(),
        })
    }

    fn iv_spec() -> aarnn_experiment::ExperimentSpec {
        let mut spec = library::examples()
            .into_iter()
            .find(|e| e.id == "l5_iv_curve")
            .unwrap()
            .spec;
        spec.initialise.duration_ms = aarnn_experiment::scan::Scan::One(300.0);
        if let Some(aarnn_experiment::spec::Stimulus::ConstantCurrent(step)) =
            spec.stimuli.get_mut("iv_steps")
        {
            step.delivery.duration_ms = aarnn_experiment::scan::Scan::One(200.0);
            step.amplitude_na = aarnn_experiment::scan::Scan::Many(vec![-0.1, 0.4]);
        }
        if let Some(aarnn_experiment::spec::Timestamps::Single(t)) =
            spec.timestamps.get_mut("step_on")
        {
            t.start_time_ms = aarnn_experiment::scan::Scan::One(50.0);
        }
        spec.analyses.clear();
        spec
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runs_an_iv_protocol_on_a_runner_cell_reproducibly() {
        let service = ExperimentService::new(
            Arc::new(executor()),
            ServiceConfig::default(),
            CostModel::builtin(),
        );
        let spec = iv_spec();
        let mut digests = Vec::new();
        for key in ["a", "b"] {
            // Re-read the estimate each time: a finished experiment
            // calibrates the cost model, which changes the next estimate.
            let assessment = service.assess_spec("t", &spec).await;
            assert!(assessment.report.valid, "{:#?}", assessment.report);
            let network = assessment.network.unwrap();
            assert_eq!(network.hidden(), 1);
            let estimate = assessment.estimate.unwrap();
            let receipt = service
                .submit(
                    "t",
                    SubmitRequest {
                        spec: spec.clone(),
                        estimate_digest: estimate.digest.clone(),
                        idempotency_key: Some(key.into()),
                        physical_approval: None,
                    },
                )
                .await
                .unwrap();
            let mut rx = service.subscribe("t", &receipt.experiment_id).unwrap();
            tokio::time::timeout(Duration::from_secs(120), async {
                while !rx.borrow().state.is_final() {
                    rx.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
            let results = service
                .results("t", &receipt.experiment_id, true)
                .await
                .unwrap();
            assert_eq!(results.status.state, ExperimentState::Completed);
            assert_eq!(results.runs.len(), 2);
            let v = &results.runs[1].traces["soma_v"];
            assert!(!v.values.is_empty());
            digests.push(
                results
                    .runs
                    .iter()
                    .map(|r| r.result_digest.clone())
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(digests[0], digests[1], "reruns must give the same digests");
    }

    #[tokio::test]
    async fn stored_and_imported_networks_are_refused_clearly() {
        let executor = executor();
        let err = executor
            .resolve(
                "t",
                &NetworkRef::Workspace {
                    workspace_id: "t/x".into(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "unsupported");
    }
}
