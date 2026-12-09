// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The kernels the orchestrator can choose from, with honest status: what
//! has been measured on the Pi.Ka, what only exists in software, and why
//! the seven AARNN FPAA kernel designs cannot run on the hardware yet.

use serde::{Deserialize, Serialize};

/// Kernel identities. The seven analogue kernels match `FpaaKernel` in the
/// AARNN crate (`src/fpaa.rs`) and the manifests in `fpaa/okika/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelId {
    NoDrive,
    SoftwareRhythm,
    FpaaRhythm,
    SynapticFilter,
    ShortTermPlasticity,
    AdaptiveThresholdHomeostasis,
    ActiveDendrite,
    GapJunctionField,
    MorphologyTransmission,
    TripletScalingDaleHybrid,
}

impl KernelId {
    pub fn id(self) -> &'static str {
        match self {
            Self::NoDrive => "no_drive",
            Self::SoftwareRhythm => "software_rhythm",
            Self::FpaaRhythm => "fpaa_rhythm",
            Self::SynapticFilter => "synaptic_filter",
            Self::ShortTermPlasticity => "short_term_plasticity",
            Self::AdaptiveThresholdHomeostasis => "adaptive_threshold_homeostasis",
            Self::ActiveDendrite => "active_dendrite",
            Self::GapJunctionField => "gap_junction_field",
            Self::MorphologyTransmission => "morphology_transmission",
            Self::TripletScalingDaleHybrid => "triplet_scaling_dale_hybrid",
        }
    }

    pub fn is_rhythm(self) -> bool {
        matches!(self, Self::SoftwareRhythm | Self::FpaaRhythm)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelKind {
    /// Leave the layer to its own dynamics (the baseline every other
    /// kernel must beat).
    NoDrive,
    /// A periodic drive applied to a whole layer (pacemaker/entrainment).
    Rhythm,
    /// A per-synapse or per-cell analogue computation.
    Analogue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Substrate {
    Software,
    Fpaa,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum KernelStatus {
    /// Behaviour measured on hardware (or exact, for software).
    Measured { source: String },
    /// Only modelled; never measured.
    Simulated,
    /// Cannot be selected; the reason says what is missing.
    Unavailable { reason: String },
}

impl KernelStatus {
    pub fn available(&self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }
}

/// One tunable parameter. Evolution works in the normalised space
/// `(value - min) / (max - min)`; `wraps` marks a circular parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamRange {
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub evolve: bool,
    pub wraps: bool,
}

impl ParamRange {
    pub fn normalise(&self, v: f64) -> f64 {
        if self.max > self.min {
            ((v - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn denormalise(&self, u: f64) -> f64 {
        let u = if self.wraps {
            u.rem_euclid(1.0)
        } else {
            u.clamp(0.0, 1.0)
        };
        self.min + u * (self.max - self.min)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelCost {
    /// Time from a decision to the change being in force, excluding the
    /// frequency measurement.
    pub update_latency_us: Option<f64>,
    /// Hot-path CPU the Runner spends per layer per tick to apply the
    /// kernel. A rhythm costs the same whichever substrate produces it: the
    /// Runner evaluates one sine per layer per tick either way.
    pub cpu_ns_per_tick: Option<f64>,
    /// Electrical power, where measured. `None` is unknown, not zero.
    pub energy_mw: Option<f64>,
    pub uses_fpaa_slot: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelFidelity {
    pub mean_err_pct: f64,
    pub max_err_pct: f64,
}

/// The rungs a kernel's function climbs from software to dedicated
/// silicon. AARNN moves functionality down this ladder over time (for
/// scale, speed, density and power) while keeping the whole system
/// biomimetic, so every rung has two gates (see [`MigrationRoute`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStage {
    /// The Runner's Rust implementation is the reference.
    Software,
    /// Runs on an FPAA with an AMES functional verdict measured on
    /// hardware, and has passed the fidelity gate.
    FpaaVerified,
    /// A dedicated board (from the circuit log's SPICE netlist) with its
    /// own functional and fidelity verdicts.
    DedicatedPcb,
    /// Integrated silicon.
    Asic,
}

impl MigrationStage {
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Software => Some(Self::FpaaVerified),
            Self::FpaaVerified => Some(Self::DedicatedPcb),
            Self::DedicatedPcb => Some(Self::Asic),
            Self::Asic => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::FpaaVerified => "fpaa_verified",
            Self::DedicatedPcb => "dedicated_pcb",
            Self::Asic => "asic",
        }
    }
}

/// One verdict for the next rung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "verdict")]
pub enum StageVerdict {
    /// Never tested on the next rung's substrate.
    NotTested,
    /// Tested, but the evidence does not establish the property.
    NotEstablished {
        reason: String,
    },
    Pass {
        evidence: String,
    },
    Fail {
        evidence: String,
    },
}

impl StageVerdict {
    pub fn passed(&self) -> bool {
        matches!(self, Self::Pass { .. })
    }
}

/// Biological fidelity is a verdict of its own: a circuit that computes
/// the right function (functional verdict) may still not behave like the
/// biology it stands for (waveform, phase response, bursts, mechanism).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FidelityGate {
    pub verdict: StageVerdict,
    /// What the next rung must be compared against.
    pub reference: String,
    /// The measure and tolerance that would pass the gate.
    pub criterion: String,
}

/// Where a kernel's function stands on the software-to-hardware ladder.
///
/// A stage advances only when the next rung has BOTH a passing functional
/// verdict (AMES, measured on that substrate) and a passing fidelity gate,
/// and nothing blocks it: never on function alone. A kernel may still be
/// *served* from the next rung's substrate before it qualifies (the FPAA
/// rhythm today), as a trial under measured-fitness selection whose
/// outcomes are logged and replayable; trial use does not advance the
/// stage, it gathers the evidence the gates need.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationRoute {
    /// The function the kernel implements; kernels sharing it are that
    /// function on different substrates (the rhythm in software and on the
    /// FPAA).
    pub function: String,
    /// The highest rung the function has qualified for.
    pub stage: MigrationStage,
    /// Functional verdict for the next rung.
    pub functional: StageVerdict,
    pub fidelity_gate: FidelityGate,
    /// What stops the next rung regardless of the verdicts.
    pub blockers: Vec<String>,
    /// Instances may be served from the next rung's substrate as a trial.
    pub trial_on_next: bool,
}

impl MigrationRoute {
    pub fn next_stage(&self) -> Option<MigrationStage> {
        self.stage.next()
    }

    /// Why the function cannot advance yet (empty: it can).
    pub fn advance_blockers(&self) -> Vec<String> {
        let mut why = self.blockers.clone();
        if self.stage.next().is_none() {
            why.push("already at the last rung".into());
        }
        if !self.functional.passed() {
            why.push(format!(
                "functional verdict on the next rung is not a pass ({})",
                verdict_label(&self.functional)
            ));
        }
        if !self.fidelity_gate.verdict.passed() {
            why.push(format!(
                "fidelity gate not passed ({}): a stage never advances on function alone",
                verdict_label(&self.fidelity_gate.verdict)
            ));
        }
        why
    }

    /// Advance one rung if both gates pass and nothing blocks; the verdicts
    /// reset for the rung after.
    pub fn advance(&mut self) -> Result<MigrationStage, Vec<String>> {
        let why = self.advance_blockers();
        if !why.is_empty() {
            return Err(why);
        }
        let next = self
            .stage
            .next()
            .ok_or_else(|| vec!["no next rung".into()])?;
        self.stage = next;
        self.functional = StageVerdict::NotTested;
        self.fidelity_gate.verdict = StageVerdict::NotTested;
        self.trial_on_next = false;
        Ok(next)
    }
}

fn verdict_label(v: &StageVerdict) -> String {
    match v {
        StageVerdict::NotTested => "not tested".into(),
        StageVerdict::NotEstablished { reason } => format!("not established: {reason}"),
        StageVerdict::Pass { .. } => "pass".into(),
        StageVerdict::Fail { evidence } => format!("fail: {evidence}"),
    }
}

/// Time-division multiplexing of one circuit between consumers: each
/// switch saves one consumer's state and restores the next one's. It pays
/// off only when the switch is short against the slice; AMES measured
/// 84-97 % overhead for neuron emulation, so it is an explicit,
/// overhead-accounted mode, never implicit.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TdmProfile {
    /// Save + restore time per switch.
    pub switch_us: f64,
    /// The shortest slice a consumer can be given.
    pub min_slice_us: f64,
}

impl TdmProfile {
    /// Fraction of circuit time spent switching at the shortest slice.
    pub fn overhead(&self) -> f64 {
        let total = self.switch_us + self.min_slice_us;
        if total > 0.0 {
            self.switch_us / total
        } else {
            1.0
        }
    }
}

/// What one instance of a kernel occupies on an FPAA. Capacity is counted
/// in resources (CABs today; op-amps, capacitor banks, comparators and IO
/// cells as the routing decode exposes them), so one chip can hold several
/// different circuits, or several identical ones, at once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceDemand {
    /// CABs one instance occupies.
    pub cabs: u32,
    /// The circuit those CABs must already hold (the kernel only updates
    /// its capacitors), or `None` when it needs a configuration of its own.
    pub circuit: Option<String>,
    /// The design is a whole primary configuration (it occupies the chip).
    pub whole_chip: bool,
    /// The kernel needs the chip's measured output (one per chip today).
    pub needs_measured_output: bool,
    /// One running instance may serve several consumers whose demands are
    /// compatible (for a rhythm: frequencies within the fidelity tolerance;
    /// amplitude is applied by each Runner).
    pub shareable: bool,
    /// `None`: not eligible for time-division multiplexing.
    pub tdm: Option<TdmProfile>,
    /// Where the figures come from.
    pub basis: String,
}

/// The circuit type of the Pi.Ka primary's oscillator CABs.
pub const SINE_OSCILLATOR: &str = "sine_oscillator";

/// Instances of one kernel function on one node, by substrate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareShare {
    pub hardware: u32,
    pub total: u32,
    /// `hardware / total` (0 when nothing runs).
    pub share: f64,
}

impl HardwareShare {
    pub fn new(hardware: u32, total: u32) -> Self {
        Self {
            hardware,
            total,
            share: if total > 0 {
                f64::from(hardware) / f64::from(total)
            } else {
                0.0
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelSpec {
    pub id: KernelId,
    pub kind: KernelKind,
    pub substrate: Substrate,
    pub status: KernelStatus,
    pub params: Vec<ParamRange>,
    pub cost: KernelCost,
    pub fidelity: Option<KernelFidelity>,
    /// Frequency range the substrate can reach, for rhythms (`None`: not
    /// limited by the substrate, only by the Runner's sampling).
    pub reach_hz: Option<(f64, f64)>,
    /// Fraction of the kernel's dynamics produced on analogue hardware.
    /// AMES treats FPAAs as first-class compute: this objective keeps
    /// hardware candidates on the Pareto front instead of letting a
    /// digital default dominate by construction; measured network fitness
    /// then decides.
    pub hardware_share: f64,
    pub provenance: String,
    /// The kernel's place on the software-to-hardware ladder (`None`: not a
    /// migratable function, the undriven baseline).
    #[serde(default)]
    pub migration: Option<MigrationRoute>,
    /// What one FPAA instance occupies (`None`: runs in software only).
    #[serde(default)]
    pub resources: Option<ResourceDemand>,
}

/// Measured on crowpi2, 5 Dec 2026 (aarnn_rust PR #70,
/// docs/ames/results/rhythm-2026-12-05): open-loop rhythm generation with
/// per-chip capacitor calibration, held-out bands.
pub const FPAA_RHYTHM_MEAN_ERR_PCT: f64 = 0.38;
pub const FPAA_RHYTHM_MAX_ERR_PCT: f64 = 0.99;
/// Capacitor-only update frame on the bus (53-107 us measured).
pub const FPAA_RHYTHM_WRITE_US: f64 = 70.0;
/// One frequency measurement: 0.14-0.21 % standard deviation over about
/// six periods at 5-12 Hz.
pub const FPAA_MEASURE_SD_FRACTION: f64 = 0.0021;
/// Estimated cost of one `sin` and a multiply-add per layer per tick.
pub const RHYTHM_CPU_NS_PER_TICK: f64 = 20.0;

/// One FilterBilinear low-pass section measured on crowpi2, 5 Dec 2026
/// (docs/an231/routing.md, `aarnn_an231::routing::bilinear_probe`): peak
/// ratios through a comparator over Cint (46-255, at 40/80/120 kHz) and over
/// Cin and Cout (at 40 kHz) against `BilinearFilter::magnitude`, 16
/// comparisons. The worst point is one comparator-clock step on a 50-clock
/// period.
pub const FPAA_LOWPASS_MEAN_ERR_PCT: f64 = 1.48;
pub const FPAA_LOWPASS_MAX_ERR_PCT: f64 = 11.5;
pub const FPAA_LOWPASS_COMPARISONS: usize = 16;
/// The same section on prescaled CAB clocks of 51.3 kHz, 10 kHz, 2.5 kHz,
/// 1 kHz and 250 Hz, 7 Dec 2026 (docs/an231/routing.md,
/// `aarnn_an231` `tests/data/sweeps/bilinear_slow_fpaa0.csv`): 35 peak ratios
/// over Cint (46-255) and Cout (1-8 at Cint 255), at a signal of 0.01 of the
/// clock (the probe's oscillator and band passes share the clock). The
/// worst point is 51.3 kHz, Cint 46.
pub const FPAA_LOWPASS_SLOW_MEAN_ERR_PCT: f64 = 0.32;
pub const FPAA_LOWPASS_SLOW_MAX_ERR_PCT: f64 = 2.09;
pub const FPAA_LOWPASS_SLOW_COMPARISONS: usize = 35;
/// Of those, the 14 with tau 5-100 ms (the synaptic branches' range).
pub const FPAA_LOWPASS_SYNAPTIC_TAU_MAX_ERR_PCT: f64 = 0.48;
/// Longest time constant measured to follow the model (Cin 12, Cint 255,
/// Cout 1 on a 250 Hz CAB clock).
pub const FPAA_LOWPASS_LONGEST_TAU_MS: f64 = 1022.0;
const LOWPASS_SOURCE: &str = "crowpi2 Pi.Ka 2026-12-05 and 2026-12-07: one AN231E04 FilterBilinear low-pass section (the structure of each AMPA/NMDA/GABA branch, tau = (2 Cint + Cout)/(2 Cout f_clk)) measured through a comparator at 40-120 kHz on a 4 MHz CAB clock, then on prescaled CAB clocks of 51.3 kHz-250 Hz with tau 5 ms-1.02 s, docs/an231/routing.md";

/// Pooled error of every hardware comparison of the low-pass section (4 MHz
/// and prescaled clocks): (mean, max) in percent.
pub fn fpaa_lowpass_fidelity() -> (f64, f64) {
    let (n0, n1) = (
        FPAA_LOWPASS_COMPARISONS as f64,
        FPAA_LOWPASS_SLOW_COMPARISONS as f64,
    );
    (
        (n0 * FPAA_LOWPASS_MEAN_ERR_PCT + n1 * FPAA_LOWPASS_SLOW_MEAN_ERR_PCT) / (n0 + n1),
        FPAA_LOWPASS_MAX_ERR_PCT.max(FPAA_LOWPASS_SLOW_MAX_ERR_PCT),
    )
}

/// How many oscillators a chip holds and how many can be measured, from
/// the decode and the crowpi2 checks (docs/an231/routing.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FpaaCapacity {
    /// CABs a sine oscillator was configured in and seen to work.
    pub oscillator_cabs: Vec<u8>,
    /// Oscillators measurable at the same time per chip: one comparator
    /// path per IO5 pin (IO5P and IO5N). `pika serve` measures each slot
    /// on the pin its record routes it to, and the lease, gateway, pool and
    /// slot table hand out one measured slot per (chip, pin): two per chip
    /// with the two-slot primary (`aarnn_an231::routing::two_slot_primary`,
    /// gateway `FPAA_GATEWAY_CABS=two-slot`), one with Okika `4osc`.
    pub measured_at_once: u8,
    /// Comparators IO5P was switched between live (bank 01 byte 14).
    pub io5p_selectors: Vec<u8>,
    /// Comparators IO5N carried while IO5P carried another (bank 01 byte
    /// 13).
    #[serde(default)]
    pub io5n_selectors: Vec<u8>,
    pub source: String,
}

impl FpaaCapacity {
    pub fn crowpi2() -> Self {
        Self {
            oscillator_cabs: vec![1, 2, 3, 4],
            measured_at_once: 2,
            io5p_selectors: vec![1, 4],
            io5n_selectors: vec![4],
            source: "crowpi2 2026-12-05: oscillators measured in CAB1 (IO5 analogue), CAB2 (through CAB3's band pass), CAB3 (comparator in CAB1 or CAB4) and CAB4 (comparator in CAB1); pairs ran together without disturbing the measured one. crowpi2 2026-12-09: two measured at once per chip (CAB2 through comparator 1 on IO5P, CAB3 through comparator 4 on IO5N, read together; a capacitor-only retune of one moved its own pin only), so 8 per board; aarnn_an231::routing::ChipComposition::routed_paths lists a composition's paths per pin".into(),
        }
    }
}

/// Shared by every analogue kernel: what the Pi.Ka and the decode allow
/// today (docs/an231/routing.md).
const BLOCKER: &str = "no verified bitstream: of the routing, only layouts seen in public designs and their input codes (public, or identified on crowpi2) are decoded (aarnn_an231::routing), IO-cell routing in banks 01/02 is not, and the Pi.Ka gives a kernel no analogue input and only IO5P/IO5N as digital outputs; the structures below have not been measured on hardware";

/// Why each analogue kernel stays in software: what it needs beyond
/// [`BLOCKER`].
fn unavailable_reason(id: KernelId) -> String {
    let specific = match id {
        KernelId::SynapticFilter => {
            "its low-pass branches are measured (see its status); the input gain, weighted summing node, NMDA gate and spike input stay in software"
        }
        KernelId::ShortTermPlasticity => {
            "needs two leaky integrators (FilterBilinear low passes are measured, see synaptic_filter) and a u*x multiplier: no public design contains a Multiplier layout, and the presynaptic pulse input is only partly there (a host-written LUT reaches a FilterBilinear, see synaptic_filter)"
        }
        KernelId::AdaptiveThresholdHomeostasis => {
            "needs a spike-driven accumulator, 200 ms-2 s leaks (a FilterBilinear section follows its model with tau up to 1.02 s on a 250 Hz CAB clock; 2 s needs about 130 Hz, untested) and a comparator whose reference follows another CAB: the measured comparator's reference comes from its own GainInv only"
        }
        KernelId::ActiveDendrite => {
            "needs a calcium integrator, a plateau trigger and a leaky memory chained across CABs: Integrator, SumFilter and Hold layouts are in no public design, and the comparator-to-integrator path is unseen"
        }
        KernelId::GapJunctionField => {
            "needs resistive coupling between several membrane nodes (SumInv/SumFilter layouts, unseen) and observation of each node, but a chip exposes only IO5P/IO5N"
        }
        KernelId::MorphologyTransmission => {
            "attenuation (GainInv, decoded) and cascaded filters (FilterBiquad CAB4->CAB2->CAB3 chain, decoded; one band-pass section measured on crowpi2 on 9 Dec 2026, centre, Q and gain within 1.9 % of the model while linear, at 4 MHz and on 4 kHz and 800 Hz clocks) exist in the sonar, but its input (IO2 bypass) and output (comparator to pins 39/42) are not readable on the Pi.Ka and their bank 02 routing is not decoded; DelayLine layout unseen"
        }
        KernelId::TripletScalingDaleHybrid => {
            "needs pre/post trace integrators and a metaplastic gain cell: GainVoltageControlled and Multiplier layouts are in no public design, and the traces have no input path"
        }
        _ => "not an analogue kernel",
    };
    format!("{BLOCKER}; {}: {specific}", id.id())
}

const RHYTHM_FIDELITY_NOT_ESTABLISHED: &str = "a sine oscillator reproduces a rhythm's \
     frequency only; waveform, phase response, burst structure and spiking mechanism were not \
     compared (AMES rhythm HIL, docs/ames/results/rhythm-2026-12-05)";

/// The layer rhythm's route: functional on the FPAA (measured), fidelity
/// not established, so it stays at Software and the FPAA serves it as a
/// trial.
fn rhythm_route() -> MigrationRoute {
    MigrationRoute {
        function: "layer_rhythm".into(),
        stage: MigrationStage::Software,
        functional: StageVerdict::Pass {
            evidence: format!(
                "AMES rhythm HIL on crowpi2 Pi.Ka, 5 Dec 2026: open-loop held-out error mean \
                 {FPAA_RHYTHM_MEAN_ERR_PCT} %, worst {FPAA_RHYTHM_MAX_ERR_PCT} %"
            ),
        },
        fidelity_gate: FidelityGate {
            verdict: StageVerdict::NotEstablished {
                reason: RHYTHM_FIDELITY_NOT_ESTABLISHED.into(),
            },
            reference: "a biological pacemaker rhythm (for example hippocampal theta): waveform, \
                        phase-response curve and entrainment of a driven population"
                .into(),
            criterion: "AMES fidelity evaluator: phase-response and waveform mismatch within the \
                        biological tolerance, and closed-loop network fitness with the FPAA no \
                        worse than the software reference across seeds (pre-registered)"
                .into(),
        },
        blockers: vec![
            "phase-accurate coupling needs GPIO edge capture in pika serve (frequency-level only \
             today)"
                .into(),
        ],
        trial_on_next: true,
    }
}

/// An analogue kernel's route: software only until its routing is decoded.
fn analogue_route(id: KernelId) -> MigrationRoute {
    MigrationRoute {
        function: id.id().into(),
        stage: MigrationStage::Software,
        functional: StageVerdict::NotTested,
        fidelity_gate: FidelityGate {
            verdict: StageVerdict::NotTested,
            reference: format!(
                "the Runner's Rust {} kernel and the biological reference it models \
                 (AMES biological_reference)",
                id.id()
            ),
            criterion: "AMES fidelity evaluator: every biological metric within threshold \
                        (bio_mismatch <= 1) on held-out stimuli, judged separately from the \
                        functional (I/O) verdict"
                .into(),
        },
        blockers: vec![unavailable_reason(id)],
        trial_on_next: false,
    }
}

/// Parameters of both rhythm kernels, in this order.
pub const RHYTHM_LOG2_RATIO: usize = 0;
pub const RHYTHM_AMPLITUDE: usize = 1;
pub const RHYTHM_PHASE: usize = 2;

fn rhythm_params(amplitude_max: f64) -> Vec<ParamRange> {
    vec![
        ParamRange {
            name: "log2_ratio".into(),
            min: -1.0,
            max: 1.0,
            default: 0.0,
            evolve: true,
            wraps: false,
        },
        ParamRange {
            name: "amplitude".into(),
            min: 0.02 * amplitude_max,
            max: amplitude_max,
            default: 0.3 * amplitude_max,
            evolve: true,
            wraps: false,
        },
        // The phase at the command's effective tick. It does not change a
        // single layer's fitness; it is kept for multi-layer phase
        // objectives and is not evolved by default.
        ParamRange {
            name: "phase_rad".into(),
            min: 0.0,
            max: std::f64::consts::TAU,
            default: 0.0,
            evolve: false,
            wraps: true,
        },
    ]
}

/// The synaptic filter: its AMPA/NMDA/GABA low-pass branches are
/// FilterBilinear sections, one of which was measured on the Pi.Ka. The
/// rest of the kernel (input gain, weighted sum, NMDA gate, spike input) has
/// no measured hardware path, so the hardware share counts the three branch
/// stages of the manifest's seven.
fn synaptic_filter_spec(manifest: &str) -> KernelSpec {
    let tau = |name: &str, default: f64| ParamRange {
        name: name.into(),
        min: 1.0,
        max: 1000.0,
        default,
        evolve: false,
        wraps: false,
    };
    KernelSpec {
        id: KernelId::SynapticFilter,
        kind: KernelKind::Analogue,
        substrate: Substrate::Fpaa,
        status: KernelStatus::Measured {
            source: LOWPASS_SOURCE.into(),
        },
        params: vec![
            tau("ampa_tau_ms", 5.0),
            tau("nmda_tau_ms", 100.0),
            tau("gaba_tau_ms", 10.0),
        ],
        cost: KernelCost {
            // A capacitor-only update frame, as for the rhythm.
            update_latency_us: Some(FPAA_RHYTHM_WRITE_US),
            cpu_ns_per_tick: None,
            energy_mw: None,
            uses_fpaa_slot: true,
        },
        fidelity: Some({
            let (mean_err_pct, max_err_pct) = fpaa_lowpass_fidelity();
            KernelFidelity {
                mean_err_pct,
                max_err_pct,
            }
        }),
        reach_hz: None,
        hardware_share: 3.0 / 7.0,
        provenance: format!(
            "design manifest fpaa/okika/{manifest}; low-pass branches as AN231E04 FilterBilinear sections (aarnn_an231::routing::BilinearFilter, R = 1/(f_clk Cout), C = Cint); measured as one section with the oscillator as input, at a 4 MHz CAB clock (tau 1-6 us) and on prescaled CAB clocks of 51.3 kHz-250 Hz (tau 0.08 ms-1.02 s, the 5-100 ms branch range within {FPAA_LOWPASS_SYNAPTIC_TAU_MAX_ERR_PCT} %), always at a signal of 0.01-0.03 of the clock; a host-written LUT (FPAA1's PeriodicWave) reaches the filter through FPAA1's B6 = 08 (gain within 0.9 %, other ratios up to 17 % off on slow clocks), but no spike input path is verified end to end, and {}",
            unavailable_reason(KernelId::SynapticFilter)
        ),
        migration: Some(MigrationRoute {
            function: KernelId::SynapticFilter.id().into(),
            // The kernel as a whole still runs in software: only its three
            // low-pass branch stages have a verified analogue section.
            stage: MigrationStage::Software,
            functional: StageVerdict::NotEstablished {
                reason: format!(
                    "3 of 7 stages (the AMPA/NMDA/GABA low-pass branches) verified as FilterBilinear \
                     sections on the Pi.Ka: at a 4 MHz CAB clock (mean {FPAA_LOWPASS_MEAN_ERR_PCT:.2} %, \
                     max {FPAA_LOWPASS_MAX_ERR_PCT:.1} %) and at the branch time constants on prescaled \
                     clocks of 51.3 kHz-250 Hz (tau 5-100 ms within \
                     {FPAA_LOWPASS_SYNAPTIC_TAU_MAX_ERR_PCT} %, up to {FPAA_LOWPASS_LONGEST_TAU_MS} ms \
                     measured); input gain, sum, NMDA gate and spike input stay in software"
                ),
            },
            fidelity_gate: FidelityGate {
                verdict: StageVerdict::NotTested,
                reference: "the Runner's Rust synaptic_filter kernel (apply_synaptic_filter) and \
                            the biological reference it models (AMES biological_reference)"
                    .into(),
                criterion: "AMES fidelity evaluator: every biological metric within threshold \
                            (bio_mismatch <= 1) on held-out stimuli, judged separately from the \
                            functional (I/O) verdict"
                    .into(),
            },
            blockers: vec![
                "branch time constants measured on slow clocks at one signal frequency only (0.01 \
                 of the CAB clock): the frequency response at a fixed slow clock is not"
                    .into(),
                "spike input only in part: a host-written LUT (PeriodicWave, CAB1) reaches the \
                 FilterBilinear through FPAASonar FPAA1's own filter input (B6 = 08, crowpi2 7 Dec: \
                 gain within 0.9 %), but its Cint/Cout ratios deviate from the model by up to 17 % \
                 on slow clocks, the filter output is read only through two band passes, and a \
                 spike train as LUT data has not been tracked against the software kernel"
                    .into(),
                "the orchestrator has no per-layer use for an analogue kernel yet".into(),
            ],
            trial_on_next: false,
        }),
        resources: Some(ResourceDemand {
            cabs: 4,
            circuit: None,
            // Verified as a composed primary (oscillator, filter, band
            // passes, comparator) on one chip; not yet packed with others.
            whole_chip: true,
            needs_measured_output: true,
            shareable: false,
            tdm: None,
            basis: "docs/an231/routing.md phase C: the verified chain was programmed as a whole \
                    primary on one chip"
                .into(),
        }),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalogue {
    pub kernels: Vec<KernelSpec>,
    /// Oscillator capacity of one chip (Pi.Ka decode and checks).
    pub fpaa_capacity: FpaaCapacity,
}

impl Catalogue {
    /// The built-in kernels. `fpaa_reach_hz` is the band the FPAA rhythm
    /// may be asked for (one CAB clock covers about 200:1).
    pub fn builtin(amplitude_max: f64, fpaa_reach_hz: (f64, f64)) -> Self {
        let mut kernels = vec![
            KernelSpec {
                id: KernelId::NoDrive,
                kind: KernelKind::NoDrive,
                substrate: Substrate::Software,
                status: KernelStatus::Measured {
                    source: "exact (no computation)".into(),
                },
                params: Vec::new(),
                cost: KernelCost {
                    update_latency_us: Some(0.0),
                    cpu_ns_per_tick: Some(0.0),
                    energy_mw: None,
                    uses_fpaa_slot: false,
                },
                fidelity: Some(KernelFidelity {
                    mean_err_pct: 0.0,
                    max_err_pct: 0.0,
                }),
                reach_hz: None,
                hardware_share: 0.0,
                provenance: "baseline".into(),
                migration: None,
                resources: None,
            },
            KernelSpec {
                id: KernelId::SoftwareRhythm,
                kind: KernelKind::Rhythm,
                substrate: Substrate::Software,
                status: KernelStatus::Measured {
                    source: "exact (computed sine)".into(),
                },
                params: rhythm_params(amplitude_max),
                cost: KernelCost {
                    update_latency_us: Some(0.0),
                    cpu_ns_per_tick: Some(RHYTHM_CPU_NS_PER_TICK),
                    energy_mw: None,
                    uses_fpaa_slot: false,
                },
                fidelity: Some(KernelFidelity {
                    mean_err_pct: 0.0,
                    max_err_pct: 0.0,
                }),
                reach_hz: None,
                hardware_share: 0.0,
                provenance: "software sine evaluated by the Runner".into(),
                migration: Some(rhythm_route()),
                resources: None,
            },
            KernelSpec {
                id: KernelId::FpaaRhythm,
                kind: KernelKind::Rhythm,
                substrate: Substrate::Fpaa,
                status: KernelStatus::Measured {
                    source: "crowpi2 Pi.Ka 2026-12-05, docs/ames/results/rhythm-2026-12-05".into(),
                },
                params: rhythm_params(amplitude_max),
                cost: KernelCost {
                    update_latency_us: Some(FPAA_RHYTHM_WRITE_US),
                    cpu_ns_per_tick: Some(RHYTHM_CPU_NS_PER_TICK),
                    energy_mw: None,
                    uses_fpaa_slot: true,
                },
                fidelity: Some(KernelFidelity {
                    mean_err_pct: FPAA_RHYTHM_MEAN_ERR_PCT,
                    max_err_pct: FPAA_RHYTHM_MAX_ERR_PCT,
                }),
                reach_hz: Some(fpaa_reach_hz),
                hardware_share: 1.0,
                provenance: "AN231E04 sine oscillator in one CAB per chip (Okika 4osc primary), capacitor-only updates through pika serve; the Runner receives the measured frequency".into(),
                migration: Some(rhythm_route()),
                resources: Some(ResourceDemand {
                    cabs: 1,
                    circuit: Some(SINE_OSCILLATOR.into()),
                    whole_chip: false,
                    needs_measured_output: true,
                    shareable: true,
                    tdm: None,
                    basis: "one oscillator CAB of the primary, updated capacitor-only; a continuous \
                            oscillator cannot be time-shared without breaking every consumer's \
                            rhythm, so it is shared only by consumers that want the same frequency"
                        .into(),
                }),
            },
        ];
        for (id, manifest) in [
            (KernelId::SynapticFilter, "01_synaptic_filter.okika.json"),
            (
                KernelId::ShortTermPlasticity,
                "02_short_term_plasticity.okika.json",
            ),
            (
                KernelId::AdaptiveThresholdHomeostasis,
                "03_adaptive_threshold_homeostasis.okika.json",
            ),
            (KernelId::ActiveDendrite, "04_active_dendrite.okika.json"),
            (
                KernelId::GapJunctionField,
                "05_gap_junction_field.okika.json",
            ),
            (
                KernelId::MorphologyTransmission,
                "06_morphology_transmission.okika.json",
            ),
            (
                KernelId::TripletScalingDaleHybrid,
                "07_triplet_scaling_dale_hybrid.okika.json",
            ),
        ] {
            if id == KernelId::SynapticFilter {
                kernels.push(synaptic_filter_spec(manifest));
                continue;
            }
            kernels.push(KernelSpec {
                id,
                kind: KernelKind::Analogue,
                substrate: Substrate::Fpaa,
                status: KernelStatus::Unavailable {
                    reason: unavailable_reason(id),
                },
                params: Vec::new(),
                cost: KernelCost {
                    update_latency_us: None,
                    cpu_ns_per_tick: None,
                    energy_mw: None,
                    uses_fpaa_slot: true,
                },
                fidelity: None,
                reach_hz: None,
                hardware_share: 1.0,
                provenance: format!(
                    "design manifest fpaa/okika/{manifest} (no .ahf); decoded building blocks in docs/an231/routing.md"
                ),
                migration: Some(analogue_route(id)),
                resources: Some(ResourceDemand {
                    cabs: 4,
                    circuit: None,
                    whole_chip: true,
                    needs_measured_output: false,
                    shareable: false,
                    tdm: None,
                    basis: format!(
                        "fpaa/okika/{manifest} exports a primary configuration: a whole chip until \
                         the routing decode lets it be composed with other circuits"
                    ),
                }),
            });
        }
        Self {
            kernels,
            fpaa_capacity: FpaaCapacity::crowpi2(),
        }
    }

    pub fn get(&self, id: KernelId) -> Option<&KernelSpec> {
        self.kernels.iter().find(|k| k.id == id)
    }

    /// The kernels that only exist as hardware designs nobody can serve
    /// yet: what demand for them tells the estate to decode or build next.
    pub fn unavailable_hardware_kernels(&self) -> Vec<KernelId> {
        self.kernels
            .iter()
            .filter(|k| k.substrate == Substrate::Fpaa && !k.status.available())
            .map(|k| k.id)
            .collect()
    }

    /// Parse a kernel id (`fpaa_rhythm`, `synaptic_filter`, ...).
    pub fn parse_id(raw: &str) -> Option<KernelId> {
        serde_json::from_value(serde_json::Value::String(raw.trim().to_ascii_lowercase())).ok()
    }

    /// Reflect the board's state in the FPAA rhythm's status.
    pub fn set_fpaa_available(&mut self, available: Result<(), String>) {
        if let Some(k) = self
            .kernels
            .iter_mut()
            .find(|k| k.id == KernelId::FpaaRhythm)
        {
            k.status = match available {
                Ok(()) => KernelStatus::Measured {
                    source: "crowpi2 Pi.Ka 2026-12-05, docs/ames/results/rhythm-2026-12-05".into(),
                },
                Err(reason) => KernelStatus::Unavailable { reason },
            };
        }
    }

    /// JSON (unknown costs are null).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalogue_is_honest() {
        let c = Catalogue::builtin(1.0, (2.0, 100.0));
        assert_eq!(c.kernels.len(), 10);
        let available: Vec<_> = c
            .kernels
            .iter()
            .filter(|k| k.status.available())
            .map(|k| k.id)
            .collect();
        assert_eq!(
            available,
            vec![
                KernelId::NoDrive,
                KernelId::SoftwareRhythm,
                KernelId::FpaaRhythm,
                KernelId::SynapticFilter
            ]
        );
        let sf = c.get(KernelId::SynapticFilter).unwrap();
        assert_eq!(
            sf.fidelity.as_ref().unwrap().max_err_pct,
            FPAA_LOWPASS_MAX_ERR_PCT
        );
        assert!(sf.hardware_share < 0.5, "only the low-pass branches");
        assert!(
            sf.provenance
                .contains("no spike input path is verified end to end")
        );
        // 16 comparisons at 4 MHz and 35 on prescaled clocks, pooled.
        let fid = sf.fidelity.as_ref().unwrap();
        assert!(
            (fid.mean_err_pct - 0.684).abs() < 0.001,
            "{}",
            fid.mean_err_pct
        );
        assert!(sf.provenance.contains("51.3 kHz-250 Hz"));
        let route = sf.migration.as_ref().unwrap();
        assert_eq!(route.stage, MigrationStage::Software, "no spike input yet");
        assert!(route.blockers.iter().all(|b| !b.contains("not yet")));
        assert!(route.blockers.iter().any(|b| b.contains("spike input")));
        assert_eq!(c.fpaa_capacity.oscillator_cabs, vec![1, 2, 3, 4]);
        assert_eq!(c.fpaa_capacity.measured_at_once, 2);
        assert_eq!(c.fpaa_capacity.io5n_selectors, vec![4]);
        for k in c
            .kernels
            .iter()
            .filter(|k| k.kind == KernelKind::Analogue && k.id != KernelId::SynapticFilter)
        {
            match &k.status {
                KernelStatus::Unavailable { reason } => {
                    assert!(reason.contains("not been measured on hardware"));
                    assert!(reason.contains(k.id.id()), "{reason}");
                }
                other => panic!("{:?} should be unavailable, is {other:?}", k.id),
            }
        }
        let f = c.get(KernelId::FpaaRhythm).unwrap();
        assert_eq!(
            f.fidelity.as_ref().unwrap().max_err_pct,
            FPAA_RHYTHM_MAX_ERR_PCT
        );
        let r = f.resources.as_ref().unwrap();
        assert_eq!((r.cabs, r.circuit.as_deref()), (1, Some(SINE_OSCILLATOR)));
        assert!(r.shareable && r.needs_measured_output && r.tdm.is_none());
        let a = c
            .get(KernelId::ActiveDendrite)
            .unwrap()
            .resources
            .as_ref()
            .unwrap();
        assert!(a.whole_chip && a.cabs == 4);
        let tdm = TdmProfile {
            switch_us: 90.0,
            min_slice_us: 10.0,
        };
        assert!((tdm.overhead() - 0.9).abs() < 1e-12);
        assert_eq!(f.params.len(), 3);
        let json = c.to_json();
        assert_eq!(json["kernels"][2]["id"], "fpaa_rhythm");
        assert_eq!(json["kernels"][3]["status"]["status"], "measured");
        assert_eq!(json["kernels"][4]["status"]["status"], "unavailable");
        assert_eq!(json["fpaa_capacity"]["measured_at_once"], 2);
    }

    #[test]
    fn migration_never_advances_on_function_alone() {
        let c = Catalogue::builtin(1.0, (2.0, 100.0));
        let fpaa = c.get(KernelId::FpaaRhythm).unwrap();
        let route = fpaa.migration.clone().unwrap();
        assert_eq!(route.stage, MigrationStage::Software);
        assert!(route.functional.passed(), "measured on the Pi.Ka");
        assert!(route.trial_on_next, "served on the FPAA as a trial");
        let mut r = route.clone();
        let why = r.advance().unwrap_err();
        assert!(
            why.iter()
                .any(|w| w.contains("never advances on function alone")),
            "{why:?}"
        );
        assert_eq!(r.stage, MigrationStage::Software);
        // Fidelity established but the blocker remains: still held.
        r.fidelity_gate.verdict = StageVerdict::Pass {
            evidence: "test".into(),
        };
        assert!(r.advance().is_err());
        r.blockers.clear();
        assert_eq!(r.advance().unwrap(), MigrationStage::FpaaVerified);
        assert_eq!(r.next_stage(), Some(MigrationStage::DedicatedPcb));
        assert_eq!(
            r.functional,
            StageVerdict::NotTested,
            "next rung starts over"
        );
        assert!(r.advance().is_err());
        // Every analogue kernel is still at Software. The unavailable ones
        // are blocked by the undecoded routing; the partly measured
        // synaptic filter names what it still lacks.
        for k in c.kernels.iter().filter(|k| k.kind == KernelKind::Analogue) {
            let m = k.migration.as_ref().unwrap();
            assert_eq!(m.stage, MigrationStage::Software);
            let blockers = m.advance_blockers();
            assert!(!blockers.is_empty(), "{:?} has no blocker", k.id);
            if !k.status.available() {
                assert!(
                    blockers
                        .iter()
                        .any(|w| w.contains("routing") || w.contains("decod")),
                    "{:?}: {blockers:?}",
                    k.id
                );
            }
        }
        assert!(c.get(KernelId::SynapticFilter).unwrap().status.available());
        assert!(c.get(KernelId::NoDrive).unwrap().migration.is_none());
        assert_eq!(c.unavailable_hardware_kernels().len(), 6);
        assert_eq!(
            Catalogue::parse_id("Active_Dendrite"),
            Some(KernelId::ActiveDendrite)
        );
        assert_eq!(Catalogue::parse_id("nope"), None);
        let share = HardwareShare::new(1, 4);
        assert_eq!(share.share, 0.25);
        assert_eq!(HardwareShare::new(0, 0).share, 0.0);
    }

    #[test]
    fn fpaa_status_follows_board() {
        let mut c = Catalogue::builtin(1.0, (2.0, 100.0));
        c.set_fpaa_available(Err("board not ready".into()));
        assert!(!c.get(KernelId::FpaaRhythm).unwrap().status.available());
        c.set_fpaa_available(Ok(()));
        assert!(c.get(KernelId::FpaaRhythm).unwrap().status.available());
    }

    #[test]
    fn param_normalisation_round_trips_and_wraps() {
        let p = &rhythm_params(2.0);
        let a = &p[RHYTHM_AMPLITUDE];
        assert!((a.denormalise(a.normalise(0.7)) - 0.7).abs() < 1e-12);
        assert_eq!(a.denormalise(1.5), 2.0);
        let ph = &p[RHYTHM_PHASE];
        assert!((ph.denormalise(1.25) - ph.denormalise(0.25)).abs() < 1e-12);
    }
}
