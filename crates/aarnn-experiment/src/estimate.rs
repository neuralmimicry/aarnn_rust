// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Resource and credit estimates (the dry run a person confirms before a
//! campaign is launched).
//!
//! The coefficients live in `data/cost-model.json`, with their provenance.
//! `NM_EXPERIMENT_COST_MODEL` may point at a replacement file. Each finished
//! run reports its actual CPU time; [`Calibration`] keeps a running ratio of
//! actual to estimated per tenant and node class and scales that tenant's
//! later estimates by it.

use crate::campaign::{ExpandedRun, digest_value};
use crate::network::{EngineCapabilities, NetworkDescriptor};
use crate::spec::{EmbodimentEngine, NumericalProfile, Recording, Stimulus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

/// Credit pricing of the cost model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreditRates {
    pub unit: String,
    pub per_cpu_hour: f64,
    pub per_gb_hour: f64,
    pub per_gpu_hour: f64,
    pub per_real_robot_minute: f64,
    pub minimum_per_run: f64,
}

/// The data-driven cost model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CostModel {
    pub version: String,
    pub provenance: String,
    pub reference_cores: u32,
    pub step_overhead_ns: f64,
    pub ns_per_neuron_step: f64,
    pub ns_per_neuron_squared_step: f64,
    pub ns_per_synapse_step: f64,
    pub ns_per_recorded_value: f64,
    pub depth_multiplier_per_tier: f64,
    pub run_overhead_bytes: f64,
    pub bytes_per_neuron: f64,
    pub bytes_per_neuron_squared: f64,
    pub bytes_per_synapse: f64,
    pub bytes_per_spike: f64,
    pub bytes_per_trace_sample: f64,
    pub assumed_rate_hz: f64,
    pub parallel_efficiency: f64,
    pub gpu_speedup: f64,
    pub physics_cpu_s_per_sim_s: BTreeMap<String, f64>,
    pub physics_gpu_s_per_sim_s: BTreeMap<String, f64>,
    pub credits: CreditRates,
    pub quota_headroom: f64,
    pub quota_floor_s: f64,
}

const BUILTIN_MODEL: &str = include_str!("../data/cost-model.json");

impl CostModel {
    /// The shipped model.
    pub fn builtin() -> Self {
        serde_json::from_str(BUILTIN_MODEL).expect("data/cost-model.json is valid")
    }

    /// `NM_EXPERIMENT_COST_MODEL` if set and readable, else the shipped
    /// model.
    pub fn from_env() -> Self {
        std::env::var("NM_EXPERIMENT_COST_MODEL")
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(Self::builtin)
    }
}

/// CPU and wall-time limits a run is held to (from its estimate).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Quota {
    pub cpu_seconds: f64,
    pub wall_seconds: f64,
}

/// Cost of one run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunCost {
    pub index: u32,
    pub steps: u64,
    pub cpu_seconds: f64,
    pub gpu_seconds: f64,
    pub wall_seconds: f64,
    pub memory_bytes: u64,
    pub result_bytes: u64,
    pub real_robot_seconds: f64,
    pub quota: Quota,
}

/// The estimate of a campaign.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Estimate {
    pub runs: u32,
    pub cpu_seconds: f64,
    pub gpu_seconds: f64,
    /// Wall time of the campaign with `parallel_runs` runs at once.
    pub wall_seconds: f64,
    pub memory_per_run_bytes: u64,
    pub peak_memory_bytes: u64,
    pub result_bytes: u64,
    pub real_robot_seconds: f64,
    pub credits: f64,
    pub credit_unit: String,
    pub parallel_runs: u32,
    pub node_class: String,
    pub cost_model_version: String,
    /// Ratio of actual to estimated CPU time applied (1 = uncalibrated).
    pub calibration_factor: f64,
    pub assumptions: Vec<String>,
    pub per_run: Vec<RunCost>,
    pub spec_digest: String,
    pub network_digest: Option<String>,
    /// Binds a confirmation to exactly this estimate.
    pub digest: String,
}

/// Weight of one run in a running factor.
const CALIBRATION_ALPHA: f64 = 0.2;
/// Most a factor moves in one update (multiplicative, either way).
pub const CALIBRATION_MAX_STEP: f64 = 1.25;
/// Tenants whose own factors set the shared one.
pub const CALIBRATION_MIN_TENANTS: usize = 3;
/// Tenants with their own factor (others use the shared one).
const CALIBRATION_MAX_TENANTS: usize = 10_000;

fn bounded_step(current: f64, target: f64) -> f64 {
    target
        .clamp(
            current / CALIBRATION_MAX_STEP,
            current * CALIBRATION_MAX_STEP,
        )
        .clamp(0.01, 100.0)
}

#[derive(Debug, Default)]
struct CalibrationState {
    /// Node class -> (shared factor, updates).
    shared: BTreeMap<String, (f64, u64)>,
    /// (tenant, node class) -> (factor, runs).
    tenants: HashMap<(String, String), (f64, u64)>,
}

/// Running ratio of actual to estimated CPU time.
///
/// Each tenant has its own factor per node class, moved only by that
/// tenant's runs, so one tenant's unusually cheap or expensive runs cannot
/// shrink another's quotas or change their prices. A tenant without its
/// own runs starts from the node class's shared factor, which is the
/// median of the factors of at least [`CALIBRATION_MIN_TENANTS`] tenants
/// (one outlier tenant cannot drag it). Every update moves a factor by at
/// most [`CALIBRATION_MAX_STEP`].
#[derive(Debug, Default)]
pub struct Calibration {
    state: Mutex<CalibrationState>,
}

impl Calibration {
    fn lock(&self) -> std::sync::MutexGuard<'_, CalibrationState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Records one finished run of `tenant` (exponentially weighted,
    /// alpha 0.2, bounded step).
    pub fn record(&self, tenant: &str, node_class: &str, estimated_cpu_s: f64, actual_cpu_s: f64) {
        if !(estimated_cpu_s > 0.0 && actual_cpu_s.is_finite() && actual_cpu_s >= 0.0) {
            return;
        }
        let ratio = (actual_cpu_s / estimated_cpu_s).clamp(0.01, 100.0);
        let mut state = self.lock();
        let key = (tenant.to_string(), node_class.to_string());
        if !state.tenants.contains_key(&key) && state.tenants.len() >= CALIBRATION_MAX_TENANTS {
            return;
        }
        let seed = state.shared.get(node_class).map_or(1.0, |s| s.0);
        let entry = state.tenants.entry(key).or_insert((seed, 0));
        let target = (1.0 - CALIBRATION_ALPHA) * entry.0 + CALIBRATION_ALPHA * ratio;
        entry.0 = bounded_step(entry.0, target);
        entry.1 += 1;
        let mut factors: Vec<f64> = state
            .tenants
            .iter()
            .filter(|((_, class), (_, runs))| class == node_class && *runs > 0)
            .map(|(_, (factor, _))| *factor)
            .collect();
        if factors.len() >= CALIBRATION_MIN_TENANTS {
            factors.sort_by(f64::total_cmp);
            let mid = factors.len() / 2;
            let median = if factors.len().is_multiple_of(2) {
                (factors[mid - 1] + factors[mid]) / 2.0
            } else {
                factors[mid]
            };
            let shared = state
                .shared
                .entry(node_class.to_string())
                .or_insert((1.0, 0));
            shared.0 = bounded_step(shared.0, median);
            shared.1 += 1;
        }
    }

    /// The factor for `tenant`'s estimates on `node_class`.
    pub fn factor(&self, tenant: &str, node_class: &str) -> f64 {
        let state = self.lock();
        state
            .tenants
            .get(&(tenant.to_string(), node_class.to_string()))
            .or_else(|| state.shared.get(node_class))
            .map_or(1.0, |(factor, _)| *factor)
    }

    /// The shared factor per node class.
    pub fn snapshot(&self) -> BTreeMap<String, (f64, u64)> {
        self.lock().shared.clone()
    }
}

fn expected_rate(spec: &crate::spec::ExperimentSpec, assumed: f64) -> f64 {
    let mut rate: f64 = assumed;
    for stimulus in spec.stimuli.values() {
        let candidate = match stimulus {
            Stimulus::PoissonSpikes(s) => s.rate_hz.get(),
            Stimulus::RegularSpikes(s) => s.frequency_hz.get(),
            Stimulus::SinusoidalPoissonSpikes(s) => s.maximum_rate_hz.get(),
            Stimulus::SensoryDrive(s) => s.max_rate_hz.get() * s.intensity.get(),
            _ => 0.0,
        };
        rate = rate.max(candidate);
    }
    rate
}

/// Estimates every run and the campaign.
pub fn estimate(
    runs: &[ExpandedRun],
    descriptor: &NetworkDescriptor,
    capabilities: &EngineCapabilities,
    model: &CostModel,
    calibration_factor: f64,
    campaign_spec_digest: &str,
) -> Estimate {
    let n = descriptor.neurons() as f64;
    let mut per_run = Vec::with_capacity(runs.len());
    let mut assumptions = vec![
        format!("cost model {} ({})", model.version, model.provenance),
        format!(
            "{} cores per run on node class `{}`, parallel efficiency {}",
            capabilities.cores_per_run, capabilities.node_class, model.parallel_efficiency
        ),
    ];
    if (calibration_factor - 1.0).abs() > 1e-9 {
        assumptions.push(format!(
            "scaled by {calibration_factor:.2}, the measured ratio of actual to estimated CPU time on this node class"
        ));
    }
    for run in runs {
        let spec = &run.spec;
        let init = &spec.initialise;
        let dt = init
            .dt_ms
            .as_ref()
            .map(|d| d.get())
            .unwrap_or(descriptor.dt_ms)
            .max(1e-6);
        let sim_ms = init.duration_ms.get() + init.development_ms.get();
        let steps = (sim_ms / dt).ceil().max(1.0) as u64;
        let depth_extra = init
            .fidelity
            .aarnn_depth
            .map(|d| d.saturating_sub(descriptor.aarnn_depth) as i32)
            .unwrap_or(0);
        // Repeated multiplication, not `powi`, whose rounding sequence is
        // left to the target (aarnn_rust's libm_model_path_tests scan).
        let depth_factor =
            (0..depth_extra).fold(1.0, |factor, _| factor * model.depth_multiplier_per_tier);

        // Recorded values per step.
        let mut recorded_per_step = 0.0;
        let mut result_bytes = 0.0;
        let rate = expected_rate(spec, model.assumed_rate_hz);
        let run_s = init.duration_ms.get() / 1000.0;
        for recording in spec.recordings.values() {
            match recording {
                Recording::Spikes(_) => {
                    // Spike sets are bounded by the network size.
                    let neurons = n.min(crate::limits::MAX_IDS as f64);
                    result_bytes += neurons * rate * run_s * model.bytes_per_spike;
                    recorded_per_step += neurons * 0.01;
                }
                Recording::Voltage(r) => {
                    let neurons = (r.max_neurons as f64).min(n);
                    let samples = init.duration_ms.get() / r.dt_ms.get().max(dt);
                    result_bytes += neurons * samples * model.bytes_per_trace_sample;
                    recorded_per_step += neurons * dt / r.dt_ms.get().max(dt);
                }
                Recording::SynapticCurrent(r) => {
                    let neurons = (r.max_neurons as f64).min(n);
                    let samples = init.duration_ms.get() / r.dt_ms.get().max(dt);
                    result_bytes += 3.0 * neurons * samples * model.bytes_per_trace_sample;
                    recorded_per_step += 3.0 * neurons * dt / r.dt_ms.get().max(dt);
                }
                Recording::Neuromodulators(r) => {
                    result_bytes += 4.0 * init.duration_ms.get() / r.dt_ms.get().max(dt) * 8.0;
                }
                Recording::PopulationRate(r) => {
                    result_bytes += init.duration_ms.get() / r.bin_ms.get() * 8.0;
                }
                Recording::RobotTelemetry(r) => {
                    let channels = if r.channels.is_empty() {
                        64.0
                    } else {
                        r.channels.len() as f64
                    };
                    result_bytes += channels * init.duration_ms.get() / r.dt_ms.get().max(dt) * 8.0;
                }
            }
        }

        let step_ns = (model.step_overhead_ns
            + model.ns_per_neuron_step * n
            + model.ns_per_neuron_squared_step * n * n
            + model.ns_per_synapse_step * descriptor.synapses as f64)
            * depth_factor
            + model.ns_per_recorded_value * recorded_per_step;
        let mut cpu_s = steps as f64 * step_ns / 1e9 * calibration_factor;
        let mut gpu_s = 0.0;
        if init.fidelity.numerical_profile == NumericalProfile::GpuWhereCertified
            && capabilities.gpu
        {
            gpu_s = cpu_s / model.gpu_speedup.max(1.0);
            cpu_s *= 0.2;
        }
        let cores = capabilities.cores_per_run.max(1) as f64;
        let mut wall_s = cpu_s / (cores * model.parallel_efficiency).max(1.0);
        let mut robot_s = 0.0;
        if let Some(embodiment) = &spec.embodiment {
            let episode_s = embodiment
                .duration_ms
                .as_ref()
                .map(|d| d.get())
                .unwrap_or(init.duration_ms.get())
                / 1000.0;
            let engine = embodiment.engine.as_str();
            let physics = model
                .physics_cpu_s_per_sim_s
                .get(engine)
                .copied()
                .unwrap_or(1.0);
            cpu_s += physics * episode_s;
            gpu_s += model
                .physics_gpu_s_per_sim_s
                .get(engine)
                .copied()
                .unwrap_or(0.0)
                * episode_s;
            let rtf = if embodiment.engine == EmbodimentEngine::RealHexapod {
                1.0
            } else {
                embodiment
                    .real_time_factor
                    .as_ref()
                    .map(|f| f.get())
                    .unwrap_or(0.0)
            };
            if rtf > 0.0 {
                // A real-time-bound episode cannot finish faster than
                // episode / factor.
                wall_s = wall_s.max(episode_s / rtf);
            }
            if embodiment.engine.is_physical() {
                robot_s = episode_s;
            }
        }
        let memory = model.run_overhead_bytes
            + model.bytes_per_neuron * n
            + model.bytes_per_neuron_squared * n * n
            + model.bytes_per_synapse * descriptor.synapses as f64
            + result_bytes;
        let quota = Quota {
            cpu_seconds: (cpu_s * model.quota_headroom).max(model.quota_floor_s),
            wall_seconds: (wall_s * model.quota_headroom).max(model.quota_floor_s),
        };
        per_run.push(RunCost {
            index: run.index,
            steps,
            cpu_seconds: cpu_s,
            gpu_seconds: gpu_s,
            wall_seconds: wall_s,
            memory_bytes: memory as u64,
            result_bytes: result_bytes as u64,
            real_robot_seconds: robot_s,
            quota,
        });
    }

    let parallel = capabilities.parallel_runs.max(1);
    let cpu: f64 = per_run.iter().map(|r| r.cpu_seconds).sum();
    let gpu: f64 = per_run.iter().map(|r| r.gpu_seconds).sum();
    let robot: f64 = per_run.iter().map(|r| r.real_robot_seconds).sum();
    // Longest-processing-time packing onto `parallel` lanes. Real-robot
    // runs share one robot, so they are serial.
    let mut lanes = vec![0.0f64; if robot > 0.0 { 1 } else { parallel as usize }];
    let mut walls: Vec<f64> = per_run.iter().map(|r| r.wall_seconds).collect();
    walls.sort_by(|a, b| b.total_cmp(a));
    for wall in walls {
        if let Some(lane) = lanes.iter_mut().min_by(|a, b| a.total_cmp(b)) {
            *lane += wall;
        }
    }
    let wall = lanes.into_iter().fold(0.0, f64::max);
    let memory_per_run = per_run.iter().map(|r| r.memory_bytes).max().unwrap_or(0);
    let lanes_used = (per_run.len() as u64).min(parallel as u64).max(1);
    let result_bytes: u64 = per_run.iter().map(|r| r.result_bytes).sum();
    let gb_hours: f64 = per_run
        .iter()
        .map(|r| r.memory_bytes as f64 / 1e9 * r.wall_seconds / 3600.0)
        .sum();
    let rates = &model.credits;
    let mut credits = cpu / 3600.0 * rates.per_cpu_hour
        + gpu / 3600.0 * rates.per_gpu_hour
        + gb_hours * rates.per_gb_hour
        + robot / 60.0 * rates.per_real_robot_minute;
    credits = credits.max(rates.minimum_per_run * per_run.len() as f64);
    let credits = (credits * 1e4).round() / 1e4;

    // The confirmation binds what the person agreed to: this spec, on this
    // network, priced by this cost-model version on this node class. The
    // estimate is a pure function of those plus the calibration factor,
    // which moves whenever any tenant's run finishes; binding the raw
    // calibrated numbers made confirmations fail on a busy server and let
    // the digest reveal other tenants' activity. Only a coarse calibration
    // band (a factor-of-two step) is bound, so a large repricing still
    // needs a new confirmation.
    let calibration_band = if calibration_factor.is_finite() && calibration_factor > 0.0 {
        libm::round(libm::log2(calibration_factor)) as i64
    } else {
        0
    };
    let digest = digest_value(&json!({
        "spec": campaign_spec_digest,
        "network": descriptor.digest,
        "network_id": descriptor.id,
        "model": model.version,
        "runs": per_run.len(),
        "node_class": capabilities.node_class,
        "gpu": capabilities.gpu,
        "cores_per_run": capabilities.cores_per_run,
        "calibration_band": calibration_band,
    }));
    Estimate {
        runs: per_run.len() as u32,
        cpu_seconds: cpu,
        gpu_seconds: gpu,
        wall_seconds: wall,
        memory_per_run_bytes: memory_per_run,
        peak_memory_bytes: memory_per_run.saturating_mul(lanes_used),
        result_bytes,
        real_robot_seconds: robot,
        credits,
        credit_unit: rates.unit.clone(),
        parallel_runs: parallel,
        node_class: capabilities.node_class.clone(),
        cost_model_version: model.version.clone(),
        calibration_factor,
        assumptions,
        per_run,
        spec_digest: campaign_spec_digest.to_string(),
        network_digest: descriptor.digest.clone(),
        digest,
    }
}

/// A short plain-English line for a person to confirm.
pub fn describe(estimate: &Estimate) -> String {
    fn duration(seconds: f64) -> String {
        if seconds < 90.0 {
            format!("{seconds:.0} s")
        } else if seconds < 5400.0 {
            format!("{:.0} min", seconds / 60.0)
        } else {
            format!("{:.1} h", seconds / 3600.0)
        }
    }
    let mut text = format!(
        "{} run{}, about {} of CPU time{}, about {} wall time with {} at once, up to {:.0} MB per run, {:.4} credits",
        estimate.runs,
        if estimate.runs == 1 { "" } else { "s" },
        duration(estimate.cpu_seconds),
        if estimate.gpu_seconds > 0.0 {
            format!(" and {} of GPU time", duration(estimate.gpu_seconds))
        } else {
            String::new()
        },
        duration(estimate.wall_seconds),
        estimate.parallel_runs.min(estimate.runs.max(1)),
        estimate.memory_per_run_bytes as f64 / 1e6,
        estimate.credits,
    );
    if estimate.real_robot_seconds > 0.0 {
        text.push_str(&format!(
            ", {} on the real robot",
            duration(estimate.real_robot_seconds)
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::campaign::expand;
    use std::collections::BTreeSet;

    pub(crate) fn caps() -> EngineCapabilities {
        EngineCapabilities {
            executor: "test".into(),
            stimuli: BTreeSet::new(),
            recordings: BTreeSet::new(),
            synaptic_manipulations: BTreeSet::new(),
            neuronal_manipulations: BTreeSet::new(),
            embodiment_engines: BTreeSet::new(),
            labels: true,
            gpu: false,
            parallel_runs: 4,
            cores_per_run: 4,
            node_class: "cpu".into(),
        }
    }

    fn celegans() -> NetworkDescriptor {
        NetworkDescriptor {
            id: "w".into(),
            name: "worm".into(),
            species: Some("celegans".into()),
            neuron_model: "aarnn".into(),
            aarnn_depth: 1,
            dt_ms: 1.0,
            sensory: 52,
            hidden_layers: vec![154],
            output: 96,
            synapses: 0,
            growth_enabled: true,
            labels: BTreeMap::new(),
            node_sets: BTreeMap::new(),
            digest: None,
        }
    }

    #[test]
    fn the_confirmation_digest_ignores_small_calibration_moves() {
        // Review finding 5: another tenant's finished run nudges the
        // calibration factor; a confirmation must survive that, and must
        // not reveal it, but a repricing of 2x or more needs a new one.
        let spec = crate::library::examples().remove(1).spec;
        let runs = expand(&spec, 64).unwrap();
        let model = CostModel::builtin();
        let at = |factor: f64| estimate(&runs, &celegans(), &caps(), &model, factor, "d");
        let base = at(1.0);
        for nudged in [0.8, 0.95, 1.05, 1.3] {
            let moved = at(nudged);
            assert_ne!(moved.cpu_seconds, base.cpu_seconds);
            assert_eq!(moved.digest, base.digest, "factor {nudged}");
        }
        assert_ne!(at(2.5).digest, base.digest);
        assert_ne!(at(0.3).digest, base.digest);
        // A different spec digest still changes it.
        assert_ne!(
            estimate(&runs, &celegans(), &caps(), &model, 1.0, "other").digest,
            base.digest
        );
    }

    #[test]
    fn matches_the_e0_measurement_it_was_fitted_to() {
        // 302 cells at 10 ms per step on 4 reference cores: 1,000 steps of
        // 1 ms should cost about 10 s of CPU (within a factor of two).
        let mut spec = crate::library::examples().remove(1).spec;
        spec.initialise.duration_ms = crate::scan::Scan::One(1000.0);
        spec.recordings.clear();
        spec.analyses.clear();
        if let Some(Stimulus::ConstantCurrent(s)) = spec.stimuli.get_mut("iv_steps") {
            s.amplitude_na = crate::scan::Scan::One(0.1);
        }
        let runs = expand(&spec, 8).unwrap();
        let estimate = estimate(&runs, &celegans(), &caps(), &CostModel::builtin(), 1.0, "d");
        assert_eq!(estimate.runs, 1);
        assert!(
            estimate.cpu_seconds > 5.0 && estimate.cpu_seconds < 20.0,
            "{}",
            estimate.cpu_seconds
        );
        let mb = estimate.memory_per_run_bytes as f64 / 1e6;
        assert!(mb > 40.0 && mb < 120.0, "{mb}");
        assert!(describe(&estimate).contains("1 run,"));
    }

    #[test]
    fn digest_changes_with_the_spec_and_calibration_scales() {
        let spec = crate::library::examples().remove(1).spec;
        let runs = expand(&spec, 8).unwrap();
        let a = estimate(&runs, &celegans(), &caps(), &CostModel::builtin(), 1.0, "a");
        let b = estimate(&runs, &celegans(), &caps(), &CostModel::builtin(), 1.0, "b");
        let c = estimate(&runs, &celegans(), &caps(), &CostModel::builtin(), 2.0, "a");
        assert_ne!(a.digest, b.digest);
        assert!((c.cpu_seconds / a.cpu_seconds - 2.0).abs() < 1e-9);
        let calibration = Calibration::default();
        calibration.record("alice", "cpu", 10.0, 20.0);
        // One run moves the factor by at most the step bound.
        assert!((calibration.factor("alice", "cpu") - 1.2).abs() < 1e-9);
        assert_eq!(calibration.factor("alice", "gpu"), 1.0);
    }

    /// Re-review N1: one tenant's runs cannot move another tenant's
    /// estimates; the shared starting factor follows several tenants'
    /// evidence (median), and every move is bounded.
    #[test]
    fn calibration_is_per_tenant_and_robust_to_one_tenant() {
        let calibration = Calibration::default();
        // One run moves a factor by at most the step bound, however wild.
        calibration.record("pricey", "cpu", 1.0, 1000.0);
        assert!((calibration.factor("pricey", "cpu") - CALIBRATION_MAX_STEP).abs() < 1e-9);
        // A tenant with absurdly cheap runs only moves its own factor.
        calibration.record("cheap", "cpu", 100.0, 0.0);
        let after_one = calibration.factor("cheap", "cpu");
        assert!(
            (1.0 / CALIBRATION_MAX_STEP..1.0).contains(&after_one),
            "{after_one}"
        );
        for _ in 0..50 {
            calibration.record("cheap", "cpu", 100.0, 0.0);
        }
        assert!(calibration.factor("cheap", "cpu") < 0.05);
        assert_eq!(calibration.factor("bob", "cpu"), 1.0, "bob is untouched");
        assert!(
            calibration.snapshot().is_empty(),
            "two tenants move nothing shared"
        );
        // Three tenants whose runs take twice the estimate move the shared
        // factor; the cheap outlier does not drag the median down.
        for _ in 0..20 {
            for tenant in ["a", "b", "c"] {
                calibration.record(tenant, "cpu", 10.0, 20.0);
            }
        }
        let shared = calibration.snapshot()["cpu"].0;
        assert!(shared > 1.5, "{shared}");
        // Tenants without runs of their own start from the shared factor.
        assert!((calibration.factor("new", "cpu") - shared).abs() < 1e-9);
        assert!((calibration.factor("bob", "cpu") - shared).abs() < 1e-9);
        assert!(calibration.factor("cheap", "cpu") < 0.05);
    }
}
