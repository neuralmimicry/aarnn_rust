// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The first AMES experiment (spec section 8).
//!
//! One AARNN neuron with several dendritic branches, excitatory and
//! inhibitory inputs, propagation delays and adaptation, implemented four
//! ways and driven by identical stimuli (training split for the search,
//! held-out split for every verdict):
//!
//! - (a) the fully digital AARNN implementation at the engine's production
//!   step (1 ms, 0.5 ms Izhikevich sub-steps);
//! - (b) an all-analogue FPAA membrane + dendritic circuit (real time);
//! - (c) a hybrid: FPAA membranes and soma, FPGA synaptic traces, NMDA
//!   gating, active dendrite and threshold adaptation;
//! - (d) reduced circuits found by the optimisation engine, one constrained
//!   to biological fidelity and one to functional equivalence, seeded with
//!   (b), (c) and the GNAT simplification candidates.
//!
//! Ground truth is the reference model at 0.05 ms. Hardware results are
//! SIMULATED (AN231E04 resource and switched-capacitor model); the report
//! says so in every place a number appears.

use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::biological_reference::{
    BiologicalReference, CanonicalOptions, NeuronSelector, canonical, from_network_json,
};
use crate::circuit_generator::{
    GateMode, GeneratorOptions, Genome, Placement, SomaMode, SynapseMode, branch_sizes, generate,
};
use crate::circuit_ir::Circuit;
use crate::circuit_simulator::{CircuitSimConfig, simulate as circuit_sim};
use crate::electrophysiology_model::{SimConfig, Trace, simulate as ref_sim};
use crate::error::{AmesError, Result};
use crate::fidelity_evaluator::{AcceptanceThresholds, EvalContext, FidelityReport, evaluate};
use crate::fpaa_resource_model::{An231e04, DeviceModel, Fact, FpaaDevice};
use crate::gnat_analysis::{self, CandidateVerdict, GnatAnalysis, GnatConfig};
use crate::hardware_compiler::{An231e04Backend, HardwareBackend, SupportLevel};
use crate::morphology_extractor::ProceduralLayout;
use crate::optimisation_engine::{
    self, ConstraintMode, Evaluation, Evaluator, GenerationStats, Individual, NoSurrogate,
    OptimiserConfig,
};
use crate::phenotype_registry::{
    FidelitySummary, HardwareContext, OperatingConditions, PhenotypeRecord, Provenance,
    REGISTRY_SCHEMA, ReferenceSummary, Registry, git_commit,
};
use crate::resource_estimator::{
    EnergyModel, Extrapolation, MultiplexAnalysis, MultiplexAssumptions, ResourceEstimate,
    estimate, extrapolate, instances_per_chip, multiplex_analysis,
};
use crate::stimulus::{Split, Suite, SuiteSize, build_suite};
use crate::util::{self, CancelToken};

pub const REPORT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperimentConfig {
    pub size: SuiteSize,
    pub seed: u64,
    pub population: usize,
    pub generations: u32,
    pub threads: usize,
    /// Chips available to one structure (4 = one Pi.Ka board).
    pub max_chips: u32,
    pub robustness_seeds: u32,
    pub out_dir: PathBuf,
    pub registry: Option<PathBuf>,
    pub network: Option<PathBuf>,
    pub neuron: Option<String>,
    pub functional_search: bool,
    /// Also search under the biological constraint with this (large) chip
    /// budget: how many chips does a faithful implementation need?
    pub unbounded_chips: Option<u32>,
    pub command: Vec<String>,
    /// Use the AN231E04 as measured on the Pi.Ka (`An231e04::pika_measured`)
    /// instead of the datasheet figures, for every variant, search and
    /// verdict.
    #[serde(default)]
    pub pika_measured_device: bool,
}

impl ExperimentConfig {
    pub fn small(out_dir: PathBuf) -> Self {
        Self {
            size: SuiteSize::Small,
            seed: 1,
            population: 8,
            generations: 2,
            threads: 0,
            max_chips: 4,
            robustness_seeds: 2,
            out_dir,
            registry: None,
            network: None,
            neuron: None,
            functional_search: true,
            unbounded_chips: None,
            command: Vec::new(),
            pika_measured_device: false,
        }
    }

    /// The device every variant is generated, simulated and costed on.
    pub fn device(&self) -> An231e04 {
        if self.pika_measured_device {
            An231e04::pika_measured()
        } else {
            An231e04::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Robustness {
    pub seeds: Vec<u64>,
    pub min_coincidence: f64,
    pub max_bio_mismatch: f64,
    pub biological_passes: u32,
    pub functional_passes: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VariantResult {
    pub key: String,
    pub label: String,
    pub simulated_hardware: bool,
    pub heldout: FidelityReport,
    pub train_bio_mismatch: Option<f64>,
    /// Same structure as an ideal continuous-time circuit (structural error
    /// only), held-out.
    pub ideal_structure: Option<FidelityReport>,
    pub resources: Option<ResourceEstimate>,
    pub energy_j_per_bio_s: f64,
    pub energy_basis: String,
    pub robustness: Option<Robustness>,
    pub genome: Option<Genome>,
    pub census: Option<std::collections::BTreeMap<String, usize>>,
    pub compiler_support: Option<SupportLevel>,
    pub manual_steps: usize,
    pub multiplex: Vec<MultiplexAnalysis>,
    pub phenotype_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapacityAnswer {
    pub device: String,
    pub reference_compartments: usize,
    /// Cheapest held-out biologically faithful implementation, if any.
    pub faithful: Option<CapacityLine>,
    /// Cheapest held-out functionally equivalent implementation, if any.
    pub functional: Option<CapacityLine>,
    /// Passing implementations that violate the partition's I/O or the
    /// chip budget (upper bounds, not capacity).
    pub faithful_unpartitioned: Option<CapacityLine>,
    pub functional_unpartitioned: Option<CapacityLine>,
    pub statement: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapacityLine {
    pub variant: String,
    pub chips_per_neuron: u32,
    pub neurons_per_chip: f64,
    pub compartments_per_chip: f64,
    pub energy_j_per_bio_s: f64,
    pub real_time_power_w: f64,
    pub spike_time_mae_ms: f64,
    pub coincidence: f64,
    pub comparator_period_bio_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchSummary {
    pub selection: String,
    pub constraint: ConstraintMode,
    pub history: Vec<GenerationStats>,
    pub evaluations: u64,
    pub archive: Vec<Individual>,
    pub selected: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperimentReport {
    pub schema: u32,
    pub hardware_status: String,
    pub reference: BiologicalReference,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub train_stimuli: Vec<String>,
    pub heldout_stimuli: Vec<String>,
    pub thresholds: AcceptanceThresholds,
    pub device_facts: Vec<Fact>,
    pub energy_model: EnergyModel,
    pub variants: Vec<VariantResult>,
    pub searches: Vec<SearchSummary>,
    pub gnat: Option<GnatAnalysis>,
    pub gnat_verdicts: Vec<CandidateVerdict>,
    pub capacity: CapacityAnswer,
    pub extrapolation: Vec<Extrapolation>,
    pub config: ExperimentConfig,
    pub elapsed_s: f64,
}

/// Optimiser evaluator: generate, place, simulate (switched-capacitor,
/// one fixed device instance), score on the training split.
pub struct CircuitEvaluator<'a> {
    pub reference: &'a BiologicalReference,
    pub train: &'a Suite,
    pub train_ref: &'a [Trace],
    pub device: &'a An231e04,
    pub energy: &'a EnergyModel,
    pub opts: &'a GeneratorOptions,
    pub mismatch_seed: u64,
    pub thresholds: &'a AcceptanceThresholds,
    pub max_chips: u32,
}

impl CircuitEvaluator<'_> {
    pub fn circuit(&self, g: &Genome) -> Result<Circuit> {
        generate(
            self.reference,
            g,
            self.opts,
            Some(self.device.model()),
            "candidate",
        )
    }
}

fn hardware_violation(est: &ResourceEstimate, max_chips: u32, saturation: f64) -> f64 {
    let mut v = 0.0;
    if est.chips > max_chips {
        v += f64::from(est.chips - max_chips) / f64::from(max_chips.max(1));
    }
    v += 0.25
        * est
            .per_chip
            .iter()
            .map(|c| c.violations.len())
            .sum::<usize>() as f64;
    if est.fpga_fraction > 1.0 {
        v += est.fpga_fraction - 1.0;
    }
    if saturation > 0.01 {
        v += (saturation - 0.01) * 10.0;
    }
    v
}

fn latency_ms(rep: &FidelityReport, est: &ResourceEstimate) -> f64 {
    rep.metrics.spike_time_mae_ms
        + 0.5 * est.timing.comparator_period_bio_ms
        + 0.5 * est.timing.event_resolution_bio_ms
}

impl Evaluator for CircuitEvaluator<'_> {
    fn evaluate(&self, g: &Genome) -> Result<Evaluation> {
        let c = self.circuit(g)?;
        let est = estimate(&c, self.device, self.energy, self.max_chips);
        let cfg =
            CircuitSimConfig::switched_capacitor(self.device.model().clone(), self.mismatch_seed);
        let traces: Vec<Trace> = self
            .train
            .stimuli
            .iter()
            .map(|s| circuit_sim(&c, &self.reference.spec, s, &cfg))
            .collect::<Result<_>>()?;
        let rep = evaluate(
            self.train,
            self.train_ref,
            &traces,
            &EvalContext::of(&self.reference.spec),
            self.thresholds,
        )?;
        let hv = hardware_violation(&est, self.max_chips, rep.metrics.saturation_fraction);
        Ok(Evaluation {
            objectives: [
                rep.bio_mismatch,
                est.energy_j_per_bio_s,
                est.device_equivalents + est.fpga_fraction,
                latency_ms(&rep, &est),
                est.cost_usd,
            ],
            hardware_violation: hv,
            bio_mismatch: rep.bio_mismatch,
            functional_mismatch: rep.functional_mismatch,
            chips: est.chips,
            notes: est.violations.iter().take(4).cloned().collect(),
        })
    }
}

fn traces_ref(r: &BiologicalReference, s: &Suite, cfg: &SimConfig) -> Result<Vec<Trace>> {
    s.stimuli
        .iter()
        .map(|st| ref_sim(&r.spec, st, cfg))
        .collect()
}

fn traces_circuit(
    c: &Circuit,
    r: &BiologicalReference,
    s: &Suite,
    cfg: &CircuitSimConfig,
) -> Result<Vec<Trace>> {
    s.stimuli
        .iter()
        .map(|st| circuit_sim(c, &r.spec, st, cfg))
        .collect()
}

/// A hand-written reduced starting point (not a result): minimum tier,
/// merged excitatory trace, linearised gate, adaptive LIF, digital slow
/// state, 100x acceleration.
pub fn reduced_seed(spec: &crate::biological_reference::NeuronSpec) -> Genome {
    Genome {
        comps_per_branch: vec![1; branch_sizes(spec).len()],
        share_branches: true,
        synapse_mode: SynapseMode::MergedExcitatory,
        nmda_gate: GateMode::Ungated,
        active_dendrite: Placement::Omit,
        adaptive_threshold: Placement::Digital,
        traces: Placement::Analogue,
        soma: SomaMode::AdaptiveLif,
        log10_time_scale: -2.0,
        membrane_mv_per_volt: 50.0,
        tau_corr: 1.0,
        coupling_corr: 1.0,
        syn_gain_corr: 1.0,
        lif_threshold_mv: -58.0,
        event_path_fpga: true,
        driving_force: false,
        autonull: true,
        membrane_offset_mv: -30.0,
        signal_headroom: 1.0,
        log2_oversampling: 1.0,
    }
}

struct Ctx<'a> {
    reference: &'a BiologicalReference,
    train: &'a Suite,
    heldout: &'a Suite,
    heldout_ref: &'a [Trace],
    device: &'a An231e04,
    energy: &'a EnergyModel,
    opts: &'a GeneratorOptions,
    th: &'a AcceptanceThresholds,
    cfg: &'a ExperimentConfig,
    registry: Option<&'a Registry>,
}

#[allow(clippy::too_many_arguments)]
fn circuit_variant(
    ctx: &Ctx,
    key: &str,
    label: &str,
    g: &Genome,
    train_bio: Option<f64>,
    origin: &str,
    chips_budget: u32,
) -> Result<VariantResult> {
    let r = ctx.reference;
    let c = generate(r, g, ctx.opts, Some(ctx.device.model()), key)?;
    // Fixed designs (b, c) have no board budget: feasibility then means
    // every chip's resources, I/O cells and clocks fit.
    let est = estimate(&c, ctx.device, ctx.energy, chips_budget);
    let base_seed = util::mix(ctx.cfg.seed, 0xDE71CE);
    let sc = CircuitSimConfig::switched_capacitor(ctx.device.model().clone(), base_seed);
    let traces = traces_circuit(&c, r, ctx.heldout, &sc)?;
    let ectx = EvalContext::of(&r.spec);
    let heldout = evaluate(ctx.heldout, ctx.heldout_ref, &traces, &ectx, ctx.th)?;
    let ideal_c = generate(r, g, ctx.opts, None, key)?;
    let ideal_t = traces_circuit(&ideal_c, r, ctx.heldout, &CircuitSimConfig::ideal())?;
    let ideal = evaluate(ctx.heldout, ctx.heldout_ref, &ideal_t, &ectx, ctx.th)?;
    let mut seeds = vec![base_seed];
    let mut min_g = heldout.metrics.coincidence_min;
    let mut max_b = heldout.bio_mismatch;
    let (mut bp, mut fp) = (
        u32::from(heldout.biological.pass),
        u32::from(heldout.functional.pass),
    );
    for k in 1..ctx.cfg.robustness_seeds {
        let s = util::mix(base_seed, u64::from(k));
        seeds.push(s);
        let cfg = CircuitSimConfig::switched_capacitor(ctx.device.model().clone(), s);
        let t = traces_circuit(&c, r, ctx.heldout, &cfg)?;
        let rep = evaluate(ctx.heldout, ctx.heldout_ref, &t, &ectx, ctx.th)?;
        min_g = min_g.min(rep.metrics.coincidence_min);
        max_b = max_b.max(rep.bio_mismatch);
        bp += u32::from(rep.biological.pass);
        fp += u32::from(rep.functional.pass);
    }
    let compiled = An231e04Backend::default().compile(&c, &est)?;
    let multiplex = multiplex_analysis(
        &c,
        &est,
        ctx.device.model(),
        &MultiplexAssumptions::default(),
    );
    let phenotype_id = match ctx.registry {
        Some(reg) => Some(reg.register(PhenotypeRecord {
            schema: REGISTRY_SCHEMA,
            name: format!("{}/{}", r.name, key),
            version: 0,
            biological_reference: ReferenceSummary {
                id: r.id.clone(),
                name: r.name.clone(),
                source_kind: r.source.kind.clone(),
                file_sha256: r.source.file_sha256.clone(),
            },
            circuit_hash: util::content_hash(&c)?,
            circuit: c.clone(),
            hardware: HardwareContext {
                device: ctx.device.model().name.clone(),
                revision: "SIMULATED: AMES AN231E04 resource/switched-capacitor model (Okika DS rev 2.1 figures)".into(),
                backend: "simulated".into(),
                simulated: true,
            },
            operating_conditions: OperatingConditions {
                time_scale: c.time_scale,
                clocks_hz: c.clocks.iter().map(|k| k.f_hw_hz).collect(),
                supply_v: ctx.device.model().supply_v,
                temperature_c: 25.0,
                autonull: sc.autonull,
                mismatch_seeds: seeds.clone(),
            },
            calibration: None,
            resources: est.clone(),
            fidelity: FidelitySummary {
                biological: heldout.biological.clone(),
                functional: heldout.functional.clone(),
                heldout_metrics: heldout.metrics.clone(),
                thresholds: ctx.th.clone(),
                train_suite_hash: ctx.train.hash.clone(),
                heldout_suite_hash: ctx.heldout.hash.clone(),
                robustness_min_coincidence: Some(min_g),
            },
            provenance: Provenance {
                ames_version: env!("CARGO_PKG_VERSION").into(),
                git_commit: git_commit(),
                seed: ctx.cfg.seed,
                command: ctx.cfg.command.clone(),
                origin: origin.into(),
                parent: None,
            },
        })?),
        None => None,
    };
    Ok(VariantResult {
        key: key.into(),
        label: label.into(),
        simulated_hardware: true,
        train_bio_mismatch: train_bio,
        energy_j_per_bio_s: est.energy_j_per_bio_s,
        energy_basis: "SIMULATED: AN231E04 power fit (DS21 s1.5.12) x active op-amps x time scale; FPGA terms ASSUMED".into(),
        heldout,
        ideal_structure: Some(ideal),
        census: Some(c.census()),
        resources: Some(est),
        robustness: Some(Robustness {
            seeds,
            min_coincidence: min_g,
            max_bio_mismatch: max_b,
            biological_passes: bp,
            functional_passes: fp,
        }),
        genome: Some(g.clone()),
        compiler_support: Some(compiled.support),
        manual_steps: compiled.manual_steps.len(),
        multiplex,
        phenotype_id,
    })
}

fn select(archive: &[Individual], pass: impl Fn(&Evaluation) -> bool) -> Option<&Individual> {
    archive
        .iter()
        .filter(|i| {
            i.eval
                .as_ref()
                .is_some_and(|e| e.hardware_violation <= 0.0 && pass(e))
        })
        .min_by(|a, b| {
            let (x, y) = (a.objectives(), b.objectives());
            (x[4], x[1], x[0], &a.key)
                .partial_cmp(&(y[4], y[1], y[0], &b.key))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

fn capacity_line(v: &VariantResult, n_comp: usize, model: &DeviceModel) -> Option<CapacityLine> {
    let est = v.resources.as_ref()?;
    // Reference compartments the validated circuit stands for (+ soma).
    let represented = n_comp as f64 + 1.0;
    let (neurons, comps) = if est.chips == 1 {
        let inst = f64::from(instances_per_chip(est, model).unwrap_or(1).max(1));
        (inst, represented * inst)
    } else {
        let c = f64::from(est.chips.max(1));
        (1.0 / c, represented / c)
    };
    Some(CapacityLine {
        variant: v.key.clone(),
        chips_per_neuron: est.chips,
        neurons_per_chip: neurons,
        compartments_per_chip: comps,
        energy_j_per_bio_s: v.energy_j_per_bio_s,
        real_time_power_w: est.fpaa_power_w,
        spike_time_mae_ms: v.heldout.metrics.spike_time_mae_ms,
        coincidence: v.heldout.metrics.coincidence,
        comparator_period_bio_ms: est.timing.comparator_period_bio_ms,
    })
}

/// Run the first experiment end to end.
pub fn run(
    cfg: &ExperimentConfig,
    cancel: &CancelToken,
    mut log: impl FnMut(&str),
) -> Result<ExperimentReport> {
    let t_start = Instant::now();
    std::fs::create_dir_all(&cfg.out_dir).map_err(|e| AmesError::io(&cfg.out_dir, e))?;
    let reference = match &cfg.network {
        None => canonical(&CanonicalOptions::default())?,
        Some(p) => {
            let raw = std::fs::read(p).map_err(|e| AmesError::io(p, e))?;
            let net: serde_json::Value =
                serde_json::from_slice(&raw).map_err(|e| AmesError::json("network", e))?;
            let n = &net["net"];
            let layout = ProceduralLayout {
                basal_branches: 2,
                apical_branches: 2,
                compartments_per_branch: 3,
                basal_trunk_scale: n["aarnn_basal_trunk_scale"].as_f64().unwrap_or(0.75),
                apical_trunk_scale: n["aarnn_apical_trunk_scale"].as_f64().unwrap_or(1.35),
            };
            let sel = match &cfg.neuron {
                Some(id) => NeuronSelector::Id(id.clone()),
                None => NeuronSelector::FirstHidden,
            };
            from_network_json(&raw, &sel, &layout)?
        }
    };
    log(&format!(
        "reference {} ({} compartments, {} synapses)",
        reference.id,
        reference.spec.compartments.len(),
        reference.spec.synapses.len()
    ));
    let th = AcceptanceThresholds::default();
    let train = build_suite(&reference.spec, Split::Train, cfg.size, cfg.seed)?;
    let heldout = build_suite(&reference.spec, Split::HeldOut, cfg.size, cfg.seed)?;
    let fine = SimConfig::reference();
    let train_ref = traces_ref(&reference, &train, &fine)?;
    let heldout_ref = traces_ref(&reference, &heldout, &fine)?;
    let device = cfg.device();
    let energy = EnergyModel::default();
    let opts = GeneratorOptions::default();
    let registry = match &cfg.registry {
        Some(p) => Some(Registry::open(p)?),
        None => None,
    };
    let ctx = Ctx {
        reference: &reference,
        train: &train,
        heldout: &heldout,
        heldout_ref: &heldout_ref,
        device: &device,
        energy: &energy,
        opts: &opts,
        th: &th,
        cfg,
        registry: registry.as_ref(),
    };
    let ectx = EvalContext::of(&reference.spec);
    let mut variants = Vec::new();

    // (a) digital AARNN at the production step.
    let prod = SimConfig::aarnn_production();
    let t0 = Instant::now();
    let a_traces = traces_ref(&reference, &heldout, &prod)?;
    let wall = t0.elapsed().as_secs_f64();
    let bio_s: f64 = heldout.stimuli.iter().map(|s| s.duration_ms).sum::<f64>() / 1000.0;
    let a_rep = evaluate(&heldout, &heldout_ref, &a_traces, &ectx, &th)?;
    variants.push(VariantResult {
        key: "a".into(),
        label: "digital AARNN (engine step 1 ms)".into(),
        simulated_hardware: false,
        heldout: a_rep,
        train_bio_mismatch: None,
        ideal_structure: None,
        resources: None,
        energy_j_per_bio_s: wall / bio_s * energy.cpu_core_w,
        energy_basis: format!(
            "measured: {:.4} s CPU wall time per biological second on this host x ASSUMED {} W per core",
            wall / bio_s,
            energy.cpu_core_w
        ),
        robustness: None,
        genome: None,
        census: None,
        compiler_support: None,
        manual_steps: 0,
        multiplex: Vec::new(),
        phenotype_id: None,
    });
    log("variant a done");
    if cancel.is_cancelled() {
        return Err(AmesError::Cancelled);
    }

    // GNAT analysis on the training responses, then AMES verification on
    // the held-out split.
    let gcfg = GnatConfig {
        seed: cfg.seed,
        ..GnatConfig::default()
    };
    let (gnat, gnat_verdicts) = match gnat_analysis::analyse(&reference, &train_ref, &gcfg) {
        Ok(g) => {
            let v = gnat_analysis::verify(&reference, &g, &heldout, &heldout_ref, &th, &device)?;
            (Some(g), v)
        }
        Err(e) => {
            log(&format!("GNAT analysis skipped: {e}"));
            (None, Vec::new())
        }
    };
    log(&format!(
        "GNAT: {} candidates verified",
        gnat_verdicts.len()
    ));

    // (b) and (c).
    let gb = Genome::all_analogue(&reference.spec);
    let gc = Genome::hybrid(&reference.spec);
    variants.push(circuit_variant(
        &ctx,
        "b",
        "FPAA membrane + dendritic circuit (all analogue, real time)",
        &gb,
        None,
        "first-experiment variant b",
        u32::MAX,
    )?);
    log("variant b done");
    variants.push(circuit_variant(
        &ctx,
        "c",
        "hybrid FPAA/FPGA (analogue membranes, digital synapses and slow state)",
        &gc,
        None,
        "first-experiment variant c",
        u32::MAX,
    )?);
    log("variant c done");
    if cancel.is_cancelled() {
        return Err(AmesError::Cancelled);
    }

    // (d) optimisation: seeds b, c, a hand-written reduced start and GNAT
    // candidates applied to b and c.
    let mut seeds = vec![gb.clone(), gc.clone(), reduced_seed(&reference.spec)];
    if let Some(g) = &gnat {
        for cand in &g.candidates {
            for base in [&gb, &gc] {
                let mut s = base.clone();
                s.comps_per_branch = cand.comps_per_branch.clone();
                s.share_branches = cand.share_branches;
                seeds.push(s);
            }
        }
    }
    seeds.truncate(cfg.population);
    let max_b = branch_sizes(&reference.spec);
    let mut searches = Vec::new();
    let mut modes: Vec<(ConstraintMode, String, u32)> =
        vec![(ConstraintMode::Biological, "bio".into(), cfg.max_chips)];
    if cfg.functional_search {
        modes.push((ConstraintMode::Functional, "func".into(), cfg.max_chips));
    }
    if let Some(n) = cfg.unbounded_chips {
        modes.push((ConstraintMode::Biological, format!("bio-{n}chips"), n));
    }
    for (mode, tag, chips) in modes {
        let tag = tag.as_str();
        let evaluator = CircuitEvaluator {
            reference: &reference,
            train: &train,
            train_ref: &train_ref,
            device: &device,
            energy: &energy,
            opts: &opts,
            mismatch_seed: util::mix(cfg.seed, 0x0B71),
            thresholds: &th,
            max_chips: chips,
        };
        let mut oc = OptimiserConfig::new(cfg.population, cfg.generations, cfg.seed);
        oc.threads = cfg.threads;
        oc.constraint = mode;
        oc.checkpoint_dir = Some(cfg.out_dir.join(format!("search-{tag}")));
        // The estimator revision is part of the identity: a checkpoint
        // scored by an older partitioner must not be resumed.
        let mut context = format!(
            "{}:{}:{}:estimator-{}",
            reference.id,
            train.hash,
            chips,
            crate::resource_estimator::ESTIMATOR_REVISION
        );
        // A datasheet search's checkpoint must not be resumed on the measured
        // device (and vice versa).
        if cfg.pika_measured_device {
            context.push_str(":pika-measured");
        }
        let res = optimisation_engine::run(
            &oc,
            &context,
            &seeds,
            &max_b,
            &evaluator,
            &mut NoSurrogate,
            cancel,
            |s| {
                log(&format!(
                    "search {tag} gen {} feasible {} best bio {:.3} best func {:.3} evals {}",
                    s.generation,
                    s.feasible,
                    s.best_bio_mismatch,
                    s.best_functional_mismatch,
                    s.evaluations
                ))
            },
        )?;
        let pass = |e: &Evaluation| match mode {
            ConstraintMode::Biological => e.bio_mismatch <= 1.0,
            ConstraintMode::Functional => e.functional_mismatch <= 1.0,
            ConstraintMode::HardwareOnly => true,
        };
        let mismatch_of = |i: &Individual| {
            i.eval
                .as_ref()
                .map(|e| match mode {
                    ConstraintMode::Functional => e.functional_mismatch,
                    _ => e.bio_mismatch,
                })
                .unwrap_or(f64::MAX)
        };
        let hv = |i: &Individual| {
            i.eval
                .as_ref()
                .map(|e| e.hardware_violation)
                .unwrap_or(f64::MAX)
        };
        let (chosen, selection) = match select(&res.archive, pass) {
            Some(i) => (
                Some(i.clone()),
                "cheapest archive point that met the acceptance constraint on training and fits the hardware budget".to_string(),
            ),
            None => {
                // Nothing met the constraint: report the closest point and
                // say so (least hardware violation, then least mismatch).
                let best = res
                    .archive
                    .iter()
                    .min_by(|a, b| {
                        hv(a)
                            .total_cmp(&hv(b))
                            .then(mismatch_of(a).total_cmp(&mismatch_of(b)))
                            .then(a.key.cmp(&b.key))
                    })
                    .cloned();
                (
                    best,
                    "NO archive point met the acceptance constraint within the hardware budget; reported the least-violating point".to_string(),
                )
            }
        };
        let key = format!("d-{tag}");
        if let Some(ind) = &chosen {
            let label = format!(
                "circuit optimised under the {} constraint, {chips}-chip budget",
                match mode {
                    ConstraintMode::Functional => "functional-equivalence",
                    _ => "biological-fidelity",
                }
            );
            variants.push(circuit_variant(
                &ctx,
                &key,
                &label,
                &ind.genome,
                ind.eval.as_ref().map(|e| e.bio_mismatch),
                &format!("optimisation-engine NSGA-II {tag} seed {}", cfg.seed),
                chips,
            )?);
        }
        searches.push(SearchSummary {
            selection,
            constraint: mode,
            history: res.history,
            evaluations: res.evaluations,
            archive: res.archive,
            selected: chosen.map(|i| i.key),
        });
        log(&format!("variant {key} done"));
    }

    // Capacity: cheapest held-out passing implementation per class.
    let n_comp = reference.spec.compartments.len();
    let cheapest = |f: &dyn Fn(&VariantResult) -> bool| {
        variants
            .iter()
            .filter(|v| v.resources.is_some() && f(v))
            .min_by(|a, b| {
                let ka = a
                    .resources
                    .as_ref()
                    .map(|e| (e.chips, e.energy_j_per_bio_s));
                let kb = b
                    .resources
                    .as_ref()
                    .map(|e| (e.chips, e.energy_j_per_bio_s));
                ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
            })
            .and_then(|v| capacity_line(v, n_comp, device.model()))
    };
    // Capacity counts only implementations that fit the hardware budget
    // (resources, I/O cells, clocks) AND passed the class's held-out
    // verdict. Passing implementations that do not fit are reported
    // separately as an upper bound that ignores the partition's I/O limits.
    let fits = |v: &VariantResult| v.resources.as_ref().is_some_and(|e| e.feasible);
    let faithful = cheapest(&|v: &VariantResult| v.heldout.biological.pass && fits(v));
    let functional = cheapest(&|v: &VariantResult| v.heldout.functional.pass && fits(v));
    let faithful_unpartitioned =
        cheapest(&|v: &VariantResult| v.heldout.biological.pass && !fits(v));
    let functional_unpartitioned =
        cheapest(&|v: &VariantResult| v.heldout.functional.pass && !fits(v));
    let mut statement = vec![
        "All AN231E04 numbers are SIMULATED (resource model + switched-capacitor simulator); no FPAA was programmed or measured.".to_string(),
    ];
    let describe = |l: &CapacityLine| {
        format!(
            "variant {} needs {} chip(s) per neuron = {:.3} neurons and {:.2} reference compartments per AN231E04, {:.3e} J per biological second ({:.2} W real time), held-out spike-time error {:.2} ms, Gamma {:.2}",
            l.variant,
            l.chips_per_neuron,
            l.neurons_per_chip,
            l.compartments_per_chip,
            l.energy_j_per_bio_s,
            l.real_time_power_w,
            l.spike_time_mae_ms,
            l.coincidence
        )
    };
    statement.push(match &faithful {
        Some(l) => format!("Biologically faithful and hardware-feasible: {}.", describe(l)),
        None => "No hardware-feasible implementation passed the biological-fidelity verdict on held-out stimuli: the verified biologically faithful capacity of one AN231E04 for this neuron is zero at these thresholds.".into(),
    });
    if let Some(l) = &faithful_unpartitioned {
        statement.push(format!(
            "Biologically faithful but NOT feasible as partitioned (I/O or budget violations), upper bound only: {}.",
            describe(l)
        ));
    }
    statement.push(match &functional {
        Some(l) => format!(
            "Functionally equivalent (input/output spikes only, NOT biological mimicry) and hardware-feasible: {}.",
            describe(l)
        ),
        None => "No hardware-feasible implementation passed the functional-equivalence verdict on held-out stimuli.".into(),
    });
    if let Some(l) = &functional_unpartitioned {
        statement.push(format!(
            "Functionally equivalent but NOT feasible as partitioned (I/O or budget violations), upper bound only: {}.",
            describe(l)
        ));
    }
    let mut extrapolation = Vec::new();
    for (class, line) in [
        ("biological-fidelity", &faithful),
        ("functional-equivalence", &functional),
        (
            "biological-fidelity, upper bound ignoring I/O feasibility",
            &faithful_unpartitioned,
        ),
        (
            "functional-equivalence, upper bound ignoring I/O feasibility",
            &functional_unpartitioned,
        ),
    ] {
        if let Some(l) = line {
            let per_dev_power = l.real_time_power_w / f64::from(l.chips_per_neuron.max(1));
            extrapolation.push(extrapolate(
                class,
                1.0e11,
                l.neurons_per_chip,
                per_dev_power,
                l.energy_j_per_bio_s,
                device.model().unit_cost_usd,
            ));
        }
    }
    let report = ExperimentReport {
        schema: REPORT_SCHEMA,
        hardware_status: "SIMULATED".into(),
        train_suite_hash: train.hash.clone(),
        heldout_suite_hash: heldout.hash.clone(),
        train_stimuli: train.stimuli.iter().map(|s| s.id.clone()).collect(),
        heldout_stimuli: heldout.stimuli.iter().map(|s| s.id.clone()).collect(),
        thresholds: th.clone(),
        device_facts: device.facts(),
        energy_model: energy.clone(),
        variants,
        searches,
        gnat,
        gnat_verdicts,
        capacity: CapacityAnswer {
            device: device.model().name.clone(),
            reference_compartments: n_comp,
            faithful,
            functional,
            faithful_unpartitioned,
            functional_unpartitioned,
            statement,
        },
        extrapolation,
        reference,
        config: cfg.clone(),
        elapsed_s: t_start.elapsed().as_secs_f64(),
    };
    util::write_json(&cfg.out_dir.join("report.json"), &report)?;
    std::fs::write(cfg.out_dir.join("summary.md"), summary_markdown(&report))
        .map_err(|e| AmesError::io(cfg.out_dir.join("summary.md"), e))?;
    Ok(report)
}

fn f(x: f64) -> String {
    if !x.is_finite() {
        "inf".into()
    } else if x != 0.0 && (x.abs() < 1e-3 || x.abs() >= 1e4) {
        format!("{x:.2e}")
    } else {
        format!("{x:.3}")
    }
}

/// Markdown tables of a report (the experiment doc quotes them).
pub fn summary_markdown(r: &ExperimentReport) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "# AMES first experiment: generated summary\n\nHardware status: **{}**. Reference `{}` ({} compartments, {} synapses). Train suite `{}`; held-out suite `{}`.\n\n",
        r.hardware_status,
        &r.reference.id[..12],
        r.reference.spec.compartments.len(),
        r.reference.spec.synapses.len(),
        &r.train_suite_hash[..12],
        &r.heldout_suite_hash[..12]
    ));
    s.push_str("## Held-out verdicts and metrics\n\n| variant | biological fidelity | functional equivalence | Gamma (mean / min) | vR/spike | rate err | soma RMSE mV | dend RMSE mV | adapt err | F-I err | dend-int err | PRC err | spike MAE ms |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for v in &r.variants {
        let m = &v.heldout.metrics;
        s.push_str(&format!(
            "| {} {} | {} | {} | {} / {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            v.key,
            v.label,
            if v.heldout.biological.pass {
                "PASS"
            } else {
                "fail"
            },
            if v.heldout.functional.pass {
                "PASS"
            } else {
                "fail"
            },
            f(m.coincidence),
            f(m.coincidence_min),
            f(m.van_rossum_per_spike),
            f(m.rate_rel_err),
            f(m.soma_rmse_mv),
            f(m.dendrite_rmse_mv),
            f(m.adaptation_err),
            f(m.fi_rel_err),
            f(m.dendritic_integration_rel_err),
            f(m.perturbation_err),
            f(m.spike_time_mae_ms),
        ));
    }
    s.push_str("\n## Structure and hardware (SIMULATED)\n\n| variant | ideal-structure bio mismatch | SC bio mismatch | chips | op-amps | comparators | caps | analogue I/O | digital I/O | FPGA blocks | time scale | energy J/bio-s | real-time FPAA W | cost US$ | robustness min Gamma (seeds) | registry id |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for v in &r.variants {
        let (chips, u, ts, pw, cost) = match &v.resources {
            Some(e) => (
                e.chips.to_string(),
                Some(e.total),
                f(e.time_scale),
                f(e.fpaa_power_w),
                f(e.cost_usd),
            ),
            None => ("-".into(), None, "-".into(), "-".into(), "-".into()),
        };
        let uu = |g: fn(&crate::fpaa_resource_model::Usage) -> u32| {
            u.map(|x| g(&x).to_string()).unwrap_or_else(|| "-".into())
        };
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            v.key,
            v.ideal_structure
                .as_ref()
                .map(|x| f(x.bio_mismatch))
                .unwrap_or_else(|| "-".into()),
            f(v.heldout.bio_mismatch),
            chips,
            uu(|x| x.opamps),
            uu(|x| x.comparators),
            uu(|x| x.caps),
            uu(|x| x.analog_io),
            uu(|x| x.digital_io),
            v.resources
                .as_ref()
                .map(|e| e.digital_blocks.to_string())
                .unwrap_or_else(|| "-".into()),
            ts,
            f(v.energy_j_per_bio_s),
            pw,
            cost,
            v.robustness
                .as_ref()
                .map(|x| format!("{} ({})", f(x.min_coincidence), x.seeds.len()))
                .unwrap_or_else(|| "-".into()),
            v.phenotype_id
                .as_ref()
                .map(|x| x[..12].to_string())
                .unwrap_or_else(|| "-".into()),
        ));
    }
    s.push_str("\n## Failures (held-out, biological verdict)\n\n");
    for v in &r.variants {
        s.push_str(&format!(
            "- {}: {}\n",
            v.key,
            if v.heldout.biological.failures.is_empty() {
                "none".into()
            } else {
                v.heldout.biological.failures.join("; ")
            }
        ));
    }
    s.push_str("\n## Genomes of circuit variants\n\n");
    for v in &r.variants {
        if let Some(g) = &v.genome {
            s.push_str(&format!(
                "- {}: compartments/branch {:?}, shared {}, synapses {:?}, NMDA gate {:?}, driving force {}, active dendrite {:?}, threshold {:?}, traces {:?}, soma {:?}, time scale {}, events via {}\n",
                v.key,
                g.comps_per_branch,
                g.share_branches,
                g.synapse_mode,
                g.nmda_gate,
                g.driving_force,
                g.active_dendrite,
                g.adaptive_threshold,
                g.traces,
                g.soma,
                f(g.time_scale()),
                if g.event_path_fpga { "FPGA" } else { "host" }
            ));
        }
    }
    if let Some(g) = &r.gnat {
        s.push_str(&format!(
            "\n## GNAT (compartment level)\n\nMethod {}; threshold {} (calibration {}); {} GNATs, {} reach the soma; max depth {}.\n\n| candidate | compartments | structural bio | structural func | chips (SC) | energy J/bio-s |\n|---|---|---|---|---|---|\n",
            g.method,
            f(g.params.threshold),
            g.calibration.as_ref().map(|c| c.status.clone()).unwrap_or_else(|| "off".into()),
            g.summary.gnats,
            g.soma_threads,
            g.summary.max_depth
        ));
        for v in &r.gnat_verdicts {
            s.push_str(&format!(
                "| {} | {} | {} ({}) | {} ({}) | {} | {} |\n",
                v.candidate.id,
                v.compartments,
                if v.structural.biological.pass {
                    "PASS"
                } else {
                    "fail"
                },
                f(v.structural.bio_mismatch),
                if v.structural.functional.pass {
                    "PASS"
                } else {
                    "fail"
                },
                f(v.structural.functional_mismatch),
                v.on_device_chips,
                f(v.on_device_energy_j_per_bio_s)
            ));
        }
    }
    s.push_str("\n## Searches\n\n");
    for sr in &r.searches {
        let last = sr.history.last();
        s.push_str(&format!(
            "- {:?}: {} evaluations, {} generations, archive {} points; last generation feasible {} best bio {} best func {}\n",
            sr.constraint,
            sr.evaluations,
            sr.history.len(),
            sr.archive.len(),
            last.map(|l| l.feasible).unwrap_or(0),
            last.map(|l| f(l.best_bio_mismatch)).unwrap_or_else(|| "-".into()),
            last.map(|l| f(l.best_functional_mismatch)).unwrap_or_else(|| "-".into()),
        ));
    }
    s.push_str("\n## Time multiplexing (spec section 4)\n\n| variant | category | feasible | structures per circuit | overhead fraction | interaction latency ms |\n|---|---|---|---|---|---|\n");
    for v in &r.variants {
        for m in &v.multiplex {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                v.key,
                m.category,
                m.feasible,
                f(m.structures_per_circuit),
                f(m.overhead_fraction),
                f(m.interaction_latency_ms)
            ));
        }
    }
    s.push_str("\n## Capacity answer\n\n");
    for l in &r.capacity.statement {
        s.push_str(&format!("- {l}\n"));
    }
    for e in &r.extrapolation {
        s.push_str(&format!(
            "- Extrapolation ({}): {} structures at {} per device -> {} devices, {} W, {} J per biological second, US${}\n",
            e.fidelity_class,
            f(e.structures),
            f(e.structures_per_device),
            f(e.devices),
            f(e.power_w),
            f(e.energy_j_per_bio_s),
            f(e.cost_usd)
        ));
    }
    s.push_str(&format!("\nElapsed {:.0} s.\n", r.elapsed_s));
    s
}
