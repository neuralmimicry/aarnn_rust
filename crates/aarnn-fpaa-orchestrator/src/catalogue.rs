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
const LOWPASS_SOURCE: &str = "crowpi2 Pi.Ka 2026-12-05: one AN231E04 FilterBilinear low-pass section (the structure of each AMPA/NMDA/GABA branch, tau = (2 Cint + Cout)/(2 Cout f_clk)) measured through a comparator at 40-120 kHz on a 4 MHz CAB clock, docs/an231/routing.md";

/// How many oscillators a chip holds and how many can be measured, from
/// the decode and the crowpi2 checks (docs/an231/routing.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FpaaCapacity {
    /// CABs a sine oscillator was configured in and seen to work.
    pub oscillator_cabs: Vec<u8>,
    /// Oscillators measurable at the same time per chip: one comparator
    /// path to IO5P at a time.
    pub measured_at_once: u8,
    /// Comparators IO5P was switched between live (bank 01 byte 14).
    pub io5p_selectors: Vec<u8>,
    pub source: String,
}

impl FpaaCapacity {
    pub fn crowpi2() -> Self {
        Self {
            oscillator_cabs: vec![1, 2, 3, 4],
            measured_at_once: 1,
            io5p_selectors: vec![1, 4],
            source: "crowpi2 2026-12-05: oscillators measured in CAB1 (IO5 analogue), CAB2 (through CAB3's band pass), CAB3 (comparator in CAB1 or CAB4) and CAB4 (comparator in CAB1); pairs ran together without disturbing the measured one; aarnn_an231::routing::ChipComposition::measurable_oscillators lists a composition's paths".into(),
        }
    }
}

/// Shared by every analogue kernel: what the Pi.Ka and the decode allow
/// today (docs/an231/routing.md).
const BLOCKER: &str = "no verified bitstream: of the routing, only layouts and input codes seen in public designs are decoded (aarnn_an231::routing), IO-cell routing in banks 01/02 is not, and the Pi.Ka gives a kernel no analogue input and only IO5P/IO5N as digital outputs; the structures below have not been measured on hardware";

/// Why each analogue kernel stays in software: what it needs beyond
/// [`BLOCKER`].
fn unavailable_reason(id: KernelId) -> String {
    let specific = match id {
        KernelId::SynapticFilter => {
            "its low-pass branches are measured (see its status); the input gain, weighted summing node, NMDA gate and spike input stay in software"
        }
        KernelId::ShortTermPlasticity => {
            "needs two leaky integrators (FilterBilinear decoded, unmeasured) and a u*x multiplier: no public design contains a Multiplier layout, and the presynaptic pulse input has no path"
        }
        KernelId::AdaptiveThresholdHomeostasis => {
            "needs a spike-driven accumulator, 200 ms-2 s leaks (a FilterBilinear section is measured at a 4 MHz CAB clock; at the largest Cint/Cout of 255 these leaks need about 0.13-1.3 kHz, untested) and a comparator whose reference follows another CAB: the measured comparator's reference comes from its own GainInv only"
        }
        KernelId::ActiveDendrite => {
            "needs a calcium integrator, a plateau trigger and a leaky memory chained across CABs: Integrator, SumFilter and Hold layouts are in no public design, and the comparator-to-integrator path is unseen"
        }
        KernelId::GapJunctionField => {
            "needs resistive coupling between several membrane nodes (SumInv/SumFilter layouts, unseen) and observation of each node, but a chip exposes only IO5P/IO5N"
        }
        KernelId::MorphologyTransmission => {
            "attenuation (GainInv, decoded) and cascaded filters (FilterBiquad CAB4->CAB2->CAB3 chain, decoded) exist in the sonar, but its input (IO2 bypass) and output (comparator to pins 39/42) are not readable on the Pi.Ka and their bank 02 routing is not decoded; DelayLine layout unseen"
        }
        KernelId::TripletScalingDaleHybrid => {
            "needs pre/post trace integrators and a metaplastic gain cell: GainVoltageControlled and Multiplier layouts are in no public design, and the traces have no input path"
        }
        _ => "not an analogue kernel",
    };
    format!("{BLOCKER}; {}: {specific}", id.id())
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
        fidelity: Some(KernelFidelity {
            mean_err_pct: FPAA_LOWPASS_MEAN_ERR_PCT,
            max_err_pct: FPAA_LOWPASS_MAX_ERR_PCT,
        }),
        reach_hz: None,
        hardware_share: 3.0 / 7.0,
        provenance: format!(
            "design manifest fpaa/okika/{manifest}; low-pass branches as AN231E04 FilterBilinear sections (aarnn_an231::routing::BilinearFilter, R = 1/(f_clk Cout), C = Cint); measured as one section with the oscillator as input, at a 4 MHz CAB clock (tau 48 us); the 5-100 ms branch taus need CAB clocks of about 2.5-51 kHz, inside the decoded clock range but not measured for this CAM; the Pi.Ka has no spike input path, and {}",
            unavailable_reason(KernelId::SynapticFilter)
        ),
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
        assert!(sf.provenance.contains("no spike input path"));
        assert_eq!(c.fpaa_capacity.oscillator_cabs, vec![1, 2, 3, 4]);
        assert_eq!(c.fpaa_capacity.measured_at_once, 1);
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
        assert_eq!(f.params.len(), 3);
        let json = c.to_json();
        assert_eq!(json["kernels"][2]["id"], "fpaa_rhythm");
        assert_eq!(json["kernels"][3]["status"]["status"], "measured");
        assert_eq!(json["kernels"][4]["status"]["status"], "unavailable");
        assert_eq!(json["fpaa_capacity"]["measured_at_once"], 1);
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
