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
//!
//! Distributed FPAA access (any node, any host):
//!
//! - [`gateway`]: `fpaa-gateway`, one per FPAA host: slot leases and the
//!   sanctioned operations over HTTP, in front of the loopback-only
//!   `pika serve`; heartbeats to the AMES hub.
//! - [`lease`]: the lease rules (exclusive chips, TTL, fair queueing).
//! - [`access`]: `service_access` authentication (`fpaa:*`).
//! - [`remote`]: a gateway's board as an [`FpaaBoard`] on the node.
//! - [`pool`]: every reachable board as one [`FpaaBoard`], by locality and
//!   round trip, discovered through the hub.
//! - [`demand`]: the node's FPAA demand, reported to the hub.
//! - [`mock_pika`]: a stand-in for `pika serve` (tests, simulated gateways).
//! - [`working`]: what "working" means for each use of an AMES circuit or
//!   kernel design; the hub publishes and nodes accept only working ones.

pub mod access;
pub mod board;
pub mod catalogue;
pub mod circuit;
pub mod demand;
pub mod evolution;
pub mod gateway;
pub mod hub_sync;
pub mod lease;
pub mod mock_pika;
pub mod orchestrator;
pub mod pool;
pub mod remote;
pub mod rng;
pub mod runtime;
pub mod selection;
pub mod simulate;
pub mod summary;
pub mod synthetic;
pub mod telemetry;
pub mod working;

pub use board::{FpaaBoard, FpaaSlot, PikaServeBoard, SimulatedBoard, SimulatedBoardConfig};
pub use catalogue::{Catalogue, KernelId, MigrationStage};
pub use demand::DemandReportConfig;
pub use hub_sync::CircuitPushConfig;
pub use orchestrator::{
    Command, Decision, DecisionEvent, DemandSnapshot, Orchestrator, OrchestratorConfig,
    RhythmSource, decision_digest,
};
pub use pool::{FpaaPool, PoolConfig, PoolSpec};
pub use remote::{ClientConfig, RemoteBoardConfig, RemoteFpaaBoard};
pub use runtime::{OrchestratorHandle, RuntimeConfig, RuntimeStats};
pub use summary::{DecisionSummary, SummaryReport};
pub use telemetry::{ActivityFrame, LayerFrame};
