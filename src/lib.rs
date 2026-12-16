// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # AARNN Library
//!
//! This library provides the core engine for the neuromorphic simulation project.
//! While the primary entry point is the binary in `src/main.rs`, this library
//! exposes internal modules to support:
//! 1. Integration testing
//! 2. Usage examples (found in `examples/`)
//! 3. Foreign Function Interface (FFI) for C++/Python integration
//!
//! ## Workflow
//! Typically, a simulation is configured via `config`, a `network` is constructed,
//! and the `sim` module handles the execution of the neural dynamics over time.
//! `runner` provides higher-level orchestration, while modules like `distributed`,
//! `rdma`, and `shmem` support scaling across multiple processes or nodes.

#[macro_use]
/// Observability tools for logging, probing, and data export.
pub mod obs;

/// AARNN-specific algorithm kernels partitioned into replaceable modules.
pub mod aarnn;
/// Address-Event Representation (AER) encoding/decoding.
pub mod aer;
/// Optional AER <-> CAN conversion helpers for robotic endpoints.
pub mod aer_can;
/// Versioned bounded AER-over-transport session protocol.
pub mod aer_transport;
/// Shared filesystem-backed auth/session stores used by scaled frontends.
pub mod auth_store;
/// Single-writer authoritative shard boundary for durable causal execution.
pub mod authoritative_shard;
/// Orchestrator capacity policy: more nodes and FPAA offload before any
/// automatic AARNN depth reduction.
pub mod autoscale;
/// Whole-brain transfer session composing stable executor sources, durable
/// destination reconstruction, group fencing and placement publication.
pub mod brain_migration_session;
/// Component-scoped local causal reference executor.
pub mod causal;
/// Generated causal gRPC conversion and bounded stream validation seam.
pub mod causal_transport;
/// Shared Refiner/Postgres-backed auth and token client helpers.
pub mod central_auth;
/// Versioned, bounded network transfer and immutable publication of stable
/// executor checkpoint sets.
pub mod checkpoint_transfer;
/// Deterministic assembly and validation of complete cluster shard snapshots.
pub mod cluster_snapshot;
/// Configuration structures for neurons, learning rules, and network topology.
pub mod config;
/// Asynchronous GVT and distributed consistent-cut coordination.
pub mod consistent_cut;
/// Reliable bounded causal data-plane reference types.
pub mod data_plane;
/// Deployment modes, topology intent, and infrastructure autodetection helpers.
pub mod deployment;
/// Stable identities, superdense logical time and deterministic reference primitives.
pub mod deterministic;
/// Fenced causal WAL and immutable checkpoint reference storage.
pub mod durability;
/// User-agnostic engine facade around `Runner`.
pub mod engine;
/// Explicitly consented independent-brain federation links.
pub mod federation;
/// Explicit bounded global-field events for causal execution.
pub mod field_events;
/// FPAA discovery, verification, and routing helpers.
pub mod fpaa;
/// Link between a directly stepped runner and the FPAA orchestrator.
pub mod fpaa_link;
/// Persistent, shared-filesystem-backed FPV render jobs for the web interface.
pub mod fpv_render_jobs;
/// Rust output generated from the versioned management protobuf schema.
pub mod generated_management;
/// Measured neuron transfer curves for Evelyn knowledge regions.
pub mod knowledge;
/// Many knowledge regions (the experts of mixture-of-experts layers) served
/// by one process.
pub mod knowledge_bank;
/// Transformer feed-forward layers executed as AARNN neuron meshes.
pub mod knowledge_region;
/// Out-of-band, framed delivery of large `LoadNetwork` payloads.
pub mod load_payload;
/// Opt-in live managed-network durability owner.
pub mod managed_durability;
/// Bounded placement-aware runtime for partial stable-shard workers.
pub mod managed_partial_shard_runtime;
/// Runtime ownership and generation-admission boundary for stable virtual shards.
pub mod managed_shard_runtime;
/// Explicitly registered stable-ID executor adapter for the managed node loop.
#[cfg(feature = "stable_executor_live")]
pub mod managed_stable_executor;
/// Orchestrator-authorised versioned management reference types.
pub mod management;
/// Staged migration, canary and rollback evidence.
pub mod migration;
/// Quorum lease, transfer and registry cutover composition.
pub mod migration_coordinator;
/// Orchestrator-owned registration and asynchronous dispatch for live
/// migration executors.
pub mod migration_executor;
/// Brain-wide barrier for multi-shard migration cutovers.
pub mod migration_group;
/// Durable, fenced brain-wide migration operation journal.
pub mod migration_operation;
/// Bounded checkpoint transfer and placement cutover evidence.
pub mod migration_transfer;
#[cfg(feature = "mobile_android")]
/// Bounded JNI control surface for the official Android shell.
pub mod mobile_ffi;
/// Platform-neutral mobile lifecycle, checkpoint and capability contracts.
pub mod mobile_runtime;
/// Portable stable morphology, constrained-growth, route-timing and display contracts.
pub mod morphology_contract;
/// Independent-brain fair scheduler and resource placement reference types.
pub mod multi_brain;
/// Core neural network data structures including layers, neurons, and synapses.
pub mod network;
pub(crate) mod neuron_kernels;
pub mod nmchain;
/// Shared mTLS/session identity checks for inter-node transport.
pub(crate) mod node_auth;
/// Bounded partial-worker adapter for physically distributed virtual shards.
pub mod partial_shard_executor;
/// Governed peripheral sessions, USB AER admission and fenced effects.
pub mod peripheral;
/// Deterministic virtual-shard placement and fenced migration contracts.
pub mod placement;
/// Live stable-executor placement reconciliation and per-node activation
/// command generation. This remains behind the explicit live-executor gate.
#[cfg(feature = "stable_executor_live")]
pub mod placement_automation;
/// Deterministic hysteresis, budget and residence gate for automatic movement.
pub mod placement_controller;
/// Authoritative stable-shard placement registry and crash-safe apply boundary.
pub mod placement_registry;
/// Deterministic failover/rejoin and RPO/RTO evidence contracts.
pub mod recovery;
/// Scientific/numerical validation profiles and reproducible reports.
pub mod scientific_validation;
/// Shared service-visibility and authorisation helpers used across browser and API surfaces.
pub mod service_access;
/// Deterministic multi-shard stable-ID biological execution fabric.
pub mod shard_executor;
/// Simulation engine responsible for time-stepping and state updates.
pub mod sim;
/// Shared spike input/output encoders, transports, and profile-specific adapters.
pub mod spike_io;
/// Fenced transactional commit boundary for stable-executor rehearsals.
pub mod stable_executor_authority;
/// Durable actor handoff for stable multi-shard executor cuts.
pub mod stable_executor_durable;
/// Immutable filesystem checkpoint sets for the stable multi-shard executor.
pub mod stable_executor_store;
/// Crash-safe per-destination handoff log for physically distributed shards.
pub mod stable_outbound;
/// Explicit versioned bootstrap and recovery contract for stable runtimes.
#[cfg(feature = "stable_executor_live")]
pub mod stable_runtime_bootstrap;
/// Placement-authorised concurrent dispatch over durable stable-shard streams.
pub mod stable_shard_dispatch;
/// Versioned durable protobuf data plane for physically distributed stable
/// shard workers.
pub mod stable_shard_transport;
/// Stable-ID executor worker capability and registration contract.
pub mod stable_worker;
/// UDP-based AER stimuli IO bridge.
pub mod stimuli;
#[cfg(feature = "superdense_executor")]
/// Feature-gated local superdense adapter for the legacy biological kernel.
pub mod superdense;
/// Shared presentation-only visualisation stages and adaptive detail policy.
pub mod visualization;

#[cfg(feature = "robot_io")]
/// Bridge for interfacing with external robotic systems or simulators (e.g., Webots).
pub mod bridge;

/// Central backups of the owners' live state, per layer group (D7).
pub mod central_backup;
/// The cluster state lock with a per-call-site hold-time watchdog.
pub mod cluster_lock;
/// Components for distributed simulation across multiple nodes.
pub mod distributed;
/// Lock-step reference execution of a network split into hidden-layer shards.
pub mod layer_shard;
/// Lock-step neuron-range shard groups that drive one embodiment.
pub mod neuron_shard;
/// Heartbeat silence a known stall explains: the eviction stall discount.
pub mod node_liveness;
/// How a worker node loads networks without disturbing the ones it runs.
pub mod node_loads;
/// N5: large networks kept off the shared brain's node.
pub mod node_sharing;
#[cfg(feature = "openmpi")]
/// OpenMPI bootstrap and transport helpers.
pub mod openmpi_runtime;
/// Remote Direct Memory Access (RDMA) backend for low-latency distributed communication.
pub mod rdma;
/// Orchestration logic for running simulations in various modes.
pub mod runner;
/// Persistent runtime middleware for multi-user workspaces and scheduling.
pub mod runtime;
/// Shared request/response models and clients for runtime-facing frontends.
pub mod runtime_api;
/// Shadow feeds: a live network's external sensory input copied to networks
/// whose outputs drive nothing (orchestrator).
pub mod shadow_feed;
/// Seed configuration of the regrown shared brain.
pub mod shared_brain_seed;
/// Shared file/lease primitives for runtime coordination on PVC-backed deployments.
pub mod shared_fs;
/// Bounded-frame transfer for complete network snapshots.
pub mod snapshot_transfer;
/// Per-network step gaps and depth on a worker node, logged and exported.
pub mod step_watch;
/// Hosted tenancy: subscription entitlements and quota decisions for
/// customer-owned runtime workspaces.
pub mod tenancy;

#[cfg(feature = "growth3d")]
/// Topological and spatial layout definitions for 3D neural growth.
pub mod topology;

/// Deterministic hierarchy for communication-aware network, area, layer and
/// sub-shard planning. Physical host placement is selected from measured
/// latency and explicit resource limits.
pub mod hierarchical_sharding;
/// Versioned biological topology and conservative component planning.
pub mod topology_model;

#[cfg(feature = "morpho")]
/// Morphological growth and developmental simulation logic.
pub mod morphology;

#[cfg(feature = "ui")]
/// Data providers for the real-time visualization UI.
pub mod providers;

#[cfg(feature = "ui")]
/// Real-time visualization interface.
pub mod ui;

#[cfg(feature = "opencl")]
/// Backend-agnostic GPU runtime facade used by OpenCL/CUDA execution.
pub mod gpu_api;

#[cfg(feature = "opencl")]
/// OpenCL kernels and host-side drivers for GPGPU acceleration.
pub mod cl_compute;
#[cfg(feature = "opencl")]
/// The accelerator taken and given back through nm-gpu.
pub mod gpu_lease;

#[cfg(feature = "ffi_bridge")]
/// C-compatible interfaces for external language bindings.
pub mod ffi;

#[cfg(feature = "shmem")]
/// Shared memory communication primitives for high-performance inter-process data exchange.
pub mod shmem;

/// Genetic Algorithm for parameter optimization.
pub mod ga;

/// Resource and thermal monitoring.
pub mod monitor;

/// Optional CPU-core affinity helpers for proactive thread distribution.
pub mod affinity;

/// The model path computes transcendental functions with `libm`, never with
/// `std`: `f64::exp` and friends call the platform's math library, whose
/// last bit differs between x86 and aarch64 (and from the device kernels'
/// libm port), so the same network would evolve differently per host.
#[cfg(test)]
mod libm_model_path_tests {
    /// `#[cfg(test)]` or a `cfg(all(test, ...))` form.
    fn is_test_cfg(attribute: &str) -> bool {
        let attribute = attribute.trim();
        attribute == "#[cfg(test)]" || attribute.starts_with("#[cfg(all(test,")
    }

    /// Non-test lines of `source` that call a std transcendental method.
    fn std_transcendentals(source: &str) -> Vec<String> {
        const CALLS: [&str; 18] = [
            ".exp()",
            ".exp_m1()",
            ".ln()",
            ".ln_1p()",
            ".log2()",
            ".log10()",
            ".powf(",
            ".tanh()",
            ".sinh()",
            ".cosh()",
            ".cbrt()",
            ".sin()",
            ".cos()",
            ".tan()",
            ".sin_cos()",
            ".atan2(",
            ".hypot(",
            ".asin()",
        ];
        let mut found = Vec::new();
        let mut in_test_module = false;
        let mut previous = "";
        for (index, line) in source.lines().enumerate() {
            if in_test_module {
                if line == "}" {
                    in_test_module = false;
                }
            } else if is_test_cfg(previous) && line.starts_with("mod ") {
                in_test_module = !line.trim_end().ends_with(';');
            } else {
                let code = line.split("//").next().unwrap_or("");
                if CALLS.iter().any(|call| code.contains(call)) {
                    found.push(format!("{}: {}", index + 1, line.trim()));
                }
            }
            previous = line;
        }
        found
    }

    #[test]
    fn the_model_path_uses_libm_for_transcendentals() {
        let files: [(&str, &str); 14] = [
            ("runner.rs", include_str!("runner.rs")),
            ("sim.rs", include_str!("sim.rs")),
            ("neuron_kernels.rs", include_str!("neuron_kernels.rs")),
            ("morphology.rs", include_str!("morphology.rs")),
            ("knowledge.rs", include_str!("knowledge.rs")),
            ("fpaa.rs", include_str!("fpaa.rs")),
            ("providers.rs", include_str!("providers.rs")),
            ("spike_io/profiles.rs", include_str!("spike_io/profiles.rs")),
            ("aarnn/dynamics.rs", include_str!("aarnn/dynamics.rs")),
            ("aarnn/maintenance.rs", include_str!("aarnn/maintenance.rs")),
            ("aarnn/plasticity.rs", include_str!("aarnn/plasticity.rs")),
            (
                "aarnn/transmission.rs",
                include_str!("aarnn/transmission.rs"),
            ),
            (
                "aarnn/neuromodulation.rs",
                include_str!("aarnn/neuromodulation.rs"),
            ),
            ("aarnn/nmda_retune.rs", include_str!("aarnn/nmda_retune.rs")),
        ];
        let offenders: Vec<String> = files
            .iter()
            .flat_map(|(name, source)| {
                std_transcendentals(source)
                    .into_iter()
                    .map(move |line| format!("{name}:{line}"))
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "std transcendentals on the model path (use libm):\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn the_scan_skips_test_modules_and_comments() {
        let source = "fn a() -> f64 { 1.0f64.exp() }\n// x.ln()\n#[cfg(test)]\nmod tests {\n    fn b() { 2.0f64.ln(); }\n}\nfn c() -> f64 { libm::exp(1.0) }\n";
        assert_eq!(
            std_transcendentals(source),
            ["1: fn a() -> f64 { 1.0f64.exp() }"]
        );
        let gated = "#[cfg(all(test, feature = \"growth3d\"))]\nmod tests {\n    fn b() { 2.0f64.ln(); }\n}\nfn d(x: f32) -> f32 { x.cbrt() }\n";
        assert_eq!(
            std_transcendentals(gated),
            ["5: fn d(x: f32) -> f32 { x.cbrt() }"]
        );
    }
}
