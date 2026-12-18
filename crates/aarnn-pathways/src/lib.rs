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
//! * [`audition`], [`olfaction`] and [`sonar`] are the ear, nose and
//!   ultrasound pathways (mammal cochlear nucleus/olive to IC, MGB, A1 and
//!   SC; olfactory bulb to piriform, tubercle, amygdala and entorhinal
//!   cortex; insect tympanal ears or Johnston's organ, antennal lobe to
//!   mushroom body and lateral horn; bat-like echo delay, cross-species on
//!   the insect). Their receptor organs run body-side in `aarnn_embodiment`;
//!   [`periphery`] drives them and turns their spikes into sensor events.
pub use aarnn_embodiment;

pub mod audition;
pub mod fragment;
pub mod framework;
pub mod hubs;
pub mod lattice;
pub mod olfaction;
pub mod periphery;
pub mod snapshot;
pub mod sonar;
pub mod transduction;
pub mod vision;
