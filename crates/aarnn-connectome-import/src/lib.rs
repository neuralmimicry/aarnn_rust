// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Connectome import for the AARNN connectome explorer.
//!
//! Converts a published connectome release into the explorer's sparse
//! interchange `aarnn-explorer-sparse-v1`, following the real-data procedure
//! of `docs/connectome-explorer/drosophila.md` section 2: exact integer IDs,
//! per-neuron role, cell type, transmitter-derived sign source and measured
//! position, synapse counts on edges, source-file checksums, and declared
//! dynamics (`count-sign-scale` with an explicit scale and assumption
//! version). The first supported release is BANC v888 (Bates et al. 2026);
//! see `docs/connectome-explorer/banc-leg-extract.md`.
//!
//! Modules:
//! - [`feather`]: Arrow IPC (feather v2) reading;
//! - [`banc`]: BANC metadata and edge list;
//! - [`config`]: the extraction configuration;
//! - [`extract`]: selection and conversion;
//! - [`suite`]: open-loop contract generation;
//! - [`body`]: motor-neuron to body-actuator mapping;
//! - [`closed_loop`]: closed-loop body profile and trace scoring.

pub mod banc;
pub mod bio;
pub mod body;
pub mod channels;
pub mod closed_loop;
pub mod config;
pub mod csr;
pub mod dataset;
pub mod extract;
pub mod eye_lattice;
pub mod feather;
pub mod fly_motor;
pub mod inspect;
pub mod photoreceptors;
pub mod retention;
pub mod suite;
pub mod vision;
