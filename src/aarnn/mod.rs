// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN-specific algorithm partitions.
//!
//! The broader project mixes platform concerns (UI, Webots, distributed transport,
//! operators, deployment) with the neural engine itself. This namespace isolates the
//! software reference implementations of the biologically motivated AARNN kernels so
//! they can be replaced one block at a time by future hardware backends.
//!
//! The boundaries are intentionally aligned with likely FPAA substitution points:
//! - `dynamics`: weighted current summation, synaptic filtering, gap coupling,
//!   diffusion-like field modulation, and active dendritic shaping.
//! - `plasticity`: short-term plasticity, long-timescale weight constraints, and
//!   probabilistic release logic.
//! - `transmission`: morphology-aware path delay and attenuation.
//!
//! In software these modules are pure or near-pure functions. In an FPAA-oriented
//! deployment the same seams can be mapped to configurable analog blocks, floating-gate
//! vector-matrix multipliers, OTA-C filters, capacitor state, diffusor meshes, or a
//! hybrid analog-plus-supervisory control loop.

/// Conduction length along a presynaptic axon tree (soma to bouton).
#[cfg(feature = "morpho")]
pub mod axon_path;
/// Current-domain and state-update primitives for AARNN signal propagation.
pub mod dynamics;
/// Per-edge plasticity bounds (reference efficacies) and dopamine-gated plasticity sites.
pub mod edge_bounds;
/// Row-parallel dense passes and the amortised slow homeostatic maintenance.
pub mod maintenance;
/// Dopamine / serotonin / noradrenaline / acetylcholine modulation of synaptic transmission.
pub mod neuromodulation;
/// Retuning of NMDA synapses tuned under the legacy gate for the Mg2+ block.
pub mod nmda_retune;
/// Synaptic resource updates, release modeling, and long-timescale plasticity constraints.
pub mod plasticity;
/// Row-sparse weight storage (complete connectomes) and its row views.
pub mod sparse;
/// Morphology-aware conduction delay and attenuation utilities.
pub mod transmission;
