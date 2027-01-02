// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Field limits. Each constant is the single source for both the JSON Schema
//! (`minimum` / `maximum` written by the UI-hint transforms in [`crate::ui`])
//! and the Rust validation in [`crate::validate`], so the form, the chat and
//! the server can never disagree about what is allowed.

/// An inclusive numeric range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limit {
    pub min: f64,
    pub max: f64,
}

impl Limit {
    pub const fn new(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    pub fn contains(&self, value: f64) -> bool {
        value.is_finite() && value >= self.min && value <= self.max
    }
}

/// Most values one scanned field may list.
pub const MAX_SCAN_VALUES: usize = 64;
/// Default most runs one experiment may expand to (overridable by the
/// service configuration, never above [`HARD_MAX_RUNS`]).
pub const DEFAULT_MAX_RUNS: usize = 256;
pub const HARD_MAX_RUNS: usize = 4096;

/// Simulated protocol length: 1 ms to 1 h.
pub const DURATION_MS: Limit = Limit::new(1.0, 3_600_000.0);
/// Development (growth) before the protocol: up to 24 h simulated.
pub const DEVELOPMENT_MS: Limit = Limit::new(0.0, 86_400_000.0);
/// Integration step override. The network's own step is the default; the
/// range keeps the Euler/AARNN kernels inside their validated regime.
pub const DT_MS: Limit = Limit::new(0.005, 1.0);
pub const V_INIT_MV: Limit = Limit::new(-120.0, 0.0);
/// Membrane capacitance used to convert injected current to a voltage step.
pub const CAPACITANCE_PF: Limit = Limit::new(1.0, 10_000.0);
pub const SEED: Limit = Limit::new(0.0, u64::MAX as f64);
pub const NEUROMOD_LEVEL: Limit = Limit::new(0.0, 1.0);
pub const AARNN_DEPTH: Limit = Limit::new(1.0, 16.0);

pub const PERCENT: Limit = Limit::new(0.0, 100.0);
pub const TIME_MS: Limit = Limit::new(0.0, 86_400_000.0);
pub const OFFSET_MS: Limit = Limit::new(-3_600_000.0, 3_600_000.0);
pub const INTERVAL_MS: Limit = Limit::new(0.01, 3_600_000.0);
pub const REPETITIONS: Limit = Limit::new(1.0, 100_000.0);
pub const STIM_DURATION_MS: Limit = Limit::new(0.01, 3_600_000.0);
/// Absolute injected current, nA.
pub const CURRENT_NA: Limit = Limit::new(-100.0, 100.0);
pub const CURRENT_SD_NA: Limit = Limit::new(0.0, 100.0);
/// Relative current, percent of each cell's rheobase.
pub const RHEOBASE_PERCENT: Limit = Limit::new(-1000.0, 1000.0);
pub const RHEOBASE_SD_PERCENT: Limit = Limit::new(0.0, 1000.0);
pub const FREQUENCY_HZ: Limit = Limit::new(0.0, 10_000.0);
pub const RATE_HZ: Limit = Limit::new(0.0, 1_000.0);
pub const PHASE_DEG: Limit = Limit::new(-360.0, 360.0);
pub const TAU_MS: Limit = Limit::new(0.01, 100_000.0);
pub const PULSE_WIDTH_MS: Limit = Limit::new(0.01, 3_600_000.0);
pub const WEIGHT_FACTOR: Limit = Limit::new(0.0, 10.0);
pub const RECORD_DT_MS: Limit = Limit::new(0.005, 1_000.0);
pub const BIN_MS: Limit = Limit::new(0.1, 60_000.0);
pub const FRACTION: Limit = Limit::new(0.0, 1.0);
pub const THRESHOLD_OFFSET_MV: Limit = Limit::new(-50.0, 50.0);
pub const PARAMETER_SCALE: Limit = Limit::new(0.0, 10.0);
/// Body start position in the world plane.
pub const POSITION_M: Limit = Limit::new(-1_000.0, 1_000.0);
/// Longest real-robot episode (10 minutes).
pub const REAL_ROBOT_MAX_MS: f64 = 600_000.0;
/// Most runs in one real-robot campaign.
pub const REAL_ROBOT_MAX_RUNS: usize = 8;
pub const REAL_TIME_FACTOR: Limit = Limit::new(0.01, 100.0);
pub const DIST_ANY: Limit = Limit::new(-1.0e9, 1.0e9);
pub const DIST_POSITIVE: Limit = Limit::new(0.0, 1.0e9);

/// Most neurons one voltage or current recording may sample.
pub const MAX_TRACE_NEURONS: usize = 4096;
/// Most explicit neuron ids in one set.
pub const MAX_IDS: usize = 1_000_000;
/// Most explicit timestamps or spike times in one element.
pub const MAX_EXPLICIT_TIMES: usize = 100_000;
/// Most generated input spikes per run before the compiler refuses.
pub const MAX_GENERATED_SPIKES: usize = 20_000_000;
/// Most named elements in one dictionary block.
pub const MAX_BLOCK_ENTRIES: usize = 256;
/// Most characters in a block or element name.
pub const MAX_NAME_LEN: usize = 64;
/// Largest experiment spec (bytes of JSON), on every path (forms, tools,
/// HTTP bodies).
pub const MAX_SPEC_BYTES: usize = 256 * 1024;
/// Largest total of expanded run specs (spec bytes times runs), so a large
/// spec cannot be multiplied by a large scan.
pub const MAX_EXPANDED_BYTES: usize = 64 * 1024 * 1024;
/// Most PSTH bins one analysis may produce per run.
pub const MAX_PSTH_BINS: usize = 100_000;
pub const MAX_TEXT_LEN: usize = 4_000;

/// Most characters of a signal formula.
pub const MAX_FORMULA_LEN: usize = 512;
/// Deepest nesting of brackets, signs and powers in a formula. It bounds the
/// recursion of the parser.
pub const MAX_FORMULA_DEPTH: usize = 32;
/// Most operations of a formula per sample. It bounds the time one sample
/// takes inside a simulation step, and the evaluation stack.
pub const MAX_FORMULA_OPS: usize = 256;
/// Most named parameters of a formula.
pub const MAX_FORMULA_PARAMETERS: usize = 16;
/// Most samples of one signal at the step it is checked for: a preview holds
/// every sample (8 bytes each, so 8 MiB).
pub const MAX_SIGNAL_SAMPLES: u64 = 1 << 20;
/// Most sweeps of one signal.
pub const MAX_SIGNAL_SWEEPS: u32 = 1_000_000;
/// Largest magnitude of any level of a signal. Far above every physical
/// range of the sites, which set their own limits; it keeps sums finite.
pub const MAX_SIGNAL_LEVEL: f64 = 1.0e9;
/// Largest CSV text a signal is read from.
pub const MAX_SIGNAL_CSV_BYTES: usize = 32 * 1024 * 1024;
