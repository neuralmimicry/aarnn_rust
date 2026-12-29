// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Neuro explorer: native AARNN equivalents of a model-platform's explore,
//! analyse and single-cell features, shared by the desktop (egui) and web
//! GUIs. Everything here works on AARNN networks (live or saved snapshots)
//! and on files the user imports; nothing calls an external service.
//!
//! * [`library`] (a): local catalogue of networks, SONATA circuits,
//!   morphologies, NMODL mechanisms and recordings, with species, region,
//!   cell type and neuron-topology facets and licence/provenance.
//! * [`network`] + [`analytics`] (b): node statistics, pathway connectivity
//!   matrices, degree/weight/delay distributions, E/I balance and
//!   drill-down from a matrix cell to its connections. Scans are chunked so
//!   a live network is only ever read-locked briefly.
//! * [`morph`] (c): morphology loading (SWC/ASC/H5 through `aarnn_sonata`),
//!   topology class and spike-initiation zone (`aarnn_sonata::topology`),
//!   morphometrics, render geometry and side-by-side comparison;
//!   [`measure`] gives the standard (NeuroM-named) measurements per
//!   structural domain.
//! * [`single_neuron`] (d): compartmental single-cell simulation with
//!   step/ramp/noise and e-code style protocol families, run on a worker
//!   with the AARNN kernels at a depth tier chosen from the resource policy.
//! * [`form`]: the experiment-form adapter. Forms are generic, driven by
//!   UI hints (`group`, `group_order`, `ui_element`), and every numeric
//!   field takes a value or a list; lists expand into a scan (grid) of
//!   runs. Both GUIs render the same schema, so a form filled in by a chat
//!   assistant is shown as a per-field diff ([`form::diff`]) the user
//!   accepts or rejects before anything runs.
//! * [`embody`]: put a network in a body. Lists the bodies of the
//!   embodiment registry with the engines that can host them (Webots,
//!   MuJoCo, Unreal, Unity, Isaac, the real Freenove hexapod), checks the
//!   binding channel by channel, and [`launch`] starts a simulated body
//!   with the network through the existing adapters.
//! * [`sonata_ops`]: SONATA circuits in the explorer: conversion with
//!   progress and cancel, the fidelity ladder, streamed edge statistics at
//!   bounded memory, stored morphometrics, the ion-channel index, body
//!   bindings and plain-English errors.
//! * [`channels`] (f): ion-channel explorer over the channel index.
//! * [`synaptome`] (e): synapse inputs placed on a morphology and driven
//!   in the single-neuron simulation.
//! * [`campaign`] (h): grid and coupled scans as background jobs with a
//!   per-campaign summary.
//! * [`atlas`] (i): a brain-region tree over the library.
//!
//! Design and later phases: `docs/execplans/neuro-explorer.md`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

pub mod analytics;
pub mod atlas;
pub mod campaign;
pub mod channels;
pub mod embody;
pub mod form;
pub mod launch;
pub mod library;
pub mod measure;
pub mod morph;
pub mod network;
pub mod single_neuron;
pub mod sonata_ops;
pub mod synaptome;

/// Progress of a long task: `stage` names the step, `done`/`total` count
/// its units (`total` 0 when unknown).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProgressState {
    pub stage: String,
    pub done: u64,
    pub total: u64,
    pub message: String,
}

impl ProgressState {
    /// Fraction done, when the total is known.
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32)
    }
}

/// Cancel flag and progress of a background task, shared between the
/// worker and the GUI (or a web job registry).
#[derive(Clone, Debug, Default)]
pub struct Task {
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<Mutex<ProgressState>>,
}

impl Task {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn report(&self, stage: &str, done: u64, total: u64, message: impl Into<String>) {
        if let Ok(mut p) = self.progress.lock() {
            p.stage = stage.to_string();
            p.done = done;
            p.total = total;
            p.message = message.into();
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ProgressState {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }

    /// The SONATA crate's hooks reporting into this task.
    pub fn sonata_hooks(&self) -> aarnn_sonata::Hooks {
        let progress = self.progress.clone();
        aarnn_sonata::Hooks {
            progress: Some(Arc::new(move |p: &aarnn_sonata::Progress| {
                if let Ok(mut s) = progress.lock() {
                    s.stage = p.stage.to_string();
                    s.done = p.done;
                    s.total = p.total;
                    s.message = p.message.clone();
                }
            })),
            cancel: Some(self.cancel.clone()),
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_phase2;

/// Threads of the explorer's own worker pool: `NM_NEURO_EXPLORER_THREADS`,
/// else a quarter of the cores (at least one).
pub fn worker_threads() -> usize {
    std::env::var("NM_NEURO_EXPLORER_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| (n.get() / 4).max(1))
                .unwrap_or(1)
        })
}

/// Run `f` on the explorer's own Rayon pool, so simulations and scans never
/// queue work on the global pool a running network steps on.
#[cfg(feature = "parallel")]
pub fn run_isolated<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    use std::sync::OnceLock;
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(worker_threads())
            .thread_name(|i| format!("neuro-explorer-{i}"))
            .build()
            .ok()
    });
    match pool {
        Some(p) => p.install(f),
        None => f(),
    }
}

/// Run `f` (no Rayon in this build).
#[cfg(not(feature = "parallel"))]
pub fn run_isolated<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    f()
}
