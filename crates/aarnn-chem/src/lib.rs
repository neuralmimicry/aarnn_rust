// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # aarnn-chem: simulated chemistry for AARNN worlds
//!
//! One engine-agnostic model of the chemical senses' physical stimulus:
//!
//! - [`species`]: chemical species with sourced physical properties
//!   (diffusivity in air, Henry's law solubility, vapour pressure);
//! - [`geometry`] and [`scenery`]: the world's colliders as solids on a
//!   uniform grid; walls, lids and closed containers stop transport;
//! - [`transport`]: finite-volume advection-diffusion, deterministic and
//!   split into tiles that give the same bits as the whole grid (the basis
//!   of the distributed chemistry service);
//! - [`sources`]: what animals and the open air release;
//! - [`receptor`] and [`door`]: receptor transduction with provenance-checked
//!   parameters (fly ORNs from DoOR, GRNs from primary papers).
//!
//! Chemistry supplies only the stimulus. What an animal does with it is up
//! to its network.
//!
//! Every parameter carries a [`provenance::Provenance`]; the loaders refuse
//! values without one.

pub mod csv;
pub mod door;
pub mod geometry;
pub mod provenance;
pub mod receptor;
pub mod scenery;
pub mod sources;
pub mod species;
pub mod transport;
