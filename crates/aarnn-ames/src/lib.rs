// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AMES: AARNN Morphoelectrical Synthesis.
//!
//! Searches for analogue (FPAA), digital (FPGA) and software
//! implementations of an AARNN structure that keep a validated biological
//! reference, and reports biological fidelity and functional equivalence as
//! separate verdicts on held-out stimuli. Offline only: AMES reads network
//! JSON and snapshots and never runs inside the engine's `Runner`.
//!
//! Module names follow the AMES specification (docs/ames/README.md). Every
//! hardware number AMES produces is SIMULATED unless a hardware-in-the-loop
//! target measured it.

pub mod biological_reference;
pub mod circuit_generator;
pub mod circuit_ir;
pub mod circuit_simulator;
pub mod distributed_scheduler;
pub mod electrophysiology_model;
pub mod error;
pub mod experiment;
pub mod fidelity_evaluator;
pub mod fpaa_calibration;
pub mod fpaa_resource_model;
pub mod fpaa_subthreshold;
pub mod gnat_analysis;
pub mod hardware_compiler;
pub mod hardware_in_loop;
pub mod kernel_active_dendrite;
pub mod kernel_adaptive_threshold;
pub mod kernel_gap_junction;
pub mod kernel_nmda_gate;
pub mod kernel_registry;
pub mod kernel_soma;
pub mod kernel_stp;
pub mod kernel_subthreshold;
pub mod kernel_subthreshold_soma;
pub mod kernel_synaptic_filter;
pub mod kernel_triplet;
pub mod morphology_extractor;
pub mod optimisation_engine;
pub mod phenotype_registry;
pub mod resource_estimator;
pub mod rhythm_hil;
pub mod stimulus;
pub mod subthreshold_simulator;
pub mod time_multiplex;
pub mod util;
pub mod whole_brain;
