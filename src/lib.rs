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
/// Incremental owner backups: a backup stored as a delta against a full
/// base, and its composition back into the exact snapshot.
pub mod backup_delta;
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
/// Authentication for the distributed gRPC plane and UDP discovery.
pub mod cluster_auth;
/// Deterministic assembly and validation of complete cluster shard snapshots.
pub mod cluster_snapshot;
/// Configuration structures for neurons, learning rules, and network topology.
pub mod config;
/// Asynchronous GVT and distributed consistent-cut coordination.
pub mod consistent_cut;
/// Bearer credentials of the cluster control plane (`UpdateNetwork`).
pub mod control_auth;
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
/// Local executor for agent experiments (`aarnn-experiment`).
pub mod experiment_engine;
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
/// Who may read the orchestrator's Prometheus endpoint.
pub mod metrics_access;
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

/// Native model library, circuit analytics, morphology viewer and
/// single-neuron simulation shared by the desktop and web GUIs.
pub mod neuro_explorer;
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
/// A worker node's startup network, loaded without building the network its
/// startup snapshot replaces.
pub mod node_preload;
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
/// Where network step loops run: OS threads of their own, off the async runtime.
pub mod sim_executor;
/// Bounded-frame transfer for complete network snapshots.
pub mod snapshot_transfer;
/// SONATA circuits (Blue Brain / Open Brain Institute / Allen) as AARNN
/// networks, losslessly (crate `aarnn-sonata`).
pub mod sonata;
/// Per-network step gaps and depth on a worker node, logged and exported.
pub mod step_watch;
/// Hosted tenancy: subscription entitlements and quota decisions for
/// customer-owned runtime workspaces.
pub mod tenancy;
/// Async runtime watch: wake-up lateness and worker busy time.
pub mod tokio_watch;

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

#[cfg(test)]
mod test_tokens;

/// F: every loop that can keep a runner alive without stepping it (the
/// distributed worker, held or paced; the UI sim thread, paused or
/// waiting; the runtime scheduler, per handle) drops a given-back GPU
/// manager at the top of every pass, before any branch that can skip the
/// rest of the pass.
#[cfg(test)]
mod device_release_hook_tests {
    /// The text from the last `loop {`/`for ... {` opener before `call` to
    /// `call`, which must exist exactly once.
    fn loop_head<'a>(source: &'a str, opener: &str, call: &str) -> &'a str {
        assert_eq!(source.matches(call).count(), 1, "{call} once");
        let at = source.find(call).expect("call");
        let start = source[..at].rfind(opener).expect("opener");
        &source[start..at]
    }

    /// Nothing that can skip or stall the rest of the pass comes first.
    fn assert_first_in_pass(name: &str, head: &str) {
        for skip in ["continue", "return", ".await", "match ", "sleep("] {
            assert!(
                !head.contains(skip),
                "{name}: `{skip}` before the release hook:\n{head}"
            );
        }
    }

    #[test]
    fn every_idle_loop_releases_a_given_back_device_first() {
        let distributed = include_str!("distributed.rs");
        let head = loop_head(distributed, "loop {", "release_stale_device_now(&net_arc);");
        assert!(head.contains("if *shutdown.borrow()"), "{head}");
        assert_first_in_pass("distributed worker", head);
        let after = &distributed[distributed
            .find("release_stale_device_now(&net_arc);")
            .unwrap()..];
        assert!(
            after.find("pacer.tick()").is_some_and(|tick| tick < 200),
            "the pacer (Hold, Delay) runs after the hook"
        );

        let ui = include_str!("ui.rs");
        let head = loop_head(ui, "loop {", "r.release_stale_device();");
        assert_first_in_pass("ui sim thread", head);
        let after = &ui[ui.find("r.release_stale_device();").unwrap()..];
        assert!(
            after
                .find("// 1. Process all pending control messages")
                .is_some_and(|i| i < 400),
            "the hook heads the sim loop"
        );

        let runtime = include_str!("runtime.rs");
        let head = loop_head(
            runtime,
            "for handle in handles {",
            "handle.release_stale_device();",
        );
        assert_first_in_pass("runtime scheduler", head);
    }
}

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

    /// Std transcendental methods, called as methods (`x.sin()`) or as
    /// associated functions (`f64::sin(x)`, `f32::sin(x)`). `powi` is here
    /// too: its sequence of roundings is left to the target and compiler.
    const TRANSCENDENTALS: [&str; 26] = [
        "exp", "exp_m1", "exp2", "ln", "ln_1p", "log", "log2", "log10", "powf", "powi", "tanh",
        "sinh", "cosh", "asinh", "acosh", "atanh", "cbrt", "sin", "cos", "tan", "sin_cos", "atan2",
        "hypot", "asin", "acos", "atan",
    ];

    /// The call forms [`std_transcendentals`] looks for.
    fn transcendental_calls() -> Vec<String> {
        let mut calls = Vec::new();
        for name in TRANSCENDENTALS {
            // Unary methods with no argument; the binary ones take one.
            match name {
                "powf" | "powi" | "log" | "atan2" | "hypot" => calls.push(format!(".{name}(")),
                _ => calls.push(format!(".{name}()")),
            }
            for float in ["f64", "f32"] {
                calls.push(format!("{float}::{name}("));
            }
        }
        calls
    }

    /// Non-test lines of `source` that call a std transcendental.
    fn std_transcendentals(source: &str) -> Vec<String> {
        let calls = transcendental_calls();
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
                if calls.iter().any(|call| code.contains(call.as_str())) {
                    found.push(format!("{}: {}", index + 1, line.trim()));
                }
            }
            previous = line;
        }
        found
    }

    /// Rendering-only sources: the egui UI draws with std maths and never
    /// feeds a value back into a network.
    const RENDERING_ONLY: [&str; 2] = ["ui.rs", "ui"];

    /// Path dependencies (directories relative to the manifest) linked
    /// into the library, scanned like `src/` (their files named
    /// `<path>/<file>`). Every `path = "..."` dependency in Cargo.toml is
    /// here or in [`EXEMPT_CRATES`].
    const SCANNED_CRATES: [&str; 4] = [
        "crates/aarnn-aer-legacy",
        "crates/aarnn-experiment",
        "crates/aarnn-sonata",
        "crates/nm-gpu",
    ];

    /// Path dependencies outside the scan, with the reason.
    const EXEMPT_CRATES: [(&str, &str); 5] = [
        (
            "crates/aarnn-mcp",
            "the MCP server and agent tool registry: it carries tool calls, \
             approvals and audit records between an agent and the web UI's \
             experiment service, and computes no model value",
        ),
        (
            "crates/aarnn-fpaa-orchestrator",
            "runs on its own thread against analogue hardware (or a model of \
         its measured error); its commands reach a network only as \
         layer-rhythm field events applied at a tick boundary and appended \
         to the replay log with the tick they were applied at, and a replay \
         admits that log without the orchestrator (src/fpaa_link.rs): a \
         run's reproducibility rests on the log, not on the orchestrator's \
         maths or thread timing",
        ),
        (
            "aarnn_biox6_exporter",
            "used only by the binaries (the export command and the web UI) to \
             write bioprinter exports and previews of a snapshot; nothing it \
             computes is fed back into a network",
        ),
        (
            "third_party/ibverbs-sys",
            "FFI bindings for the RDMA transport (a [patch.crates-io] entry \
             behind the `rdma` feature): moves bytes, computes no model value",
        ),
        (
            "third_party/mpi-sys",
            "FFI bindings for the MPI transport (a [patch.crates-io] entry): \
             moves bytes, computes no model value",
        ),
    ];

    /// Every `.rs` file under `root` except [`RENDERING_ONLY`] (relative to
    /// `src/`), named `prefix` + its path relative to `root`.
    fn rust_sources_under(root: &std::path::Path, prefix: &str) -> Vec<(String, String)> {
        let mut pending = vec![root.to_path_buf()];
        let mut sources = Vec::new();
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).expect("read a source directory") {
                let path = entry.expect("source directory entry").path();
                let relative = path
                    .strip_prefix(root)
                    .expect("under the root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if prefix.is_empty() && RENDERING_ONLY.contains(&relative.as_str()) {
                    continue;
                }
                if path.is_dir() {
                    pending.push(path);
                } else if relative.ends_with(".rs") {
                    let source = std::fs::read_to_string(&path).expect("read a source file");
                    sources.push((format!("{prefix}{relative}"), source));
                }
            }
        }
        sources
    }

    /// Every crate source file except [`RENDERING_ONLY`], relative to
    /// `src/`, and every file of the [`SCANNED_CRATES`], read at test time
    /// so a new model file cannot be missed.
    fn model_sources() -> Vec<(String, String)> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources = rust_sources_under(&manifest.join("src"), "");
        for path in SCANNED_CRATES {
            sources.extend(rust_sources_under(
                &manifest.join(path).join("src"),
                &format!("{path}/"),
            ));
        }
        sources.sort();
        sources
    }

    /// Round-5 review item 9 (round 6 E): every path dependency in
    /// Cargo.toml (`crates/`, the exporter, the patched sys crates) is
    /// either scanned for std transcendentals or exempt with a reason.
    #[test]
    fn every_linked_path_crate_is_scanned_or_exempt() {
        let manifest = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
        )
        .expect("read Cargo.toml");
        // Dependency paths are directories; the [lib] and [[bin]] targets
        // name `.rs` files.
        let linked: Vec<&str> = manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .flat_map(|line| line.split("path = \"").skip(1))
            .filter_map(|rest| rest.split('"').next())
            .filter(|path| !path.ends_with(".rs"))
            .collect();
        for expected in ["crates/aarnn-fpaa-orchestrator", "aarnn_biox6_exporter"] {
            assert!(linked.contains(&expected), "{expected}: {linked:?}");
        }
        for path in &linked {
            assert!(
                SCANNED_CRATES.contains(path) || EXEMPT_CRATES.iter().any(|(p, _)| p == path),
                "{path} is linked but neither scanned nor exempt"
            );
        }
        let names: Vec<String> = model_sources().into_iter().map(|(name, _)| name).collect();
        for path in SCANNED_CRATES {
            assert!(linked.contains(&path), "{path} is no longer linked");
            assert!(
                names
                    .iter()
                    .any(|file| file.starts_with(&format!("{path}/"))),
                "{path} not scanned"
            );
        }
    }

    #[test]
    fn the_model_path_uses_libm_for_transcendentals() {
        let sources = model_sources();
        let names: Vec<&str> = sources.iter().map(|(name, _)| name.as_str()).collect();
        for required in [
            "runner.rs",
            "sim.rs",
            "neuron_kernels.rs",
            "field_events.rs",
            "spike_io/encoding.rs",
            "morphology_contract.rs",
            "morphology_contract/growth_cone.rs",
            "aarnn/dynamics.rs",
        ] {
            assert!(names.contains(&required), "{required} not scanned");
        }
        assert!(!names.contains(&"ui.rs"));
        let offenders: Vec<String> = sources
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
        let associated = "fn e(x: f64) -> f64 { f64::sin(x) }\nfn f(x: f32) -> f32 { f32::hypot(x, 1.0) }\nfn g(x: f64) -> f64 { libm::sin(x) }\n";
        assert_eq!(
            std_transcendentals(associated),
            [
                "1: fn e(x: f64) -> f64 { f64::sin(x) }",
                "2: fn f(x: f32) -> f32 { f32::hypot(x, 1.0) }"
            ]
        );
        let late = "fn h(x: f64) -> f64 { x.powi(3) }\nfn i(x: f64) -> f64 { x.log(2.0) }\nfn j(x: f64) -> f64 { x.atanh() }\nfn k(x: f64) -> f64 { x * x }\n";
        assert_eq!(
            std_transcendentals(late),
            [
                "1: fn h(x: f64) -> f64 { x.powi(3) }",
                "2: fn i(x: f64) -> f64 { x.log(2.0) }",
                "3: fn j(x: f64) -> f64 { x.atanh() }"
            ]
        );
    }
}
