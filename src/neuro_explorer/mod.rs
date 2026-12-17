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
//!   MuJoCo, Unreal, Unity, Isaac, the real Freenove hexapod) and how the
//!   network's inputs and outputs fit the body.
//!
//! Design and later phases: `docs/execplans/neuro-explorer.md`.

pub mod analytics;
pub mod embody;
pub mod form;
pub mod library;
pub mod measure;
pub mod morph;
pub mod network;
pub mod single_neuron;

#[cfg(test)]
mod tests;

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
