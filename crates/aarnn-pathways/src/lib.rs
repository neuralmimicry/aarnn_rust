// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Biomimetic sensory pathways for AARNN bodies.
//!
//! A pathway is innate starting anatomy: populations of named cell types laid
//! out by the species' own rules (retinotopy, centre-surround, convergence
//! ratios, cell-type proportions), wired with signed synapses, and then grown,
//! pruned and tuned by experience under the same runtime rules as every other
//! AARNN network. Nothing here is a trained weight.
//!
//! * [`framework`] chooses which pathways a body gets from its biomimicry and
//!   how much detail to instantiate ([`framework::PathwayDepth`]).
//! * [`fragment`] is the exchange format every pathway module emits; fragments
//!   merge into one designed circuit.
//! * [`hubs`] holds the integration centres shared by several senses: the
//!   primate superior colliculus (multisensory orienting) and the insect
//!   steering, escape, backing and approach centre.
//! * [`snapshot`] writes a runner import snapshot (the single-hidden-layer
//!   format of `scripts/aarnn_circuit.py`).
//! * [`lattice`], [`transduction`] and [`vision`] are the eye-to-brain
//!   pathways (mammal/primate retina to LGN, V1 and SC; insect compound eye to
//!   lamina, medulla, lobula and lobula plate to descending neurons).
pub mod fragment;
pub mod framework;
pub mod hubs;
pub mod lattice;
pub mod snapshot;
pub mod transduction;
pub mod vision;
