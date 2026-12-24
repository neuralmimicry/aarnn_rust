// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The experiment spec: what a customer asks AARNN to run.
//!
//! The shape follows OBI's simulation "scan config" (named blocks of neuron
//! sets, timestamps, stimuli, recordings and manipulations, where any number
//! may be a list that becomes a scan axis), with AARNN's own pieces added:
//! network references to the caller's networks and templates, a fidelity
//! (AARNN depth) policy that can only keep or raise biological detail, a
//! development period in which growth stays on, neuromodulators,
//! topology classes per species and an embodiment block.
//!
//! Every struct rejects unknown fields. A model that slips in a field such
//! as `growth_enabled: false` gets a schema error, not a silently simplified
//! run.

use crate::scan::{CollectScans, Scan, ScanRef, ScanType};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version string of this spec format.
pub const SCHEMA_VERSION: &str = "aarnn.experiment/v1";

fn schema_version() -> String {
    SCHEMA_VERSION.to_string()
}

fn zero() -> Scan<f64> {
    Scan::One(0.0)
}

fn default_voltage_dt() -> Scan<f64> {
    Scan::One(1.0)
}

fn default_trace_neurons() -> u32 {
    64
}

fn default_bin() -> Scan<f64> {
    Scan::One(10.0)
}

fn default_max_rate() -> Scan<f64> {
    Scan::One(200.0)
}

/// A complete experiment (or a campaign of runs, when any value is a list).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "AARNN experiment")]
pub struct ExperimentSpec {
    /// Format version; `aarnn.experiment/v1`.
    #[serde(default = "schema_version")]
    #[schemars(transform = h_elem!("constant"))]
    pub schema_version: String,
    #[schemars(transform = h_block!("block_info", "Setup", 0))]
    pub info: Info,
    /// `grid` runs every combination of listed values; `coupled` runs the
    /// n-th values together.
    #[serde(default)]
    #[schemars(transform = h_elem!("string_selection"))]
    pub scan_type: ScanType,
    #[schemars(transform = h_block!("block_single", "Setup", 0))]
    pub initialise: Initialise,
    /// Named groups of neurons that stimuli, recordings and manipulations
    /// target.
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Circuit", 1))]
    pub neuron_sets: BTreeMap<String, NeuronSet>,
    /// Named stimulus timings.
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Stimuli", 2))]
    pub timestamps: BTreeMap<String, Timestamps>,
    /// Named random distributions (per-neuron heterogeneity).
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Stimuli", 2))]
    pub distributions: BTreeMap<String, Distribution>,
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Stimuli", 2))]
    pub stimuli: BTreeMap<String, Stimulus>,
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Recordings", 3))]
    pub recordings: BTreeMap<String, Recording>,
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Manipulations", 4))]
    pub synaptic_manipulations: BTreeMap<String, SynapticManipulation>,
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Manipulations", 4))]
    pub neuronal_manipulations: BTreeMap<String, NeuronalManipulation>,
    /// Run the network in a robot body (Webots or MuJoCo).
    #[serde(default)]
    #[schemars(transform = h_block!("block_single", "Embodiment", 5))]
    pub embodiment: Option<Embodiment>,
    /// Analyses computed from the recordings when the runs finish.
    #[serde(default)]
    #[schemars(transform = h_block!("block_dictionary", "Analysis", 6))]
    pub analyses: BTreeMap<String, Analysis>,
}

impl CollectScans for ExperimentSpec {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        self.initialise
            .collect_scans(&format!("{path}/initialise"), out);
        self.neuron_sets
            .collect_scans(&format!("{path}/neuron_sets"), out);
        self.timestamps
            .collect_scans(&format!("{path}/timestamps"), out);
        self.distributions
            .collect_scans(&format!("{path}/distributions"), out);
        self.stimuli.collect_scans(&format!("{path}/stimuli"), out);
        self.recordings
            .collect_scans(&format!("{path}/recordings"), out);
        self.synaptic_manipulations
            .collect_scans(&format!("{path}/synaptic_manipulations"), out);
        self.neuronal_manipulations
            .collect_scans(&format!("{path}/neuronal_manipulations"), out);
        self.embodiment
            .collect_scans(&format!("{path}/embodiment"), out);
        self.analyses
            .collect_scans(&format!("{path}/analyses"), out);
    }
}

/// Title and purpose, for the logbook.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Info {
    #[schemars(length(min = 1, max = 200), transform = h_elem!("string_input"))]
    pub title: String,
    #[serde(default)]
    #[schemars(length(max = 4000), transform = h_elem!("text_area"))]
    pub description: String,
    /// What the experiment is expected to show.
    #[serde(default)]
    #[schemars(length(max = 4000), transform = h_elem!("text_area"))]
    pub hypothesis: Option<String>,
    #[serde(default)]
    #[schemars(transform = h_elem!("string_list_input"))]
    pub tags: Vec<String>,
}

/// Network, length, seed and fidelity of every run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Initialise {
    /// The network to run. Runs use a private copy: the source network is
    /// never changed.
    #[schemars(transform = h_elem!("network_selector"))]
    pub network: NetworkRef,
    /// Simulated time of each run.
    #[schemars(transform = h_sweep!(DURATION_MS, "ms"))]
    pub duration_ms: Scan<f64>,
    /// Development before the experiment starts: the copy runs without
    /// stimuli and keeps growing and pruning (growth is always on).
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(DEVELOPMENT_MS, "ms"))]
    pub development_ms: Scan<f64>,
    /// Seed of every random process in the run (stimulus noise, Poisson
    /// trains, sampling). A list gives replicate runs.
    #[serde(default)]
    #[schemars(transform = h_isweep!(SEED, "count"))]
    pub random_seed: Scan<u64>,
    /// Integration step. Defaults to the network's own step.
    #[serde(default)]
    #[schemars(transform = h_sweep!(DT_MS, "ms"))]
    pub dt_ms: Option<Scan<f64>>,
    /// Starting membrane potential of every neuron. Defaults to the
    /// network's resting state.
    #[serde(default)]
    #[schemars(transform = h_sweep!(V_INIT_MV, "mV"))]
    pub v_init_mv: Option<Scan<f64>>,
    /// Membrane capacitance used to turn injected current into voltage
    /// change. Defaults to 100 pF (Izhikevich 2007, regular spiking).
    #[serde(default)]
    #[schemars(transform = h_sweep!(CAPACITANCE_PF, "pF"))]
    pub membrane_capacitance_pf: Option<Scan<f64>>,
    #[serde(default)]
    pub fidelity: Fidelity,
    /// Starting neuromodulator levels. Unset levels keep the network's own.
    #[serde(default)]
    pub neuromodulators: NeuromodulatorLevels,
}

crate::collect_scans_struct!(Initialise {
    duration_ms,
    development_ms,
    random_seed,
    dt_ms,
    v_init_mv,
    membrane_capacitance_pf,
    neuromodulators,
});

/// Which network a run copies.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkRef {
    /// One of the caller's own networks (runtime workspace).
    Workspace {
        #[schemars(length(min = 1, max = 128))]
        workspace_id: String,
    },
    /// A network built from the model library, e.g. `single_cell` or
    /// `celegans_connectome`.
    Template {
        #[schemars(length(min = 1, max = 64))]
        template: String,
        /// Template-specific neuron type or preset (for example the
        /// Izhikevich preset of a single-cell template).
        #[serde(default)]
        variant: Option<String>,
    },
    /// A network the caller imported (SONATA or connectome import).
    Imported {
        #[schemars(length(min = 1, max = 128))]
        import_id: String,
    },
}

/// Biological detail of the run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fidelity {
    /// AARNN depth tier. Unset keeps the network's own depth; a value may
    /// only keep or raise it (runs never simplify a network).
    #[serde(default)]
    #[schemars(transform = h_int!(AARNN_DEPTH, "tier"))]
    pub aarnn_depth: Option<u8>,
    #[serde(default)]
    #[schemars(transform = h_elem!("string_selection"))]
    pub numerical_profile: NumericalProfile,
}

/// How kernels are evaluated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NumericalProfile {
    /// CPU reference kernels (bit-exact `libm` maths).
    #[default]
    Reference,
    /// GPU kernels where they are certified to match the reference; CPU
    /// elsewhere.
    GpuWhereCertified,
}

/// Starting neuromodulator levels (0 to 1).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NeuromodulatorLevels {
    #[serde(default)]
    #[schemars(transform = h_sweep!(NEUROMOD_LEVEL, "fraction"))]
    pub dopamine: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(NEUROMOD_LEVEL, "fraction"))]
    pub acetylcholine: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(NEUROMOD_LEVEL, "fraction"))]
    pub serotonin: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(NEUROMOD_LEVEL, "fraction"))]
    pub noradrenaline: Option<Scan<f64>>,
}

crate::collect_scans_struct!(NeuromodulatorLevels {
    dopamine,
    acetylcholine,
    serotonin,
    noradrenaline,
});

/// A neuromodulator carried by volume transmission.
#[derive(
    Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Hash, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Neuromodulator {
    Dopamine,
    Acetylcholine,
    Serotonin,
    Noradrenaline,
}

// ---------------------------------------------------------------------------
// Neuron sets
// ---------------------------------------------------------------------------

/// The populations of an AARNN network.
#[derive(
    Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Hash, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PopulationKind {
    /// Afferent (sensory) neurons; they receive spike input.
    Sensory,
    /// Interneurons, layer by layer.
    Hidden,
    /// Efferent (motor / output) neurons.
    Output,
}

/// Random subsampling of a set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sampling {
    /// Percentage of the set's neurons to keep.
    #[serde(default)]
    #[schemars(transform = h_sweep!(PERCENT, "%"))]
    pub sample_percentage: Option<Scan<f64>>,
    /// Seed of the subsample (separate from the run seed so a sample stays
    /// fixed across replicates).
    #[serde(default)]
    pub sample_seed: Option<u64>,
}

crate::collect_scans_struct!(Sampling { sample_percentage });

/// A neuron set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NeuronSet {
    /// Every neuron of the network.
    All(AllNeurons),
    /// One population, optionally one hidden layer.
    Population(PopulationSet),
    /// Explicit neurons by index within a population.
    Ids(IdSet),
    /// Neurons whose label matches: cell type, brain region or sensory
    /// modality (labels come from the network or its import).
    Property(PropertySet),
    /// Neurons of given morphological topology classes (for example the
    /// unipolar neurons of an insect network).
    TopologyClass(TopologyClassSet),
    /// A named node set defined by the network (for example a SONATA node
    /// set such as `sugar` or `MN9`).
    Predefined(PredefinedSet),
    /// Union, intersection or difference of other sets.
    Combined(CombinedSet),
}

crate::collect_scans_enum!(NeuronSet {
    All,
    Population,
    Ids,
    Property,
    TopologyClass,
    Predefined,
    Combined,
});

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AllNeurons {
    #[serde(default)]
    pub sampling: Sampling,
}
crate::collect_scans_struct!(AllNeurons { sampling });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PopulationSet {
    #[schemars(transform = h_elem!("string_selection"))]
    pub population: PopulationKind,
    /// Hidden layer (0-based); unset means every layer.
    #[serde(default)]
    pub layer: Option<u32>,
    #[serde(default)]
    pub sampling: Sampling,
}
crate::collect_scans_struct!(PopulationSet { sampling });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdSet {
    #[schemars(transform = h_elem!("string_selection"))]
    pub population: PopulationKind,
    /// Hidden layer the indices count within; unset counts across all
    /// hidden layers in order.
    #[serde(default)]
    pub layer: Option<u32>,
    #[schemars(length(min = 1, max = 1_000_000), transform = h_elem!("neuron_ids"))]
    pub ids: Vec<u32>,
}
crate::collect_scans_struct!(IdSet {});

/// Which label a property set matches.
#[derive(
    Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Hash, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NeuronProperty {
    /// Cell type (for example `MN9` or `L5_TPC`).
    CellType,
    /// Brain region or neuropil.
    Region,
    /// Sensory modality of afferents (for example `sugar`, `light`).
    Modality,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PropertySet {
    #[schemars(transform = h_elem!("string_selection"))]
    pub property: NeuronProperty,
    /// Labels to match (any of them; case-insensitive).
    #[schemars(length(min = 1, max = 256), transform = h_elem!("string_list_input"))]
    pub values: Vec<String>,
    #[serde(default)]
    pub sampling: Sampling,
}
crate::collect_scans_struct!(PropertySet { sampling });

/// Morphological topology classes (how soma, dendrites and axon are
/// arranged), which differ between species.
#[derive(
    Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Hash, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TopologyClass {
    /// Several dendrites and one axon at the soma (most vertebrate neurons).
    Multipolar,
    /// One neurite; the soma sits off the signalling path (insect neurons).
    Unipolar,
    /// One process splitting into peripheral and central branches (dorsal
    /// root ganglion).
    PseudoUnipolar,
    /// One dendrite and one axon on opposite poles (retinal bipolar cells).
    Bipolar,
    /// No distinct axon (some amacrine cells).
    Anaxonal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TopologyClassSet {
    #[schemars(length(min = 1, max = 5))]
    pub classes: Vec<TopologyClass>,
    #[serde(default)]
    pub sampling: Sampling,
}
crate::collect_scans_struct!(TopologyClassSet { sampling });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PredefinedSet {
    #[schemars(length(min = 1, max = 128))]
    pub node_set: String,
    #[serde(default)]
    pub sampling: Sampling,
}
crate::collect_scans_struct!(PredefinedSet { sampling });

/// How a combined set joins its members.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetOperation {
    Union,
    Intersection,
    /// The first set minus all the others.
    Difference,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CombinedSet {
    #[schemars(transform = h_elem!("string_selection"))]
    pub operation: SetOperation,
    /// Names of other neuron sets.
    #[schemars(length(min = 1, max = 32), transform = h_elem!("neuron_set_combination"))]
    pub sets: Vec<String>,
}
crate::collect_scans_struct!(CombinedSet {});

// ---------------------------------------------------------------------------
// Timestamps and distributions
// ---------------------------------------------------------------------------

/// When stimuli start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Timestamps {
    /// One start time.
    Single(SingleTimestamp),
    /// Repeated at a fixed interval.
    Regular(RegularTimestamps),
    /// An explicit list.
    Explicit(ExplicitTimestamps),
}
crate::collect_scans_enum!(Timestamps {
    Single,
    Regular,
    Explicit
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SingleTimestamp {
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub start_time_ms: Scan<f64>,
}
crate::collect_scans_struct!(SingleTimestamp { start_time_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegularTimestamps {
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub start_time_ms: Scan<f64>,
    #[schemars(transform = h_sweep!(INTERVAL_MS, "ms"))]
    pub interval_ms: Scan<f64>,
    #[schemars(transform = h_isweep!(REPETITIONS, "count"))]
    pub number_of_repetitions: Scan<u32>,
}
crate::collect_scans_struct!(RegularTimestamps {
    start_time_ms,
    interval_ms,
    number_of_repetitions,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplicitTimestamps {
    #[schemars(length(min = 1, max = 100_000), transform = h_floats!(TIME_MS, "ms"))]
    pub times_ms: Vec<f64>,
}
crate::collect_scans_struct!(ExplicitTimestamps {});

/// A random distribution, sampled once per neuron.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Distribution {
    Constant {
        #[schemars(transform = h_sweep!(DIST_ANY, "value"))]
        value: Scan<f64>,
    },
    Uniform {
        #[schemars(transform = h_sweep!(DIST_ANY, "value"))]
        low: Scan<f64>,
        #[schemars(transform = h_sweep!(DIST_ANY, "value"))]
        high: Scan<f64>,
    },
    Normal {
        #[schemars(transform = h_sweep!(DIST_ANY, "value"))]
        mean: Scan<f64>,
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        sd: Scan<f64>,
    },
    /// Log-normal with the given mean and standard deviation of the value
    /// itself (not of its logarithm).
    LogNormal {
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        mean: Scan<f64>,
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        sd: Scan<f64>,
    },
    Gamma {
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        shape: Scan<f64>,
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        scale: Scan<f64>,
    },
    Exponential {
        #[schemars(transform = h_sweep!(DIST_POSITIVE, "value"))]
        mean: Scan<f64>,
    },
}

impl CollectScans for Distribution {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        let field = |name: &str, scan: &'a mut Scan<f64>, out: &mut Vec<ScanRef<'a>>| {
            scan.collect_scans(&format!("{path}/{name}"), out)
        };
        match self {
            Self::Constant { value } => field("value", value, out),
            Self::Uniform { low, high } => {
                field("low", low, out);
                field("high", high, out);
            }
            Self::Normal { mean, sd } | Self::LogNormal { mean, sd } => {
                field("mean", mean, out);
                field("sd", sd, out);
            }
            Self::Gamma { shape, scale } => {
                field("shape", shape, out);
                field("scale", scale, out);
            }
            Self::Exponential { mean } => field("mean", mean, out),
        }
    }
}

// ---------------------------------------------------------------------------
// Stimuli
// ---------------------------------------------------------------------------

/// Where and when a stimulus is applied. Every stimulus carries one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    /// Neuron set the stimulus acts on.
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub targeted: String,
    /// Timestamps the stimulus starts at.
    #[schemars(transform = h_ref!("timestamps"))]
    pub timestamps: String,
    /// Shift from each timestamp.
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(OFFSET_MS, "ms"))]
    pub timestamp_offset_ms: Scan<f64>,
    /// Length of each application.
    #[schemars(transform = h_sweep!(STIM_DURATION_MS, "ms"))]
    pub duration_ms: Scan<f64>,
}
crate::collect_scans_struct!(Delivery {
    timestamp_offset_ms,
    duration_ms,
});

/// A stimulus. Currents are injected into the membrane (current clamp);
/// spike inputs make the targeted neurons fire at generated times
/// (afferents through their sensory channel, other neurons at the spike
/// initiation zone).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Stimulus {
    /// Step current.
    ConstantCurrent(ConstantCurrent),
    /// Ramp from one amplitude to another.
    LinearCurrent(LinearCurrent),
    /// Square pulses at a frequency.
    PulseCurrent(PulseCurrent),
    /// Sinusoidal current.
    SinusoidalCurrent(SinusoidalCurrent),
    /// Gaussian noise; with `tau_ms` an Ornstein-Uhlenbeck process.
    NoiseCurrent(NoiseCurrent),
    /// Step current relative to each neuron's rheobase.
    RelativeConstantCurrent(RelativeConstantCurrent),
    /// Ramp relative to each neuron's rheobase.
    RelativeLinearCurrent(RelativeLinearCurrent),
    /// Noise relative to each neuron's rheobase.
    RelativeNoiseCurrent(RelativeNoiseCurrent),
    /// Independent Poisson spike trains.
    PoissonSpikes(PoissonSpikes),
    /// Poisson trains whose rate follows a sine wave.
    SinusoidalPoissonSpikes(SinusoidalPoissonSpikes),
    /// Regular spike trains at a fixed frequency.
    RegularSpikes(RegularSpikes),
    /// One spike in every targeted neuron at each timestamp.
    SynchronousSpikes(SynchronousSpikes),
    /// Replay of given spike times.
    SpikeReplay(SpikeReplay),
    /// Rate-coded drive of the afferents of a sensory modality.
    SensoryDrive(SensoryDrive),
    /// Raises a neuromodulator level for a while (volume transmission).
    NeuromodulatorPulse(NeuromodulatorPulse),
}

crate::collect_scans_enum!(Stimulus {
    ConstantCurrent,
    LinearCurrent,
    PulseCurrent,
    SinusoidalCurrent,
    NoiseCurrent,
    RelativeConstantCurrent,
    RelativeLinearCurrent,
    RelativeNoiseCurrent,
    PoissonSpikes,
    SinusoidalPoissonSpikes,
    RegularSpikes,
    SynchronousSpikes,
    SpikeReplay,
    SensoryDrive,
    NeuromodulatorPulse,
});

impl Stimulus {
    /// The delivery block, when the stimulus has one.
    pub fn delivery(&self) -> Option<&Delivery> {
        Some(match self {
            Self::ConstantCurrent(s) => &s.delivery,
            Self::LinearCurrent(s) => &s.delivery,
            Self::PulseCurrent(s) => &s.delivery,
            Self::SinusoidalCurrent(s) => &s.delivery,
            Self::NoiseCurrent(s) => &s.delivery,
            Self::RelativeConstantCurrent(s) => &s.delivery,
            Self::RelativeLinearCurrent(s) => &s.delivery,
            Self::RelativeNoiseCurrent(s) => &s.delivery,
            Self::PoissonSpikes(s) => &s.delivery,
            Self::SinusoidalPoissonSpikes(s) => &s.delivery,
            Self::RegularSpikes(s) => &s.delivery,
            Self::SynchronousSpikes(s) => &s.delivery,
            Self::SpikeReplay(s) => &s.delivery,
            Self::SensoryDrive(s) => &s.delivery,
            Self::NeuromodulatorPulse(_) => return None,
        })
    }

    /// True for stimuli that inject membrane current.
    pub fn is_current(&self) -> bool {
        matches!(
            self,
            Self::ConstantCurrent(_)
                | Self::LinearCurrent(_)
                | Self::PulseCurrent(_)
                | Self::SinusoidalCurrent(_)
                | Self::NoiseCurrent(_)
                | Self::RelativeConstantCurrent(_)
                | Self::RelativeLinearCurrent(_)
                | Self::RelativeNoiseCurrent(_)
        )
    }

    /// The `type` tag as written in JSON.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ConstantCurrent(_) => "constant_current",
            Self::LinearCurrent(_) => "linear_current",
            Self::PulseCurrent(_) => "pulse_current",
            Self::SinusoidalCurrent(_) => "sinusoidal_current",
            Self::NoiseCurrent(_) => "noise_current",
            Self::RelativeConstantCurrent(_) => "relative_constant_current",
            Self::RelativeLinearCurrent(_) => "relative_linear_current",
            Self::RelativeNoiseCurrent(_) => "relative_noise_current",
            Self::PoissonSpikes(_) => "poisson_spikes",
            Self::SinusoidalPoissonSpikes(_) => "sinusoidal_poisson_spikes",
            Self::RegularSpikes(_) => "regular_spikes",
            Self::SynchronousSpikes(_) => "synchronous_spikes",
            Self::SpikeReplay(_) => "spike_replay",
            Self::SensoryDrive(_) => "sensory_drive",
            Self::NeuromodulatorPulse(_) => "neuromodulator_pulse",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConstantCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub amplitude_na: Scan<f64>,
    /// Optional per-neuron multiplier of the amplitude (a distribution
    /// name).
    #[serde(default)]
    #[schemars(transform = h_ref!("distributions"))]
    pub per_neuron_scale: Option<String>,
}
crate::collect_scans_struct!(ConstantCurrent {
    delivery,
    amplitude_na
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinearCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub start_amplitude_na: Scan<f64>,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub end_amplitude_na: Scan<f64>,
    #[serde(default)]
    #[schemars(transform = h_ref!("distributions"))]
    pub per_neuron_scale: Option<String>,
}
crate::collect_scans_struct!(LinearCurrent {
    delivery,
    start_amplitude_na,
    end_amplitude_na,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PulseCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub amplitude_na: Scan<f64>,
    #[schemars(transform = h_sweep!(PULSE_WIDTH_MS, "ms"))]
    pub width_ms: Scan<f64>,
    #[schemars(transform = h_sweep!(FREQUENCY_HZ, "Hz"))]
    pub frequency_hz: Scan<f64>,
    #[serde(default)]
    #[schemars(transform = h_ref!("distributions"))]
    pub per_neuron_scale: Option<String>,
}
crate::collect_scans_struct!(PulseCurrent {
    delivery,
    amplitude_na,
    width_ms,
    frequency_hz,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SinusoidalCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub amplitude_na: Scan<f64>,
    #[schemars(transform = h_sweep!(FREQUENCY_HZ, "Hz"))]
    pub frequency_hz: Scan<f64>,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub offset_na: Scan<f64>,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(PHASE_DEG, "deg"))]
    pub phase_deg: Scan<f64>,
}
crate::collect_scans_struct!(SinusoidalCurrent {
    delivery,
    amplitude_na,
    frequency_hz,
    offset_na,
    phase_deg,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoiseCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(CURRENT_NA, "nA"))]
    pub mean_na: Scan<f64>,
    #[schemars(transform = h_sweep!(CURRENT_SD_NA, "nA"))]
    pub sd_na: Scan<f64>,
    /// Correlation time. Unset gives white noise held for one step.
    #[serde(default)]
    #[schemars(transform = h_sweep!(TAU_MS, "ms"))]
    pub tau_ms: Option<Scan<f64>>,
}
crate::collect_scans_struct!(NoiseCurrent {
    delivery,
    mean_na,
    sd_na,
    tau_ms
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelativeConstantCurrent {
    pub delivery: Delivery,
    /// Amplitude as a percentage of each neuron's rheobase.
    #[schemars(transform = h_sweep!(RHEOBASE_PERCENT, "% rheobase"))]
    pub percentage_of_rheobase: Scan<f64>,
}
crate::collect_scans_struct!(RelativeConstantCurrent {
    delivery,
    percentage_of_rheobase,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelativeLinearCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(RHEOBASE_PERCENT, "% rheobase"))]
    pub start_percentage_of_rheobase: Scan<f64>,
    #[schemars(transform = h_sweep!(RHEOBASE_PERCENT, "% rheobase"))]
    pub end_percentage_of_rheobase: Scan<f64>,
}
crate::collect_scans_struct!(RelativeLinearCurrent {
    delivery,
    start_percentage_of_rheobase,
    end_percentage_of_rheobase,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelativeNoiseCurrent {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(RHEOBASE_PERCENT, "% rheobase"))]
    pub mean_percentage_of_rheobase: Scan<f64>,
    #[schemars(transform = h_sweep!(RHEOBASE_SD_PERCENT, "% rheobase"))]
    pub sd_percentage_of_rheobase: Scan<f64>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(TAU_MS, "ms"))]
    pub tau_ms: Option<Scan<f64>>,
}
crate::collect_scans_struct!(RelativeNoiseCurrent {
    delivery,
    mean_percentage_of_rheobase,
    sd_percentage_of_rheobase,
    tau_ms,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PoissonSpikes {
    pub delivery: Delivery,
    /// Mean rate of each neuron's train.
    #[schemars(transform = h_sweep!(RATE_HZ, "Hz"))]
    pub rate_hz: Scan<f64>,
}
crate::collect_scans_struct!(PoissonSpikes { delivery, rate_hz });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SinusoidalPoissonSpikes {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(RATE_HZ, "Hz"))]
    pub minimum_rate_hz: Scan<f64>,
    #[schemars(transform = h_sweep!(RATE_HZ, "Hz"))]
    pub maximum_rate_hz: Scan<f64>,
    /// Frequency of the rate modulation.
    #[schemars(transform = h_sweep!(FREQUENCY_HZ, "Hz"))]
    pub modulation_frequency_hz: Scan<f64>,
}
crate::collect_scans_struct!(SinusoidalPoissonSpikes {
    delivery,
    minimum_rate_hz,
    maximum_rate_hz,
    modulation_frequency_hz,
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegularSpikes {
    pub delivery: Delivery,
    #[schemars(transform = h_sweep!(RATE_HZ, "Hz"))]
    pub frequency_hz: Scan<f64>,
}
crate::collect_scans_struct!(RegularSpikes {
    delivery,
    frequency_hz
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SynchronousSpikes {
    pub delivery: Delivery,
}
crate::collect_scans_struct!(SynchronousSpikes { delivery });

/// One replayed spike: the neuron's position in the targeted set's
/// order, and its time after the stimulus start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaySpike {
    pub neuron: u32,
    #[schemars(transform = h_float!(TIME_MS, "ms"))]
    pub time_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpikeReplay {
    pub delivery: Delivery,
    #[schemars(length(min = 1, max = 100_000), transform = h_elem!("spike_train_list"))]
    pub spikes: Vec<ReplaySpike>,
}
crate::collect_scans_struct!(SpikeReplay { delivery });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SensoryDrive {
    /// Targeted afferents are narrowed to this modality's afferents.
    pub delivery: Delivery,
    #[schemars(length(min = 1, max = 64))]
    pub modality: String,
    /// Stimulus strength, 0 (none) to 1 (saturating).
    #[schemars(transform = h_sweep!(FRACTION, "fraction"))]
    pub intensity: Scan<f64>,
    /// Firing rate of an afferent at intensity 1.
    #[serde(default = "default_max_rate")]
    #[schemars(transform = h_sweep!(RATE_HZ, "Hz"))]
    pub max_rate_hz: Scan<f64>,
}
crate::collect_scans_struct!(SensoryDrive {
    delivery,
    intensity,
    max_rate_hz
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NeuromodulatorPulse {
    #[schemars(transform = h_elem!("string_selection"))]
    pub modulator: Neuromodulator,
    /// Level held during the pulse (0 to 1).
    #[schemars(transform = h_sweep!(NEUROMOD_LEVEL, "fraction"))]
    pub level: Scan<f64>,
    #[schemars(transform = h_ref!("timestamps"))]
    pub timestamps: String,
    #[schemars(transform = h_sweep!(STIM_DURATION_MS, "ms"))]
    pub duration_ms: Scan<f64>,
}
crate::collect_scans_struct!(NeuromodulatorPulse { level, duration_ms });

// ---------------------------------------------------------------------------
// Recordings
// ---------------------------------------------------------------------------

/// Synaptic receptor classes.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    PartialOrd,
    Ord,
    Hash,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Receptor {
    #[default]
    All,
    Ampa,
    Nmda,
    Gaba,
}

/// What to record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Recording {
    /// Spike times of every neuron in the set.
    Spikes(SpikeRecording),
    /// Membrane potential traces.
    Voltage(TraceRecording),
    /// Synaptic receptor state traces.
    SynapticCurrent(SynapticRecording),
    /// Global neuromodulator levels.
    Neuromodulators(NeuromodulatorRecording),
    /// Population firing rate in time bins.
    PopulationRate(RateRecording),
    /// Robot sensor and actuator channels (embodied runs).
    RobotTelemetry(TelemetryRecording),
}
crate::collect_scans_enum!(Recording {
    Spikes,
    Voltage,
    SynapticCurrent,
    Neuromodulators,
    PopulationRate,
    RobotTelemetry,
});

impl Recording {
    pub fn neuron_set(&self) -> Option<&str> {
        match self {
            Self::Spikes(r) => Some(&r.neuron_set),
            Self::Voltage(r) => Some(&r.neuron_set),
            Self::SynapticCurrent(r) => Some(&r.neuron_set),
            Self::PopulationRate(r) => Some(&r.neuron_set),
            Self::Neuromodulators(_) | Self::RobotTelemetry(_) => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Spikes(_) => "spikes",
            Self::Voltage(_) => "voltage",
            Self::SynapticCurrent(_) => "synaptic_current",
            Self::Neuromodulators(_) => "neuromodulators",
            Self::PopulationRate(_) => "population_rate",
            Self::RobotTelemetry(_) => "robot_telemetry",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpikeRecording {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
}
crate::collect_scans_struct!(SpikeRecording {});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceRecording {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    /// Sampling interval.
    #[serde(default = "default_voltage_dt")]
    #[schemars(transform = h_sweep!(RECORD_DT_MS, "ms"))]
    pub dt_ms: Scan<f64>,
    /// At most this many neurons are traced (the first ones of the set).
    #[serde(default = "default_trace_neurons")]
    #[schemars(range(min = 1, max = 4096))]
    pub max_neurons: u32,
}
crate::collect_scans_struct!(TraceRecording { dt_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SynapticRecording {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    #[serde(default)]
    #[schemars(transform = h_elem!("string_selection"))]
    pub receptor: Receptor,
    #[serde(default = "default_voltage_dt")]
    #[schemars(transform = h_sweep!(RECORD_DT_MS, "ms"))]
    pub dt_ms: Scan<f64>,
    #[serde(default = "default_trace_neurons")]
    #[schemars(range(min = 1, max = 4096))]
    pub max_neurons: u32,
}
crate::collect_scans_struct!(SynapticRecording { dt_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NeuromodulatorRecording {
    #[serde(default = "default_voltage_dt")]
    #[schemars(transform = h_sweep!(RECORD_DT_MS, "ms"))]
    pub dt_ms: Scan<f64>,
}
crate::collect_scans_struct!(NeuromodulatorRecording { dt_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RateRecording {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    #[serde(default = "default_bin")]
    #[schemars(transform = h_sweep!(BIN_MS, "ms"))]
    pub bin_ms: Scan<f64>,
}
crate::collect_scans_struct!(RateRecording { bin_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelemetryRecording {
    /// Device names (for example `LFoot/Bumper/Left`); empty records all.
    #[serde(default)]
    #[schemars(transform = h_elem!("string_list_input"))]
    pub channels: Vec<String>,
    #[serde(default = "default_voltage_dt")]
    #[schemars(transform = h_sweep!(RECORD_DT_MS, "ms"))]
    pub dt_ms: Scan<f64>,
}
crate::collect_scans_struct!(TelemetryRecording { dt_ms });

// ---------------------------------------------------------------------------
// Manipulations
// ---------------------------------------------------------------------------

/// A change to synapses between two sets, applied from a time on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SynapticManipulation {
    /// Multiply existing synaptic weights (plasticity keeps acting on the
    /// scaled weights).
    ScaleWeights(ScaleWeights),
    /// Remove the connections (weight factor 0).
    Disconnect(Disconnect),
    /// Block a fraction of a receptor's conductance in the targets
    /// (pharmacology, e.g. APV on NMDA receptors).
    ReceptorBlock(ReceptorBlock),
}
crate::collect_scans_enum!(SynapticManipulation {
    ScaleWeights,
    Disconnect,
    ReceptorBlock
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScaleWeights {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub source_neuron_set: String,
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub target_neuron_set: String,
    #[schemars(transform = h_sweep!(WEIGHT_FACTOR, "factor"))]
    pub factor: Scan<f64>,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub from_time_ms: Scan<f64>,
}
crate::collect_scans_struct!(ScaleWeights {
    factor,
    from_time_ms
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Disconnect {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub source_neuron_set: String,
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub target_neuron_set: String,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub from_time_ms: Scan<f64>,
}
crate::collect_scans_struct!(Disconnect { from_time_ms });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceptorBlock {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    #[schemars(transform = h_elem!("string_selection"))]
    pub receptor: Receptor,
    #[schemars(transform = h_sweep!(FRACTION, "fraction"))]
    pub fraction_blocked: Scan<f64>,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub from_time_ms: Scan<f64>,
}
crate::collect_scans_struct!(ReceptorBlock {
    fraction_blocked,
    from_time_ms
});

/// A change to neurons themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NeuronalManipulation {
    /// Hold the neurons hyperpolarised so they cannot fire (as with an
    /// inhibitory opsin), between two times.
    Silence(Silence),
    /// Shift the firing threshold (intrinsic excitability). Homeostasis
    /// keeps acting from the shifted value.
    ThresholdOffset(ThresholdOffset),
}
crate::collect_scans_enum!(NeuronalManipulation {
    Silence,
    ThresholdOffset
});

impl NeuronalManipulation {
    pub fn neuron_set(&self) -> &str {
        match self {
            Self::Silence(m) => &m.neuron_set,
            Self::ThresholdOffset(m) => &m.neuron_set,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Silence {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    #[serde(default = "zero")]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub from_time_ms: Scan<f64>,
    /// End of silencing; unset silences to the end of the run.
    #[serde(default)]
    #[schemars(transform = h_sweep!(TIME_MS, "ms"))]
    pub to_time_ms: Option<Scan<f64>>,
}
crate::collect_scans_struct!(Silence {
    from_time_ms,
    to_time_ms
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThresholdOffset {
    #[schemars(transform = h_ref!("neuron_sets"))]
    pub neuron_set: String,
    #[schemars(transform = h_sweep!(THRESHOLD_OFFSET_MV, "mV"))]
    pub offset_mv: Scan<f64>,
}
crate::collect_scans_struct!(ThresholdOffset { offset_mv });

// ---------------------------------------------------------------------------
// Embodiment
// ---------------------------------------------------------------------------

/// Where the body lives: a physics engine, or the real robot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmbodimentEngine {
    Webots,
    Mujoco,
    Unreal,
    Unity,
    Isaac,
    /// The physical Freenove hexapod, through its robot bridge. Never
    /// automatic: each session needs a fresh human approval, and the
    /// bridge's own arm/disarm and emergency stop apply on top.
    RealHexapod,
}

impl EmbodimentEngine {
    pub fn is_physical(self) -> bool {
        matches!(self, Self::RealHexapod)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webots => "webots",
            Self::Mujoco => "mujoco",
            Self::Unreal => "unreal",
            Self::Unity => "unity",
            Self::Isaac => "isaac",
            Self::RealHexapod => "real_hexapod",
        }
    }
}

/// How network and body are coupled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmbodimentMode {
    /// Sensors drive the network and motor neurons drive the actuators.
    #[default]
    ClosedLoop,
    /// The body holds a supported stand; motor neurons act only within the
    /// stand envelope the body controller allows.
    Stand,
    /// Sensors drive the network; motor output is recorded, not actuated.
    ObserveOnly,
}

/// A behavioural measure of an embodied run.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BehaviourMetric {
    /// Path length of the body centre (m).
    DistanceTravelled,
    /// Net displacement from the start (m).
    Displacement,
    /// Mean forward speed (m/s).
    MeanSpeed,
    /// Regularity of the stepping cycle (1 = perfectly periodic).
    GaitRegularity,
    /// Number of falls.
    Falls,
    /// Food items reached (or time at food, for continuous sources).
    FoodFound,
    /// Recovered upright after a fall or from the start pose.
    GetUpSuccess,
    /// Chemotaxis index toward an attractant (-1 to 1).
    ChemotaxisIndex,
    /// Collisions with obstacles or walls.
    Collisions,
    /// Mechanical energy used by the actuators (J).
    EnergyUsed,
}

/// Start pose of the body, for example to test getting up from any angle.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartPose {
    #[serde(default)]
    #[schemars(transform = h_sweep!(POSITION_M, "m"))]
    pub x_m: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(POSITION_M, "m"))]
    pub y_m: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(PHASE_DEG, "deg"))]
    pub heading_deg: Option<Scan<f64>>,
    /// Roll from upright (180 = on its back).
    #[serde(default)]
    #[schemars(transform = h_sweep!(PHASE_DEG, "deg"))]
    pub roll_deg: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_sweep!(PHASE_DEG, "deg"))]
    pub pitch_deg: Option<Scan<f64>>,
}
crate::collect_scans_struct!(StartPose {
    x_m,
    y_m,
    heading_deg,
    roll_deg,
    pitch_deg,
});

/// Run the network in a body. Customer runs get their own body instance;
/// the shared brain's robots and the NAO link are never used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Embodiment {
    #[schemars(transform = h_elem!("string_selection"))]
    pub engine: EmbodimentEngine,
    /// Body profile id from the embodiment registry (for example
    /// `celegans`, `drosophila_banc`, `hexapod`, `nao`, `zebrafish`).
    #[schemars(length(min = 1, max = 64), transform = h_elem!("body_selector"))]
    pub body: String,
    /// World or arena (for example `flat_ground`, `chemotaxis_plate`,
    /// `hexapod_neuroworld`).
    #[schemars(length(min = 1, max = 64))]
    pub world: String,
    /// Length of the embodied episode. Unset uses the run duration.
    #[serde(default)]
    #[schemars(transform = h_sweep!(DURATION_MS, "ms"))]
    pub duration_ms: Option<Scan<f64>>,
    #[serde(default)]
    #[schemars(transform = h_elem!("string_selection"))]
    pub mode: EmbodimentMode,
    #[serde(default)]
    pub start_pose: StartPose,
    /// Simulation speed relative to real time (ignored on the real robot,
    /// which always runs at 1).
    #[serde(default)]
    #[schemars(transform = h_sweep!(REAL_TIME_FACTOR, "x"))]
    pub real_time_factor: Option<Scan<f64>>,
    /// Behavioural measures to compute.
    #[serde(default)]
    #[schemars(transform = h_elem!("string_list_selection"))]
    pub metrics: Vec<BehaviourMetric>,
}
crate::collect_scans_struct!(Embodiment {
    duration_ms,
    start_pose,
    real_time_factor,
});

// ---------------------------------------------------------------------------
// Analyses
// ---------------------------------------------------------------------------

/// A time window within a run.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Window {
    #[schemars(transform = h_float!(TIME_MS, "ms"))]
    pub start_ms: f64,
    #[schemars(transform = h_float!(TIME_MS, "ms"))]
    pub end_ms: f64,
}

/// What a scan curve measures in each run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurveMeasure {
    /// Mean firing rate (an F-I curve when the axis is a current).
    MeanRate,
    /// Spike count.
    SpikeCount,
    /// Mean membrane potential in the window (an I-V curve when the axis
    /// is a current).
    SteadyStateVoltage,
}

/// An analysis of the recordings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Analysis {
    /// Per-neuron and mean firing rates.
    FiringRates(RecordingAnalysis),
    /// Interspike interval statistics (mean, CV).
    IsiStatistics(RecordingAnalysis),
    /// Peri-stimulus time histogram aligned to a timestamps block.
    Psth(PsthAnalysis),
    /// A measure plotted against a scan axis (F-I or I-V curve).
    ScanCurve(ScanCurveAnalysis),
    /// Rates in a response window compared with a baseline window.
    ResponseComparison(ResponseComparison),
    /// Mean, peak and time course of neuromodulator levels.
    NeuromodulatorSummary(RecordingAnalysis),
}
crate::collect_scans_enum!(Analysis {
    FiringRates,
    IsiStatistics,
    Psth,
    ScanCurve,
    ResponseComparison,
    NeuromodulatorSummary,
});

impl Analysis {
    pub fn recording(&self) -> &str {
        match self {
            Self::FiringRates(a) | Self::IsiStatistics(a) | Self::NeuromodulatorSummary(a) => {
                &a.recording
            }
            Self::Psth(a) => &a.recording,
            Self::ScanCurve(a) => &a.recording,
            Self::ResponseComparison(a) => &a.recording,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::FiringRates(_) => "firing_rates",
            Self::IsiStatistics(_) => "isi_statistics",
            Self::Psth(_) => "psth",
            Self::ScanCurve(_) => "scan_curve",
            Self::ResponseComparison(_) => "response_comparison",
            Self::NeuromodulatorSummary(_) => "neuromodulator_summary",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordingAnalysis {
    #[schemars(transform = h_ref!("recordings"))]
    pub recording: String,
}
crate::collect_scans_struct!(RecordingAnalysis {});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PsthAnalysis {
    #[schemars(transform = h_ref!("recordings"))]
    pub recording: String,
    #[schemars(transform = h_ref!("timestamps"))]
    pub align_to: String,
    #[serde(default = "default_bin")]
    #[schemars(transform = h_float!(BIN_MS, "ms"))]
    pub bin_ms: Scan<f64>,
    /// Window around each timestamp.
    pub window: Window,
}
crate::collect_scans_struct!(PsthAnalysis {});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanCurveAnalysis {
    #[schemars(transform = h_ref!("recordings"))]
    pub recording: String,
    #[schemars(transform = h_elem!("string_selection"))]
    pub measure: CurveMeasure,
    /// JSON pointer of the scan axis for x, e.g.
    /// `/stimuli/step/amplitude_na`. Unset uses the only axis.
    #[serde(default)]
    pub axis: Option<String>,
    /// Measurement window; unset uses the whole run.
    #[serde(default)]
    pub window: Option<Window>,
}
crate::collect_scans_struct!(ScanCurveAnalysis {});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResponseComparison {
    #[schemars(transform = h_ref!("recordings"))]
    pub recording: String,
    pub baseline: Window,
    pub response: Window,
}
crate::collect_scans_struct!(ResponseComparison {});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn internally_tagged_blocks_reject_unknown_fields() {
        let ok: Stimulus = serde_json::from_value(json!({
            "type": "poisson_spikes",
            "delivery": {"targeted": "sugar", "timestamps": "start", "duration_ms": 500},
            "rate_hz": [50, 150]
        }))
        .unwrap();
        assert_eq!(ok.kind(), "poisson_spikes");
        let injected = serde_json::from_value::<Stimulus>(json!({
            "type": "poisson_spikes",
            "delivery": {"targeted": "sugar", "timestamps": "start", "duration_ms": 500},
            "rate_hz": 50,
            "growth_enabled": false
        }));
        assert!(injected.is_err());
        let initialise = serde_json::from_value::<Initialise>(json!({
            "network": {"kind": "template", "template": "single_cell"},
            "duration_ms": 100,
            "growth_enabled": false
        }));
        assert!(initialise.is_err());
        let network = serde_json::from_value::<NetworkRef>(json!({
            "kind": "workspace", "workspace_id": "w1", "extra": 1
        }));
        assert!(network.is_err());
    }
}
