// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN FPAA orchestrator: decides, while networks run and grow, how to
//! use the FPAAs to serve them.
//!
//! - [`telemetry`]: per-layer rate, dominant rhythm, spectral
//!   concentration, growth and health from the Runner's activity frames.
//! - [`catalogue`]: the kernels that can be chosen, with honest status
//!   (measured on the Pi.Ka, software only, or unavailable and why).
//! - [`selection`]: demand, hard constraints, Pareto front, Thompson
//!   sampling, hysteresis, and the FPAA oscillator allocator.
//! - [`evolution`]: (1+1)-ES with the 1/5th rule per assignment, judged on
//!   noisy windows, with an elite archive for new and grown layers.
//! - [`board`]: the FPAA (`pika serve`, or a simulated board).
//! - [`circuit`]: the provenance log of validated, improving FPAA circuits
//!   (reproduction bytes, PCB-ready SPICE netlist, AARNN kernel portion).
//! - [`orchestrator`]: the decision loop, [`Command`]s for the Runner and
//!   the [`Decision`] log (the replay source).
//! - [`runtime`]: the loop on its own thread behind non-blocking queues.
//! - [`synthetic`]: a stand-in network for `simulate`, `hil` and tests.
//! - [`simulate`]: the loop on the synthetic network, deterministic.

pub mod board;
pub mod catalogue;
pub mod circuit;
pub mod evolution;
pub mod orchestrator;
pub mod rng;
pub mod runtime;
pub mod selection;
pub mod simulate;
pub mod synthetic;
pub mod telemetry;

pub use board::{FpaaBoard, FpaaSlot, PikaServeBoard, SimulatedBoard, SimulatedBoardConfig};
pub use catalogue::{Catalogue, KernelId};
pub use orchestrator::{
    Command, Decision, DecisionEvent, Orchestrator, OrchestratorConfig, RhythmSource,
    decision_digest,
};
pub use runtime::{OrchestratorHandle, RuntimeConfig, RuntimeStats};
pub use telemetry::{ActivityFrame, LayerFrame};
