// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! SONATA circuits (Blue Brain Project / Open Brain Institute, Allen BMTK)
//! for AARNN.
//!
//! * [`import`] reads a circuit, whole or a selection, into a
//!   [`store::CircuitStore`]: every HDF5 dataset and attribute with its
//!   datatype, the type tables, node sets, configs, dynamics JSON, model
//!   templates, mechanisms and morphologies (SWC, ASC, H5).
//! * [`store::CircuitStore::export`] writes it back as SONATA and
//!   [`store::CircuitStore::diff`] compares two stores field by field.
//! * [`map`] turns a store into an AARNN network snapshot.
//!
//! Pure Rust: the HDF5 layer is `hdf5-reader`/`hdf5-writer`, no libhdf5.

pub mod check;
pub mod cli;
pub mod config;
pub mod csv;
pub mod h5;
pub mod import;
pub mod inspect;
pub mod map;
pub mod morph;
pub mod nodeset;
pub mod store;
pub mod table;
pub mod topology;

pub use import::{Hooks, ImportOptions, Progress, import};
pub use inspect::{CircuitSummary, inspect};
pub use store::CircuitStore;
