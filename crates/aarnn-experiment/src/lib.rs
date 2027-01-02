// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN experiments: a typed, schema-described spec a person (or an
//! assistant) writes, and an asynchronous job service that validates,
//! estimates and runs it.
//!
//! - [`spec`]: the experiment spec (initialise, neuron sets, timestamps,
//!   distributions, stimuli, recordings, manipulations, embodiment,
//!   analyses). Any number may be a list: a scan axis.
//! - [`schema`]: the published JSON Schema with units, limits and UI hints,
//!   and a checker for it.
//! - [`validate`]: structured, typed validation issues.
//! - [`campaign`]: grid and coupled scan expansion and digests.
//! - [`estimate`]: the data-driven resource and credit estimate.
//! - [`program`]: the deterministic per-step stimulus program and recorder.
//! - [`signal`]: signals for interactive clamps, previewed and injected by
//!   the same code; [`formula`]: the closed formula language for them.
//! - [`service`]: submit, status, cancel, results, progress, quotas,
//!   idempotency, accounting and bounded storage over a [`service::RunExecutor`].
//! - [`form`]: propose-with-diff form editing with RFC 6902 JSON Patch.
//! - [`library`]: templates, bodies, worlds, protocols and the example
//!   gallery.

#[macro_use]
pub mod ui;
pub mod analysis;
pub mod artefacts;
pub mod campaign;
pub mod error;
pub mod estimate;
pub mod form;
pub mod formula;
pub mod library;
pub mod limits;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
pub mod network;
pub mod program;
pub mod rng;
pub mod scan;
pub mod schema;
pub mod service;
pub mod signal;
pub mod spec;
pub mod validate;
mod waveform;

pub use error::ExperimentError;
pub use service::{ExperimentService, RunExecutor, ServiceConfig};
pub use spec::ExperimentSpec;
