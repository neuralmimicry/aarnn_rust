// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Resource-aware fidelity: what of a stored circuit is simulated.
//!
//! The store keeps everything at full fidelity; this chooses what runs, on
//! two axes:
//!
//! * **dynamics depth** (`aarnn_layer_depth`, the runner's existing tiers):
//!   0 bare Izhikevich, 1 synaptic filters (AMPA/NMDA/GABA decay) + STP +
//!   neuromodulated transmission, 2 adaptive threshold, homeostasis,
//!   refractoriness, release modulation, 3 metabolic state and fatigue;
//! * **morphological depth**: 0 point neurons (weight matrices), 1 reduced
//!   compartments (procedural arbors honouring the topology class, routes
//!   timed by the circuit's delays, dendritic compartment classes),
//!   2 reconstructed section trees (per-section kinetics, synapses at their
//!   afferent section/position), 3 sub-cellular (spines, organelles,
//!   channel densities).
//!
//! The policy picks the deepest pair whose estimated cost fits the budget
//! (step time against the real-time target, memory per node, cores, GPU,
//! FPAA) and also reports the minimum pair that keeps learning, adaptation
//! and growth (depth >= 1, growth on). Nothing is discarded at a lower
//! level: the store is unchanged and the runtime depth controller raises
//! the dynamics depth again when resources free.

use serde::{Deserialize, Serialize};

/// Highest morphological level the runner executes today; 2 and 3 are held
/// in the store and reported as the target when resources allow.
pub const MORPH_EXECUTABLE_MAX: u8 = 1;
/// Deepest dynamics tier the runner executes today.
pub const DEPTH_MAX: u8 = 3;
/// Dynamics tier 4, reserved: conductance-based membranes (Hodgkin-Huxley
/// kinetics from the circuit's own NMODL mechanisms, per compartment; with
/// morph 0 the soma alone). The HH engine plugs in here (NMODL ->
/// typed mechanism IR -> Rust kernels, validated by voltage clamp against
/// published curves): set [`DEPTH_HH_EXECUTABLE`] and give [`estimate`]
/// its cost. Until then a circuit with channel models reports this tier as
/// its deepest available level and runs [`DEPTH_MAX`]. Its inputs are in
/// the store's channel index (`crate::channels`).
pub const DEPTH_HH: u8 = 4;
pub const DEPTH_HH_EXECUTABLE: bool = false;

/// Deepest dynamics tier executable now.
pub const fn depth_executable_max() -> u8 {
    if DEPTH_HH_EXECUTABLE {
        DEPTH_HH
    } else {
        DEPTH_MAX
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResourceBudget {
    /// Wall time allowed per simulation step (real-time pacing), ms.
    pub target_step_ms: f64,
    /// Cores available to this network on one node.
    pub cores: u32,
    /// Memory available to this network on one node, bytes.
    pub memory_bytes: u64,
    /// A GPU is free for AARNN (Gail keeps priority; kernels must be
    /// bit-exact with the CPU path, else it is not used).
    pub gpu: bool,
    /// Free FPAA units in the pool (analogue kernels).
    pub fpaa_units: u32,
}

impl Default for ResourceBudget {
    /// One Raspberry Pi 5 worker of the cluster target (12 GB, 4 cores,
    /// 10 ms steps).
    fn default() -> Self {
        Self {
            target_step_ms: 10.0,
            cores: 4,
            memory_bytes: 12 << 30,
            gpu: false,
            fpaa_units: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum FidelityRequest {
    /// Choose from the budget.
    Auto { budget: ResourceBudget },
    /// Fixed levels.
    Fixed { depth: u8, morph: u8 },
}

impl Default for FidelityRequest {
    fn default() -> Self {
        Self::Auto {
            budget: ResourceBudget::default(),
        }
    }
}

/// Network size the cost model needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CircuitSize {
    pub sensory: u64,
    pub hidden: u64,
    pub outputs: u64,
    /// Non-zero connections (matrix entries).
    pub connections: u64,
    /// Synapses (SONATA rows x nsyns).
    pub synapses: u64,
    /// Reconstructed morphology points available.
    pub morphology_points: u64,
    /// Cells with an ion-channel model (mechanisms inserted): the inputs
    /// of the conductance-based tier [`DEPTH_HH`].
    #[serde(default)]
    pub channel_cells: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LevelCost {
    pub depth: u8,
    pub morph: u8,
    pub step_ms: f64,
    pub memory_bytes: u64,
    pub fits: bool,
    pub executable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FidelityChoice {
    pub depth: u8,
    pub morph: u8,
    /// Deepest pair the stored data supports (what full fidelity means).
    pub deepest_available: (u8, u8),
    /// Minimum pair that keeps learning, adaptation and growth.
    pub minimum_learning: (u8, u8),
    pub budget: Option<ResourceBudget>,
    pub costs: Vec<LevelCost>,
    pub reason: String,
}

/// Estimated cost of a level, calibrated with `runner_step_bench` on
/// imported SONATA circuits (17 Dec 2026; x86-64 laptop, 16 threads, under
/// load): Allen 300_cells (300 + 100 cells, 45.7k connections) and the
/// MaleCNS MBON subset (97 + 97, 1.7k).
///
/// * Every step pays a fixed ~1 ms; connections dominate the rest, more
///   per connection with each dynamics tier.
/// * The procedural morphology (morph 1) adds per-step route work and,
///   above all, periodic morphology evolution (contact detection,
///   connectivity repair, migration): about one step in eight, costing
///   seconds per thousand connections. Amortised, that is ~0.4 ms per
///   connection per step, so on a real-time budget morph 1 suits small
///   circuits only. Larger ones keep their dynamics depth at morph 0.
/// * Memory: the dense matrices (f64 weights + u32 presence) and per-cell
///   state; morphology adds per-connection routes and arbors.
///
/// Raspberry Pi 5 workers are slower per core; recalibrate on the cluster.
pub fn estimate(size: &CircuitSize, depth: u8, morph: u8, budget: &ResourceBudget) -> LevelCost {
    let h = size.hidden as f64;
    let s = size.sensory as f64;
    let o = size.outputs as f64;
    let c = size.connections.max(1) as f64;
    let dense = 8.0 * (h * h + h * s + o * h) + 4.0 * (h * h + h * s + o * h);
    let cell = 2048.0 * (h + s + o) * (1.0 + depth as f64 * 0.5);
    let morph_bytes = match morph {
        0 => 0.0,
        1 => 600.0 * c + 4096.0 * h,
        2 => 600.0 * c + 64.0 * size.morphology_points as f64,
        _ => 600.0 * c + 160.0 * size.morphology_points as f64,
    };
    let memory = dense + cell + morph_bytes;
    // Time (ns): fixed step overhead, per connection and per cell by tier,
    // a dense scan, and morphology. The step parallelises weakly at these
    // sizes (cores^0.3); morphology evolution runs largely serial.
    const STEP_OVERHEAD_NS: f64 = 1.0e6;
    let per_conn_ns = [20.0, 50.0, 60.0, 70.0][depth.min(3) as usize];
    let per_cell_ns = [40.0, 90.0, 140.0, 190.0][depth.min(3) as usize];
    let (morph_par_ns, morph_serial_ns) = match morph {
        0 => (0.0, 0.0),
        1 => (180.0 * c, 4.0e5 * c),
        2 => (400.0 * c + 2.0 * size.morphology_points as f64, 4.0e5 * c),
        _ => (600.0 * c + 6.0 * size.morphology_points as f64, 4.0e5 * c),
    };
    let dense_scan_ns = 0.6 * (h * h + h * s);
    let cores = budget.cores.max(1) as f64;
    let par = libm::pow(cores, 0.3);
    let mut ns = STEP_OVERHEAD_NS
        + (per_conn_ns * c + per_cell_ns * (h + s + o) + morph_par_ns + dense_scan_ns) / par
        + morph_serial_ns;
    if budget.gpu && depth <= DEPTH_MAX {
        // Only bit-exact kernels are used; they cover the matrix products.
        ns -= 0.5 * dense_scan_ns / par;
    }
    if budget.fpaa_units > 0 {
        // Offloaded analogue kernels take cell dynamics off the CPU.
        ns -= (per_cell_ns * 0.5 * (h + s + o)).min(ns * 0.3) / par;
    }
    let step_ms = ns.max(0.0) / 1.0e6;
    let fits = step_ms <= budget.target_step_ms && memory <= budget.memory_bytes as f64;
    LevelCost {
        depth,
        morph,
        step_ms,
        memory_bytes: memory as u64,
        fits,
        executable: morph <= MORPH_EXECUTABLE_MAX,
    }
}

/// Choose the levels for a circuit.
pub fn choose(size: &CircuitSize, req: &FidelityRequest) -> FidelityChoice {
    let deepest_morph = if size.morphology_points > 0 { 3 } else { 1 };
    let deepest_depth = if size.channel_cells > 0 {
        DEPTH_HH
    } else {
        DEPTH_MAX
    };
    let deepest = (deepest_depth, deepest_morph);
    let minimum = (1, 0);
    let depth_max = depth_executable_max();
    match req {
        FidelityRequest::Fixed { depth, morph } => {
            let mut notes = Vec::new();
            if *depth > depth_max {
                notes.push(if *depth >= DEPTH_HH {
                    format!(
                        "dynamics tier {DEPTH_HH} (conductance-based, NMODL/HH) is reserved for the HH engine; running {depth_max}"
                    )
                } else {
                    format!("dynamics tier {depth} is not executable; running {depth_max}")
                });
            }
            if *morph > MORPH_EXECUTABLE_MAX {
                notes.push(format!(
                    "morphological level {morph} is stored but not yet executable, running {MORPH_EXECUTABLE_MAX}"
                ));
            }
            FidelityChoice {
                depth: (*depth).min(depth_max),
                morph: (*morph).min(MORPH_EXECUTABLE_MAX),
                deepest_available: deepest,
                minimum_learning: minimum,
                budget: None,
                costs: vec![],
                reason: if notes.is_empty() {
                    "fixed levels requested".into()
                } else {
                    format!("fixed levels requested; {}", notes.join("; "))
                },
            }
        }
        FidelityRequest::Auto { budget } => {
            let mut costs = Vec::new();
            for morph in 0..=deepest_morph {
                for depth in 0..=depth_max {
                    costs.push(estimate(size, depth, morph, budget));
                }
            }
            // Deepest executable pair that fits; morphology before dynamics
            // tiers above 1 (space and timing first), never below depth 1
            // when anything at depth >= 1 fits (learning needs it).
            let mut best: Option<&LevelCost> = None;
            for c in costs.iter().filter(|c| c.fits && c.executable) {
                let better = match best {
                    None => true,
                    Some(b) => {
                        (c.depth.min(1), c.morph, c.depth) > (b.depth.min(1), b.morph, b.depth)
                    }
                };
                if better {
                    best = Some(c);
                }
            }
            let (depth, morph, reason) = match best {
                Some(b) => (
                    b.depth,
                    b.morph,
                    format!(
                        "deepest executable level within {:.1} ms/step and {:.1} GiB on {} core(s): {:.2} ms, {:.2} GiB",
                        budget.target_step_ms,
                        budget.memory_bytes as f64 / (1u64 << 30) as f64,
                        budget.cores,
                        b.step_ms,
                        b.memory_bytes as f64 / (1u64 << 30) as f64
                    ),
                ),
                None => (
                    1,
                    0,
                    "nothing fits the budget: minimum learning level (depth 1, point neurons); the runtime controller lowers depth further only if it must, and the autoscaler adds compute first".into(),
                ),
            };
            FidelityChoice {
                depth,
                morph,
                deepest_available: deepest,
                minimum_learning: minimum,
                budget: Some(budget.clone()),
                costs,
                reason,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_circuit_runs_deepest_executable_and_big_one_backs_off() {
        let small = CircuitSize {
            sensory: 20,
            hidden: 300,
            outputs: 0,
            connections: 20_000,
            synapses: 60_000,
            morphology_points: 100_000,
            channel_cells: 0,
        };
        // Real-time on one Pi 5 worker: full dynamics, point neurons
        // (morphology evolution would cost seconds per step).
        let c = choose(&small, &FidelityRequest::default());
        assert_eq!((c.depth, c.morph), (DEPTH_MAX, 0), "{c:?}");
        assert_eq!(c.deepest_available, (3, 3));
        // A tiny circuit affords the procedural morphology too.
        let tiny = CircuitSize {
            hidden: 10,
            connections: 10,
            ..small
        };
        let c = choose(&tiny, &FidelityRequest::default());
        assert_eq!(
            (c.depth, c.morph),
            (DEPTH_MAX, MORPH_EXECUTABLE_MAX),
            "{c:?}"
        );
        let big = CircuitSize {
            hidden: 12_000,
            connections: 20_000_000,
            ..small
        };
        let c = choose(&big, &FidelityRequest::default());
        assert!(c.depth >= 1, "learning kept: {c:?}");
        assert!(
            (c.depth, c.morph) < (DEPTH_MAX, MORPH_EXECUTABLE_MAX),
            "{c:?}"
        );
        let fixed = choose(&small, &FidelityRequest::Fixed { depth: 2, morph: 3 });
        assert_eq!((fixed.depth, fixed.morph), (2, MORPH_EXECUTABLE_MAX));
    }

    #[test]
    fn hh_tier_is_reserved_and_reported() {
        let with_channels = CircuitSize {
            hidden: 10,
            connections: 50,
            morphology_points: 1_000,
            channel_cells: 10,
            ..CircuitSize::default()
        };
        let c = choose(&with_channels, &FidelityRequest::default());
        assert_eq!(c.deepest_available, (DEPTH_HH, 3));
        assert_eq!(c.depth, DEPTH_MAX);
        let f = choose(
            &with_channels,
            &FidelityRequest::Fixed {
                depth: DEPTH_HH,
                morph: 1,
            },
        );
        assert_eq!(f.depth, DEPTH_MAX);
        assert!(
            f.reason.contains("reserved for the HH engine"),
            "{}",
            f.reason
        );
    }
}
