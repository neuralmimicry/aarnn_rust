// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `ames`: AARNN Morphoelectrical Synthesis command line.
//!
//! Every command reads files and writes files; none touches a running
//! engine. Long commands (`optimise`, `experiment`) are checkpointed and stop
//! cleanly on SIGINT/SIGTERM; rerun the same command to resume.

use std::path::PathBuf;
use std::process::ExitCode;

use aarnn_ames::biological_reference::{
    BiologicalReference, CanonicalOptions, NeuronSelector, canonical, from_network_json,
};
use aarnn_ames::circuit_generator::{GeneratorOptions, Genome, branch_sizes, generate};
use aarnn_ames::circuit_simulator::{CircuitSimConfig, simulate as circuit_sim};
use aarnn_ames::electrophysiology_model::{SimConfig, simulate as ref_sim};
use aarnn_ames::error::{AmesError, Result};
use aarnn_ames::experiment::{self, CircuitEvaluator, ExperimentConfig, reduced_seed};
use aarnn_ames::fidelity_evaluator::{AcceptanceThresholds, EvalContext, evaluate};
use aarnn_ames::fpaa_calibration::{self, TonicTrim};
use aarnn_ames::fpaa_resource_model::{An231e04, FpaaDevice};
use aarnn_ames::fpaa_subthreshold::RaspSubthreshold;
use aarnn_ames::gnat_analysis::{self, GnatConfig};
use aarnn_ames::hardware_compiler::{An231e04Backend, HardwareBackend, SimulatedBackend};
use aarnn_ames::kernel_active_dendrite;
use aarnn_ames::kernel_adaptive_threshold;
use aarnn_ames::kernel_gap_junction;
use aarnn_ames::kernel_nmda_gate;
use aarnn_ames::kernel_registry;
use aarnn_ames::kernel_soma;
use aarnn_ames::kernel_stp;
use aarnn_ames::kernel_subthreshold;
use aarnn_ames::kernel_synaptic_filter;
use aarnn_ames::kernel_triplet;
use aarnn_ames::morphology_extractor::ProceduralLayout;
use aarnn_ames::optimisation_engine::{self, ConstraintMode, NoSurrogate, OptimiserConfig};
use aarnn_ames::phenotype_registry::Registry;
use aarnn_ames::resource_estimator::{EnergyModel, estimate};
use aarnn_ames::rhythm_hil::{self, PikaServeBoard, RhythmBand, RhythmConfig};
use aarnn_ames::stimulus::{Split, SuiteSize, build_suite};
use aarnn_ames::time_multiplex::{self, Kernel as TmKernel, TmExperimentConfig};
use aarnn_ames::util::{self, CancelToken};
use aarnn_ames::whole_brain;
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "ames",
    version,
    about = "AARNN Morphoelectrical Synthesis: biological reference -> FPAA/FPGA circuits, verified on held-out stimuli"
)]
struct Cli {
    /// Device figures: the datasheet's, or the Okika Pi.Ka host path as
    /// measured on crowpi2 (reconfiguration costs, decoded CAMs).
    #[arg(long, value_enum, global = true, default_value_t = DeviceProfile::Datasheet)]
    device: DeviceProfile,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum DeviceProfile {
    Datasheet,
    PikaMeasured,
    /// Subthreshold floating-gate FPAA (RASP 3.0 class): `device` and
    /// `experiment subthreshold` only.
    RaspSubthreshold,
}

#[derive(Args, Clone)]
struct RefArgs {
    /// AARNN network JSON / snapshot (default: the built-in canonical neuron).
    #[arg(long)]
    network: Option<PathBuf>,
    /// Hidden neuron label (default: the first hidden neuron).
    #[arg(long)]
    neuron: Option<String>,
    /// Basal branches (procedural layout).
    #[arg(long, default_value_t = 2)]
    basal: u32,
    /// Apical branches (procedural layout).
    #[arg(long, default_value_t = 2)]
    apical: u32,
    /// Compartments per branch (procedural layout).
    #[arg(long, default_value_t = 3)]
    compartments: u32,
}

#[derive(Clone, Copy, ValueEnum)]
enum Variant {
    /// Digital AARNN at the engine step.
    A,
    /// All-analogue FPAA.
    B,
    /// Hybrid FPAA/FPGA.
    C,
    /// Hand-written reduced start point.
    Reduced,
    /// Ideal continuous-time version of the full structure.
    Ideal,
}

#[derive(Clone, Copy, ValueEnum)]
enum Constraint {
    Bio,
    Func,
    Hw,
}

#[derive(Clone, Copy, ValueEnum)]
enum Budget {
    Small,
    Full,
}

#[derive(Clone, Copy, ValueEnum)]
enum Backend {
    Simulated,
    An231e04,
}

#[derive(Subcommand)]
enum Cmd {
    /// Extract (and print or save) the biological reference.
    Reference {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Score one implementation on a split.
    Evaluate {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long, value_enum, default_value_t = Variant::B)]
        variant: Variant,
        /// Genome JSON (overrides --variant for circuit variants).
        #[arg(long)]
        genome: Option<PathBuf>,
        /// Score on the held-out split instead of the training split.
        #[arg(long)]
        heldout: bool,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, value_enum, default_value_t = Budget::Small)]
        budget: Budget,
        /// Switch off switched-capacitor non-idealities (comma list of
        /// quantisation, mismatch, offsets, noise, or one quantisation
        /// class: ratios, sar, lut, events, converters, fixed-point) to
        /// attribute errors.
        #[arg(long, value_delimiter = ',')]
        disable: Vec<String>,
        /// Simulate the genome as an ideal continuous-time circuit.
        #[arg(long)]
        ideal: bool,
        /// Give each FPGA source its own DAC channel instead of summing the
        /// FPGA inputs of an analogue block in the FPGA (attribution).
        #[arg(long)]
        no_fpga_presum: bool,
        /// Calibrate this device instance first: search a soma tonic trim
        /// on the training split, then score the calibrated circuit (on the
        /// held-out split with --heldout; in-sample otherwise).
        #[arg(long)]
        calibrate: bool,
    },
    /// GNAT analysis inside the neuron and AMES verification of candidates.
    Gnat {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, value_enum, default_value_t = Budget::Small)]
        budget: Budget,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Resumable NSGA-II search (rerun with the same directory to resume).
    Optimise {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long)]
        checkpoint_dir: PathBuf,
        #[arg(long, default_value_t = 16)]
        population: usize,
        #[arg(long, default_value_t = 10)]
        generations: u32,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        #[arg(long, default_value_t = 4)]
        max_chips: u32,
        #[arg(long, value_enum, default_value_t = Constraint::Bio)]
        constraint: Constraint,
        #[arg(long, value_enum, default_value_t = Budget::Small)]
        budget: Budget,
    },
    /// Compile a variant for a backend and list manual/vendor steps.
    Compile {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long, value_enum, default_value_t = Variant::B)]
        variant: Variant,
        #[arg(long)]
        genome: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = Backend::An231e04)]
        backend: Backend,
        #[arg(long)]
        out: PathBuf,
    },
    /// Experiments.
    Experiment {
        #[command(subcommand)]
        which: ExperimentCmd,
    },
    /// Standalone kernel syntheses: one AARNN kernel as an FPAA circuit,
    /// scored against the Runner's own kernel function (SIMULATED).
    Kernel {
        #[command(subcommand)]
        which: KernelCmd,
    },
    /// Phenotype registry.
    Registry {
        #[arg(long)]
        root: PathBuf,
        #[command(subcommand)]
        op: RegistryOp,
    },
    /// Print the device resource model with the status of every figure.
    Device,
}

#[derive(Subcommand)]
enum ExperimentCmd {
    /// Spec section 8: variants a-d on identical (incl. held-out) stimuli.
    First {
        #[command(flatten)]
        r: RefArgs,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, value_enum, default_value_t = Budget::Small)]
        budget: Budget,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long)]
        population: Option<usize>,
        #[arg(long)]
        generations: Option<u32>,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        #[arg(long, default_value_t = 4)]
        max_chips: u32,
        #[arg(long)]
        registry: Option<PathBuf>,
        /// Skip the second (functional-equivalence) search.
        #[arg(long)]
        bio_only: bool,
        /// Add a biological-constraint search with this chip budget (how
        /// many chips does a faithful implementation need?). Full budget
        /// defaults to 64.
        #[arg(long)]
        unbounded_chips: Option<u32>,
    },
    /// Rhythm generators MEASURED on a real Pi.Ka through `pika serve`:
    /// per band, one clock, closed-loop training points, open-loop held-out
    /// points, an update-rate burst. Reach a remote board through an SSH
    /// tunnel (ssh -L 7979:127.0.0.1:7979 host). Changes the chip's clock
    /// and oscillator; --restore-file re-programs a design afterwards.
    Rhythm {
        #[arg(long, default_value = aarnn_an231::client::DEFAULT_ADDR)]
        addr: String,
        #[arg(long, default_value_t = 0)]
        chip: usize,
        #[arg(long, default_value_t = 1)]
        cab: u8,
        /// Bands as name:lo_hz:hi_hz (repeatable); default: EEG delta to gamma.
        #[arg(long = "band")]
        bands: Vec<String>,
        /// Held-out open-loop tolerance (fraction).
        #[arg(long, default_value_t = 0.02)]
        tolerance: f64,
        #[arg(long, default_value_t = 200)]
        burst: usize,
        /// Design file on the board host to re-program afterwards (inside
        /// the service's state directory, e.g. /var/lib/pika/primary.ahf).
        #[arg(long)]
        restore_file: Option<String>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Faster than biological time and time-multiplexing (SIMULATED): each
    /// kernel harness reruns unchanged on the time-scaled device for
    /// K = 1, 2, 4, ...; then state save/restore and temporal batching are
    /// costed, and a human-brain bill of materials is drawn up. Use with
    /// `--device pika-measured`.
    TimeMultiplex {
        /// Directory for report.json and summary.md (default: print the
        /// summary only).
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Largest acceleration tried (powers of two from 1).
        #[arg(long, default_value_t = time_multiplex::K_MAX)]
        k_max: f64,
        /// Kernels to sweep (repeatable; default: all six).
        #[arg(long = "kernel")]
        kernels: Vec<String>,
        /// Re-analyse the sweeps of a saved report.json (multiplexing,
        /// scale-up, summary) instead of running them.
        #[arg(long)]
        from_report: Option<PathBuf>,
    },
    /// The whole brain in hardware circuits (SIMULATED): where to cut a
    /// neuron's circuit on the traversal path, which stages share exactly,
    /// the harnesses' designs fused into one chain per neuron (filters, NMDA
    /// gate, adaptive threshold, soma) judged end to end on held-out
    /// instances, synapse bounds and a human-brain bill of materials. Use
    /// with `--device pika-measured`.
    WholeBrain {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Use the pinned harness genomes instead of rerunning the soma and
        /// synaptic-filter harnesses.
        #[arg(long)]
        pinned: bool,
    },
    /// The AARNN kernels (synaptic filter, NMDA gate, active dendrite,
    /// adaptive threshold, STP, a conductance-based soma) as weak-inversion
    /// circuits on a floating-gate FPAA (RASP 3.0 class): tuned on training
    /// instances, judged on held-out instances, with time scale, kernels per
    /// chip, power and temperature sensitivity. SIMULATED; select the
    /// device with --device rasp-subthreshold (the default device is also
    /// accepted).
    Subthreshold {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        /// NMDA gate sensitivity per mV.
        #[arg(long, default_value_t = 0.04)]
        nmda_sensitivity: f64,
        /// Active dendrite branching gain in [1, 3].
        #[arg(long, default_value_t = 1.0)]
        branching_gain: f64,
        /// Temperature step either side of the programming temperature (K).
        #[arg(long, default_value_t = 10.0)]
        temp_delta_k: f64,
        /// Kernels (comma separated; default all): synaptic-filter,
        /// nmda-gate, active-dendrite, adaptive-threshold, stp, soma.
        #[arg(long, value_delimiter = ',')]
        kernels: Option<Vec<String>>,
    },
}

#[derive(Subcommand)]
enum KernelCmd {
    /// The synaptic filter (`aarnn::dynamics::apply_synaptic_filter`) as
    /// FilterBilinear branch sections: clock plans, NMDA gate and summing
    /// sites, converters; tuned on a training suite, judged on held-out
    /// inputs over several device instances.
    SynapticFilter {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        /// Slope per mV of the engine's legacy NMDA input sigmoid (0.04 in
        /// the human preset; 0 is the ungated section the Mg2+ block reads).
        #[arg(long, default_value_t = 0.04)]
        nmda_sensitivity: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// AMPA,NMDA,GABA time constants in ms, overriding the engine
        /// defaults (5,100,10); for example the GA's NMDA range reaches 300.
        #[arg(long, value_delimiter = ',')]
        tau_ms: Option<Vec<f64>>,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// The active dendritic compartment
    /// (`aarnn::dynamics::apply_active_dendritic_compartment`): a calcium
    /// FilterBilinear section with the plateau trigger on the host, in a
    /// LUT, at a comparator or at a dithered comparator; tuned on a
    /// training suite, judged on held-out inputs over several device
    /// instances.
    ActiveDendrite {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Calcium,plateau time constants in ms, overriding the engine
        /// defaults (120,350); the GA's ranges reach 400 and 1200.
        #[arg(long, value_delimiter = ',')]
        tau_ms: Option<Vec<f64>>,
        /// Morphology's branching factor in [1, 3] (1 without morphology).
        #[arg(long, default_value_t = 1.0)]
        branching_gain: f64,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
        /// Calcium full scale: from the training maximum, from the input
        /// full scale (steady state of a held full-scale input), or both
        /// (each class twice, the second suffixed /ca-input).
        #[arg(long, value_enum, default_value_t = CaRangeArg::Both)]
        ca_range: CaRangeArg,
    },
    /// The adaptive threshold and rate homeostasis (the Runner's decay,
    /// `izh_transition` and record phases): FilterBilinear sections for the
    /// threshold offset and the rate EMA in cascade, in parallel (host or
    /// analogue sum) or with the rate on the host; open-loop spike trains and
    /// a closed loop with an Izhikevich neuron; tuned on a training suite,
    /// judged on held-out inputs over several device instances.
    AdaptiveThreshold {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Threshold,homeostasis time constants in ms, overriding the engine
        /// defaults (200,2000); the GA's ranges reach 1000 and 10000.
        #[arg(long, value_delimiter = ',')]
        tau_ms: Option<Vec<f64>>,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// Short-term plasticity (`aarnn::plasticity::stp_step`, Tsodyks-
    /// Markram): FilterBilinear sections for the utilisation and the
    /// resources with the release and the jumps on the host, either state
    /// on the host, or the depression-only reduced kernel; tuned on a
    /// training suite, judged on held-out spike trains over several device
    /// instances.
    Stp {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Facilitation,recovery time constants in ms, overriding the
        /// engine defaults (200,800); the GA's ranges reach 2000 and 5000.
        #[arg(long, value_delimiter = ',')]
        tau_ms: Option<Vec<f64>>,
        /// Baseline utilisation U, overriding the engine default (0.2).
        #[arg(long)]
        u: Option<f64>,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// The NMDA voltage (Mg2+ block) gate of the synaptic filter's NMDA
    /// branch: the engine's gate on the host, in the LUT with a multiplier,
    /// as a clipped-linear or comparator stage, or omitted; and the
    /// biological form `g B(V) (E - V)` (Jahr-Stevens) on the host or in
    /// the LUT, with the engine's divergence from it; tuned on a training
    /// suite, judged on held-out inputs over several device instances.
    NmdaGate {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        /// Gate sensitivity per mV (the biomimicry profile's 0.04; the GA
        /// draws 0.01-0.15).
        #[arg(long, default_value_t = 0.04)]
        sensitivity: f64,
        /// NMDA time constant in ms, overriding the engine default (100).
        #[arg(long)]
        tau_ms: Option<f64>,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// Gap-junction coupling and the volume-transmission field
    /// (`aarnn::dynamics::apply_local_gap_junction_coupling`,
    /// `volume_transmission_factors_from_positions`) for a three-cell
    /// cluster: SumInv coupling stages, field clearance sections or both;
    /// functional against the engine, biological against ohmic reciprocal
    /// junctions and a cleared field; tuned on a training suite, judged on
    /// held-out inputs over several device instances.
    GapJunctionField {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Gap-junction strength g (the human profile's 0.02; the GA draws
        /// 0-0.08).
        #[arg(long, default_value_t = 0.02)]
        strength: f64,
        /// Volume-transmission strength s (the human profile's 0.1; the GA
        /// draws 0-0.3).
        #[arg(long, default_value_t = 0.1)]
        field_strength: f64,
        /// Clearance time constant of the biological field (ms).
        #[arg(long, default_value_t = 50.0)]
        clearance_ms: f64,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// Triplet metaplasticity, STDP, row-sum scaling and Dale's principle
    /// (`triplet_eta_scale`, `weight_delta`, `slow_maintenance_rows`) for
    /// one excitatory and one inhibitory synapse: the traces as
    /// FilterBilinear sections, the supervisory rest on the host;
    /// functional against the engine, biological against the minimal
    /// triplet rule (Pfister & Gerstner 2006); tuned on a training suite,
    /// judged on held-out spike trains over several device instances.
    TripletScalingDale {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Triplet LTP gain (the human profile's 0.25; the GA draws
        /// 0.05-1).
        #[arg(long, default_value_t = 0.25)]
        ltp_gain: f64,
        /// Triplet LTD gain (the human profile's 0.15; the GA draws
        /// 0.03-0.8).
        #[arg(long, default_value_t = 0.15)]
        ltd_gain: f64,
        /// Row-sum scaling strength per step (the human profile's 0.02;
        /// the GA draws 0.002-0.12).
        #[arg(long, default_value_t = 0.02)]
        scaling_strength: f64,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
    /// The soma membrane (the engine's Izhikevich neuron with its
    /// adaptive-threshold offset): host baselines, the quadratic in the LUT
    /// (whole range or subthreshold with PWL upstroke), PWL quadratics and
    /// a LIF-like control, with on-chip or host reset; judged against the
    /// engine and the converged model, and compared with conductance-based
    /// (Pospischil 2008) RS/FS cells, including FPAA realisations of those.
    Soma {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Engine step (ms).
        #[arg(long, default_value_t = 1.0)]
        dt_ms: f64,
        /// Izhikevich preset (RS, FS, IB, CH, LTS).
        #[arg(long, default_value = "RS")]
        preset: String,
        #[arg(long, default_value_t = 8)]
        device_seeds: usize,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        /// Host write/read timing jitter, 1 sigma, microseconds (ASSUMED).
        #[arg(long, default_value_t = 20.0)]
        host_jitter_us: f64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CaRangeArg {
    Training,
    Input,
    Both,
}

#[derive(Subcommand)]
enum RegistryOp {
    List,
    Verify,
    Show { id: String },
    RebuildIndex,
}

fn reference(r: &RefArgs) -> Result<BiologicalReference> {
    match &r.network {
        None => canonical(&CanonicalOptions {
            basal_branches: r.basal,
            apical_branches: r.apical,
            compartments_per_branch: r.compartments,
            ..CanonicalOptions::default()
        }),
        Some(p) => {
            let raw = std::fs::read(p).map_err(|e| AmesError::io(p, e))?;
            let layout = ProceduralLayout {
                basal_branches: r.basal,
                apical_branches: r.apical,
                compartments_per_branch: r.compartments,
                basal_trunk_scale: 0.75,
                apical_trunk_scale: 1.35,
            };
            let sel = match &r.neuron {
                Some(id) => NeuronSelector::Id(id.clone()),
                None => NeuronSelector::FirstHidden,
            };
            from_network_json(&raw, &sel, &layout)
        }
    }
}

fn genome_for(r: &BiologicalReference, v: Variant, file: &Option<PathBuf>) -> Result<Genome> {
    if let Some(p) = file {
        let g: Genome = util::read_json(p, 1 << 20)?;
        g.validate(&r.spec)?;
        return Ok(g);
    }
    Ok(match v {
        Variant::B | Variant::A => Genome::all_analogue(&r.spec),
        Variant::C => Genome::hybrid(&r.spec),
        Variant::Reduced => reduced_seed(&r.spec),
        Variant::Ideal => Genome::ideal(&r.spec),
    })
}

fn size(b: Budget) -> SuiteSize {
    match b {
        Budget::Small => SuiteSize::Small,
        Budget::Full => SuiteSize::Full,
    }
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(v).map_err(|e| AmesError::json("output", e))?
    );
    Ok(())
}

fn cancel_on_signals() -> CancelToken {
    let c = CancelToken::new();
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        if let Err(e) = signal_hook::flag::register(sig, c.flag()) {
            eprintln!("warning: cannot install signal handler: {e}");
        }
    }
    c
}

fn reference_traces(
    rf: &BiologicalReference,
    suite: &aarnn_ames::stimulus::Suite,
) -> Result<Vec<aarnn_ames::electrophysiology_model::Trace>> {
    suite
        .stimuli
        .iter()
        .map(|s| ref_sim(&rf.spec, s, &SimConfig::reference()))
        .collect()
}

/// The `--device` profile as the kernel registry names it.
fn profile_name(p: DeviceProfile) -> &'static str {
    match p {
        DeviceProfile::Datasheet => "datasheet",
        DeviceProfile::PikaMeasured => "pika-measured",
        DeviceProfile::RaspSubthreshold => "rasp-subthreshold",
    }
}

fn run(cli: Cli) -> Result<()> {
    let profile = profile_name(cli.device);
    let device = match cli.device {
        DeviceProfile::Datasheet | DeviceProfile::RaspSubthreshold => An231e04::default(),
        DeviceProfile::PikaMeasured => An231e04::pika_measured(),
    };
    if matches!(cli.device, DeviceProfile::RaspSubthreshold) {
        match &cli.cmd {
            Cmd::Device => {
                let d = RaspSubthreshold::default();
                return print_json(&serde_json::json!({
                    "model": d.sub,
                    "generic_model": d.model(),
                    "facts": d.facts(),
                    "status": "RASP 3.0 class subthreshold FG FPAA; figures as cited, many ASSUMED; all AMES results SIMULATED",
                }));
            }
            Cmd::Experiment {
                which: ExperimentCmd::Subthreshold { .. },
            } => {}
            _ => {
                return Err(AmesError::invalid(
                    "--device rasp-subthreshold supports `device` and `experiment subthreshold` (e.g. `ames experiment subthreshold --kernels stp --out DIR`)",
                ));
            }
        }
    }
    match cli.cmd {
        Cmd::Reference { r, out } => {
            let rf = reference(&r)?;
            match out {
                Some(p) => util::write_json(&p, &rf)?,
                None => print_json(&rf)?,
            }
        }
        Cmd::Kernel { which } => match which {
            KernelCmd::SynapticFilter {
                out,
                seed,
                dt_ms,
                nmda_sensitivity,
                device_seeds,
                threads,
                tau_ms,
                host_jitter_us,
            } => {
                let mut bio = aarnn_rust::config::AarnnBioParams::default();
                if let Some(t) = tau_ms {
                    if t.len() != 3
                        || t.iter()
                            .any(|x| !(x.is_finite() && *x > 0.0 && *x <= 10_000.0))
                    {
                        return Err(AmesError::invalid(
                            "--tau-ms takes three values in (0, 10000], e.g. 5,100,10",
                        ));
                    }
                    (bio.ampa_tau_ms, bio.nmda_tau_ms, bio.gaba_tau_ms) = (t[0], t[1], t[2]);
                }
                let cfg = kernel_synaptic_filter::SfExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ..Default::default()
                };
                let rep = kernel_synaptic_filter::run(
                    &bio,
                    dt_ms,
                    nmda_sensitivity,
                    &device.model,
                    &cfg,
                    &mut |m| eprintln!("[ames] {m}"),
                )?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::synaptic_filter(
                        &rep,
                        profile,
                        seed,
                        &[
                            (
                                "tau_ms",
                                vec![bio.ampa_tau_ms, bio.nmda_tau_ms, bio.gaba_tau_ms],
                            ),
                            ("nmda_sensitivity", vec![nmda_sensitivity]),
                        ],
                    ),
                )?;
                let md = kernel_synaptic_filter::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::ActiveDendrite {
                out,
                seed,
                dt_ms,
                device_seeds,
                threads,
                tau_ms,
                branching_gain,
                host_jitter_us,
                ca_range,
            } => {
                use kernel_active_dendrite::CaRange;
                let mut bio = aarnn_rust::config::AarnnBioParams::default();
                if let Some(t) = tau_ms {
                    if t.len() != 2
                        || t.iter()
                            .any(|x| !(x.is_finite() && *x > 0.0 && *x <= 10_000.0))
                    {
                        return Err(AmesError::invalid(
                            "--tau-ms takes two values in (0, 10000], e.g. 120,350",
                        ));
                    }
                    (bio.dendritic_ca_tau_ms, bio.dendritic_plateau_tau_ms) = (t[0], t[1]);
                }
                let cfg = kernel_active_dendrite::AdExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ca_ranges: match ca_range {
                        CaRangeArg::Training => vec![CaRange::Training],
                        CaRangeArg::Input => vec![CaRange::InputFs],
                        CaRangeArg::Both => vec![CaRange::Training, CaRange::InputFs],
                    },
                    ..Default::default()
                };
                let rep = kernel_active_dendrite::run(
                    &bio,
                    dt_ms,
                    branching_gain,
                    &device.model,
                    &cfg,
                    &mut |m| eprintln!("[ames] {m}"),
                )?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::active_dendrite(
                        &rep,
                        profile,
                        seed,
                        &[
                            (
                                "tau_ms",
                                vec![bio.dendritic_ca_tau_ms, bio.dendritic_plateau_tau_ms],
                            ),
                            ("branching_gain", vec![branching_gain]),
                        ],
                    ),
                )?;
                let md = kernel_active_dendrite::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::AdaptiveThreshold {
                out,
                seed,
                dt_ms,
                device_seeds,
                threads,
                tau_ms,
                host_jitter_us,
            } => {
                let mut bio = aarnn_rust::config::AarnnBioParams::default();
                if let Some(t) = tau_ms {
                    if t.len() != 2
                        || t.iter()
                            .any(|x| !(x.is_finite() && *x > 0.0 && *x <= 10_000.0))
                    {
                        return Err(AmesError::invalid(
                            "--tau-ms takes two values in (0, 10000], e.g. 200,2000",
                        ));
                    }
                    (bio.adaptive_threshold_tau_ms, bio.homeostasis_tau_ms) = (t[0], t[1]);
                }
                let cfg = kernel_adaptive_threshold::AtExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ..Default::default()
                };
                let rep =
                    kernel_adaptive_threshold::run(&bio, dt_ms, &device.model, &cfg, &mut |m| {
                        eprintln!("[ames] {m}")
                    })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::adaptive_threshold(
                        &rep,
                        profile,
                        seed,
                        &[(
                            "tau_ms",
                            vec![bio.adaptive_threshold_tau_ms, bio.homeostasis_tau_ms],
                        )],
                    ),
                )?;
                let md = kernel_adaptive_threshold::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::Stp {
                out,
                seed,
                dt_ms,
                device_seeds,
                threads,
                tau_ms,
                u,
                host_jitter_us,
            } => {
                let mut bio = aarnn_rust::config::AarnnBioParams::default();
                if let Some(t) = tau_ms {
                    if t.len() != 2
                        || t.iter()
                            .any(|x| !(x.is_finite() && *x > 0.0 && *x <= 10_000.0))
                    {
                        return Err(AmesError::invalid(
                            "--tau-ms takes two values in (0, 10000], e.g. 200,800",
                        ));
                    }
                    (bio.stp_tau_facil_ms, bio.stp_tau_rec_ms) = (t[0], t[1]);
                }
                if let Some(u) = u {
                    bio.stp_u = u;
                }
                let cfg = kernel_stp::StpExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ..Default::default()
                };
                let rep = kernel_stp::run(&bio, dt_ms, &device.model, &cfg, &mut |m| {
                    eprintln!("[ames] {m}")
                })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::stp(
                        &rep,
                        profile,
                        seed,
                        &[
                            ("tau_ms", vec![bio.stp_tau_facil_ms, bio.stp_tau_rec_ms]),
                            ("u", vec![bio.stp_u]),
                        ],
                    ),
                )?;
                let md = kernel_stp::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::NmdaGate {
                out,
                seed,
                dt_ms,
                sensitivity,
                tau_ms,
                device_seeds,
                threads,
                host_jitter_us,
            } => {
                let mut bio = aarnn_rust::config::AarnnBioParams::default();
                if let Some(t) = tau_ms {
                    if !(t.is_finite() && t > 0.0 && t <= 10_000.0) {
                        return Err(AmesError::invalid("--tau-ms takes one value in (0, 10000]"));
                    }
                    bio.nmda_tau_ms = t;
                }
                let cfg = kernel_nmda_gate::NgExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ..Default::default()
                };
                let rep = kernel_nmda_gate::run(
                    &bio,
                    dt_ms,
                    sensitivity,
                    &device.model,
                    &cfg,
                    &mut |m| eprintln!("[ames] {m}"),
                )?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::nmda_gate(
                        &rep,
                        profile,
                        seed,
                        &[
                            ("sensitivity", vec![sensitivity]),
                            ("tau_ms", vec![bio.nmda_tau_ms]),
                        ],
                    ),
                )?;
                let md = kernel_nmda_gate::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::GapJunctionField {
                out,
                seed,
                dt_ms,
                device_seeds,
                threads,
                strength,
                field_strength,
                clearance_ms,
                host_jitter_us,
            } => {
                let p = kernel_gap_junction::GjParams {
                    strength,
                    field_strength,
                    clearance_ms,
                    ..Default::default()
                };
                let cfg = kernel_gap_junction::GjExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                };
                let rep = kernel_gap_junction::run(&p, dt_ms, &device.model, &cfg, &mut |m| {
                    eprintln!("[ames] {m}")
                })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::gap_junction_field(
                        &rep,
                        profile,
                        seed,
                        &[
                            ("strength", vec![strength]),
                            ("field_strength", vec![field_strength]),
                        ],
                    ),
                )?;
                let md = kernel_gap_junction::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::TripletScalingDale {
                out,
                seed,
                dt_ms,
                device_seeds,
                threads,
                ltp_gain,
                ltd_gain,
                scaling_strength,
                host_jitter_us,
            } => {
                let p = kernel_triplet::TpParams {
                    ltp_gain,
                    ltd_gain,
                    scaling_strength,
                    ..Default::default()
                };
                let cfg = kernel_triplet::TpExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                };
                let rep = kernel_triplet::run(&p, dt_ms, &device.model, &cfg, &mut |m| {
                    eprintln!("[ames] {m}")
                })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::write_json(
                    &out.join("digest.json"),
                    &kernel_registry::triplet_scaling_dale_hybrid(
                        &rep,
                        profile,
                        seed,
                        &[
                            ("ltp_gain", vec![ltp_gain]),
                            ("ltd_gain", vec![ltd_gain]),
                            ("scaling_strength", vec![scaling_strength]),
                        ],
                    ),
                )?;
                let md = kernel_triplet::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            KernelCmd::Soma {
                out,
                seed,
                dt_ms,
                preset,
                device_seeds,
                threads,
                host_jitter_us,
            } => {
                let bio = aarnn_rust::config::AarnnBioParams {
                    izh_preset: preset,
                    ..Default::default()
                };
                let cfg = kernel_soma::SomaExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    host_jitter_us,
                    ..Default::default()
                };
                let rep = kernel_soma::run(&bio, dt_ms, &device.model, &cfg, &mut |m| {
                    eprintln!("[ames] {m}")
                })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                let md = kernel_soma::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
        },
        Cmd::Device => print_json(&serde_json::json!({
            "model": device.model(),
            "facts": device.facts(),
            "status": "AN231E04 figures as cited; per-CAM capacitor counts ASSUMED; all AMES hardware results SIMULATED",
        }))?,
        Cmd::Evaluate {
            r,
            variant,
            genome,
            heldout,
            seed,
            budget,
            disable,
            ideal: ideal_flag,
            no_fpga_presum,
            calibrate,
        } => {
            let rf = reference(&r)?;
            let split = if heldout {
                Split::HeldOut
            } else {
                Split::Train
            };
            let suite = build_suite(&rf.spec, split, size(budget), seed)?;
            let refs = reference_traces(&rf, &suite)?;
            let th = AcceptanceThresholds::default();
            let ctx = EvalContext::of(&rf.spec);
            if matches!(variant, Variant::A) && genome.is_none() {
                let a: Vec<_> = suite
                    .stimuli
                    .iter()
                    .map(|s| ref_sim(&rf.spec, s, &SimConfig::aarnn_production()))
                    .collect::<Result<_>>()?;
                return print_json(&serde_json::json!({
                    "hardware_status": "digital AARNN at the engine step (no FPAA)",
                    "split": split,
                    "fidelity": evaluate(&suite, &refs, &a, &ctx, &th)?,
                }));
            }
            let g = genome_for(&rf, variant, &genome)?;
            let ideal = matches!(variant, Variant::Ideal) || ideal_flag;
            let opts = GeneratorOptions {
                fpga_presum: !no_fpga_presum,
                ..GeneratorOptions::default()
            };
            let mut c = generate(&rf, &g, &opts, (!ideal).then(|| device.model()), "cli")?;
            let mut cfg = if ideal {
                CircuitSimConfig::ideal()
            } else {
                CircuitSimConfig::switched_capacitor(device.model().clone(), seed)
            };
            for d in &disable {
                match d.as_str() {
                    "quantisation" => cfg.quantisation = false,
                    "mismatch" => cfg.mismatch = false,
                    "offsets" => cfg.offsets = false,
                    "noise" => cfg.noise = false,
                    other if cfg.quantisation_classes.disable(other) => {}
                    other => {
                        return Err(AmesError::invalid(format!(
                            "unknown non-ideality `{other}`"
                        )));
                    }
                }
            }
            let calibration = if calibrate {
                if ideal {
                    return Err(AmesError::invalid("--calibrate needs a device instance"));
                }
                let cal = build_suite(&rf.spec, Split::Train, size(budget), seed)?;
                let cal_refs = reference_traces(&rf, &cal)?;
                let r = fpaa_calibration::calibrate_tonic(
                    &c,
                    &rf.spec,
                    &cal,
                    &cal_refs,
                    &cfg,
                    &ctx,
                    &th,
                    &TonicTrim::default(),
                )?;
                r.apply(&mut c);
                Some(r)
            } else {
                None
            };
            let t: Vec<_> = suite
                .stimuli
                .iter()
                .map(|s| circuit_sim(&c, &rf.spec, s, &cfg))
                .collect::<Result<_>>()?;
            let rep = evaluate(&suite, &refs, &t, &ctx, &th)?;
            let est = estimate(&c, &device, &EnergyModel::default(), u32::MAX);
            print_json(&serde_json::json!({
                "hardware_status": if ideal { "IDEAL (continuous-time, no device)" } else { "SIMULATED" },
                "split": split, "fidelity": rep, "resources": est, "census": c.census(),
                "calibration": calibration,
            }))?;
        }
        Cmd::Gnat {
            r,
            seed,
            budget,
            out,
        } => {
            let rf = reference(&r)?;
            let train = build_suite(&rf.spec, Split::Train, size(budget), seed)?;
            let heldout = build_suite(&rf.spec, Split::HeldOut, size(budget), seed)?;
            let tr = reference_traces(&rf, &train)?;
            let ho = reference_traces(&rf, &heldout)?;
            let g = gnat_analysis::analyse(
                &rf,
                &tr,
                &GnatConfig {
                    seed,
                    ..GnatConfig::default()
                },
            )?;
            let v = gnat_analysis::verify(
                &rf,
                &g,
                &heldout,
                &ho,
                &AcceptanceThresholds::default(),
                &device,
            )?;
            let doc = serde_json::json!({"analysis": g, "verdicts": v});
            match out {
                Some(p) => util::write_json(&p, &doc)?,
                None => print_json(&doc)?,
            }
        }
        Cmd::Optimise {
            r,
            checkpoint_dir,
            population,
            generations,
            seed,
            threads,
            max_chips,
            constraint,
            budget,
        } => {
            let rf = reference(&r)?;
            let train = build_suite(&rf.spec, Split::Train, size(budget), seed)?;
            let train_ref = reference_traces(&rf, &train)?;
            let energy = EnergyModel::default();
            let opts = GeneratorOptions::default();
            let th = AcceptanceThresholds::default();
            let ev = CircuitEvaluator {
                reference: &rf,
                train: &train,
                train_ref: &train_ref,
                device: &device,
                energy: &energy,
                opts: &opts,
                mismatch_seed: util::mix(seed, 0x0B71),
                thresholds: &th,
                max_chips,
            };
            let mut oc = OptimiserConfig::new(population, generations, seed);
            oc.threads = threads;
            oc.checkpoint_dir = Some(checkpoint_dir.clone());
            oc.constraint = match constraint {
                Constraint::Bio => ConstraintMode::Biological,
                Constraint::Func => ConstraintMode::Functional,
                Constraint::Hw => ConstraintMode::HardwareOnly,
            };
            let seeds = vec![
                Genome::all_analogue(&rf.spec),
                Genome::hybrid(&rf.spec),
                reduced_seed(&rf.spec),
            ];
            let cancel = cancel_on_signals();
            let res = optimisation_engine::run(
                &oc,
                &format!("{}:{}:{}", rf.id, train.hash, max_chips),
                &seeds,
                &branch_sizes(&rf.spec),
                &ev,
                &mut NoSurrogate,
                &cancel,
                |s| {
                    eprintln!(
                        "gen {} feasible {} best bio {:.3} best func {:.3} evals {}",
                        s.generation,
                        s.feasible,
                        s.best_bio_mismatch,
                        s.best_functional_mismatch,
                        s.evaluations
                    )
                },
            )?;
            util::write_json(&checkpoint_dir.join("result.json"), &res)?;
            eprintln!(
                "archive {} points; result in {}",
                res.archive.len(),
                checkpoint_dir.join("result.json").display()
            );
        }
        Cmd::Compile {
            r,
            variant,
            genome,
            backend,
            out,
        } => {
            let rf = reference(&r)?;
            let g = genome_for(&rf, variant, &genome)?;
            let c = generate(
                &rf,
                &g,
                &GeneratorOptions::default(),
                Some(device.model()),
                "compile",
            )?;
            let est = estimate(&c, &device, &EnergyModel::default(), u32::MAX);
            let art = match backend {
                Backend::Simulated => SimulatedBackend.compile(&c, &est)?,
                Backend::An231e04 => An231e04Backend::default().compile(&c, &est)?,
            };
            std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
            for (name, v) in &art.files {
                util::write_json(&out.join(name), v)?;
            }
            util::write_json(&out.join("circuit.json"), &c)?;
            util::write_json(&out.join("artefact.json"), &art)?;
            eprintln!(
                "{} chip(s), support {:?}; {} manual step(s):",
                art.chips,
                art.support,
                art.manual_steps.len()
            );
            for s in &art.manual_steps {
                eprintln!("  - {s}");
            }
        }
        Cmd::Experiment { which } => match which {
            ExperimentCmd::Subthreshold {
                out,
                seed,
                device_seeds,
                threads,
                dt_ms,
                nmda_sensitivity,
                branching_gain,
                temp_delta_k,
                kernels,
            } => {
                let kernels = match kernels {
                    None => kernel_subthreshold::SubKernel::ALL.to_vec(),
                    Some(v) => v
                        .iter()
                        .map(|k| kernel_subthreshold::SubKernel::from_name(k.trim()))
                        .collect::<Result<Vec<_>>>()?,
                };
                let cfg = kernel_subthreshold::SubthConfig {
                    seed,
                    device_seeds,
                    threads,
                    dt_ms,
                    nmda_sensitivity,
                    branching_gain,
                    temp_delta_k,
                    kernels,
                };
                let bio = aarnn_rust::config::AarnnBioParams::default();
                let dev = RaspSubthreshold::default();
                let rep = kernel_subthreshold::run(&bio, &dev.sub, &cfg, &mut |m| {
                    eprintln!("[ames] {m}")
                })?;
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                let md = kernel_subthreshold::summary(&rep);
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            ExperimentCmd::First {
                r,
                out,
                budget,
                seed,
                population,
                generations,
                threads,
                max_chips,
                registry,
                bio_only,
                unbounded_chips,
            } => {
                let mut cfg = ExperimentConfig::small(out);
                cfg.size = size(budget);
                cfg.seed = seed;
                cfg.threads = threads;
                cfg.max_chips = max_chips;
                cfg.registry = registry;
                cfg.network = r.network.clone();
                cfg.neuron = r.neuron.clone();
                cfg.functional_search = !bio_only;
                cfg.command = std::env::args().collect();
                cfg.pika_measured_device = matches!(cli.device, DeviceProfile::PikaMeasured);
                if let Budget::Full = budget {
                    cfg.population = 32;
                    cfg.generations = 24;
                    cfg.robustness_seeds = 5;
                    cfg.unbounded_chips = Some(64);
                }
                if unbounded_chips.is_some() {
                    cfg.unbounded_chips = unbounded_chips;
                }
                if let Some(p) = population {
                    cfg.population = p;
                }
                if let Some(g) = generations {
                    cfg.generations = g;
                }
                let cancel = cancel_on_signals();
                let rep = experiment::run(&cfg, &cancel, |m| eprintln!("[ames] {m}"))?;
                for l in &rep.capacity.statement {
                    println!("{l}");
                }
                println!("report: {}", cfg.out_dir.join("report.json").display());
            }
            ExperimentCmd::Rhythm {
                addr,
                chip,
                cab,
                bands,
                tolerance,
                burst,
                restore_file,
                out,
            } => {
                let mut cfg = RhythmConfig {
                    chip,
                    cab,
                    open_loop_tolerance: tolerance,
                    burst_updates: burst,
                    ..RhythmConfig::default()
                };
                if !bands.is_empty() {
                    cfg.bands = bands
                        .iter()
                        .map(|b| RhythmBand::parse(b))
                        .collect::<Result<_>>()?;
                }
                let mut board = PikaServeBoard::new(&addr, restore_file);
                let rep = rhythm_hil::run(&mut board, &cfg, &mut |m| eprintln!("[ames] {m}"))?;
                util::write_json(&out, &rep)?;
                for b in &rep.bands {
                    let burst = b.burst.as_ref().map(|x| {
                        format!(
                            "; burst {:.0} updates/s, write {:.0} us median",
                            x.rate_hz, x.write_us_median
                        )
                    });
                    println!(
                        "{:>6} {:>6.2}-{:<6.2} Hz: held-out max {:.2} %, closed loop max {:.3} %{} -> {}",
                        b.band.name,
                        b.band.lo_hz,
                        b.band.hi_hz,
                        b.max_heldout_error * 100.0,
                        b.max_train_error * 100.0,
                        burst.unwrap_or_default(),
                        if b.functional_pass { "PASS" } else { "FAIL" }
                    );
                }
                println!("functional: {}", rep.functional_verdict);
                println!("fidelity:   {}", rep.fidelity_verdict);
                println!("report: {}", out.display());
            }
            ExperimentCmd::WholeBrain {
                out,
                seed,
                device_seeds,
                threads,
                pinned,
            } => {
                let cfg = whole_brain::WbExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    harness: !pinned,
                };
                let bio = aarnn_rust::config::AarnnBioParams::default();
                let rep =
                    whole_brain::run(&bio, &device.model, &cfg, &mut |m| eprintln!("[ames] {m}"))?;
                let md = whole_brain::summary(&rep);
                std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                util::write_json(&out.join("report.json"), &rep)?;
                util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                print!("{md}");
            }
            ExperimentCmd::TimeMultiplex {
                out,
                seed,
                device_seeds,
                threads,
                k_max,
                kernels,
                from_report,
            } => {
                let kernels = if kernels.is_empty() {
                    TmKernel::ALL.to_vec()
                } else {
                    kernels
                        .iter()
                        .map(|k| {
                            TmKernel::from_name(k).ok_or_else(|| {
                                AmesError::invalid(format!(
                                    "unknown kernel {k}; one of: {}",
                                    TmKernel::ALL.map(TmKernel::name).join(", ")
                                ))
                            })
                        })
                        .collect::<Result<_>>()?
                };
                let cfg = TmExperimentConfig {
                    seed,
                    device_seeds,
                    threads,
                    kernels,
                    k_max,
                };
                let rep: time_multiplex::TmReport = match from_report {
                    Some(p) => {
                        let saved: time_multiplex::TmReport = util::read_json(&p, 64 << 20)?;
                        if saved.device != device.model.name {
                            return Err(AmesError::invalid(format!(
                                "the report is for {}, not {}",
                                saved.device, device.model.name
                            )));
                        }
                        time_multiplex::analyse(&device.model, saved.hosts, saved.sweeps)
                    }
                    None => {
                        let bio = aarnn_rust::config::AarnnBioParams::default();
                        time_multiplex::run(&bio, &device.model, &cfg, &mut |m| {
                            eprintln!("[ames] {m}")
                        })?
                    }
                };
                let md = time_multiplex::summary(&rep);
                if let Some(out) = out {
                    std::fs::create_dir_all(&out).map_err(|e| AmesError::io(&out, e))?;
                    util::write_json(&out.join("report.json"), &rep)?;
                    util::atomic_write(&out.join("summary.md"), md.as_bytes())?;
                }
                print!("{md}");
            }
        },
        Cmd::Registry { root, op } => {
            let reg = Registry::open(root)?;
            match op {
                RegistryOp::List => print_json(&reg.index()?)?,
                RegistryOp::Verify => {
                    let v = reg.verify_all()?;
                    let bad = v.iter().filter(|x| !x.1).count();
                    print_json(&v)?;
                    if bad > 0 {
                        return Err(AmesError::Registry(format!("{bad} record(s) failed")));
                    }
                }
                RegistryOp::Show { id } => print_json(&reg.get(&id)?)?,
                RegistryOp::RebuildIndex => print_json(&reg.rebuild_index()?)?,
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(AmesError::Cancelled) => {
            eprintln!("ames: cancelled; rerun the same command to resume from the last checkpoint");
            ExitCode::from(130)
        }
        Err(e) => {
            eprintln!("ames: {e}");
            ExitCode::FAILURE
        }
    }
}
