// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A worker node's startup network, loaded without first building the
//! network its startup snapshot replaces.
//!
//! A node started with a startup snapshot used to build the runner for the
//! snapshot's own network first (`Runner::new`: random initial weights and,
//! with morphology, `Morphology::from_weights` on them) and then import the
//! snapshot over it, which throws all of that away. For the 12,000-neuron
//! MaleCNS fly the discarded build alone ran past 15 minutes, and the node
//! was still loading when the orchestrator's placement wait ran out.
//!
//! The snapshot is now imported into a shell ([`Runner::import_shell`]: a
//! runner built for the default, one-neuron network). The import replaces
//! the whole network, so the result is the runner the old path gave; the
//! tests compare the two paths' snapshot exports byte for byte. The import
//! itself gives a network file without runtime state (the MaleCNS fly's,
//! NAO's) the feedback map and growth I/O targets a runner built for its
//! network has (`Runner::apply_network_io_defaults`). Without a snapshot,
//! or when the snapshot cannot be decoded, the node builds its network from
//! the configuration as before. When an import into a shell fails, the node
//! falls back to that build too: the old path kept the runner it had built
//! for the configuration. A snapshot that loads sparse (a complete
//! connectome) keeps the shell instead: a build of its configuration is
//! dense matrices of its size.
//!
//! **Realtime IPC.** A snapshot that stores its morphology has it restored,
//! under any policy. For one that stores none, the import builds the
//! morphology from the snapshot's weights unless the realtime IPC policy
//! (`NM_REALTIME_IPC`, `NM_REALTIME_DISABLE_MORPHO`,
//! `NM_REALTIME_MORPHO_MAX_SYNAPSES`) skips that rebuild. The shell has no
//! morphology, so under the skip the network has none, as the old path's
//! runner, built for the network under the same policy, had none.
//!
//! The work runs off the async runtime on the node's import pool
//! ([`crate::node_loads::run_background`]: its own bounded set of
//! lower-priority threads, never the pool the stepping networks use), and
//! [`log_progress_until`] logs what the preload is doing while it runs.

use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use crate::config::{LIFParams, NetworkConfig, STDPParams};
use crate::runner::{Runner, Snapshot};
use crate::sim::{Learning, NeuronModel};

/// How often [`log_progress_until`] reports a preload that is still running.
pub const PROGRESS_LOG_EVERY: Duration = Duration::from_secs(10);

/// What a node builds its runners from, besides the network itself.
#[derive(Clone, Copy, Debug)]
pub struct RunnerRecipe {
    pub lif: LIFParams,
    pub stdp: STDPParams,
    pub model: NeuronModel,
    pub learning: Learning,
}

impl RunnerRecipe {
    /// A runner for `net`, built in full.
    pub fn build(&self, net: NetworkConfig) -> Runner {
        Runner::new(self.lif, self.stdp, net, self.model, self.learning)
    }

    /// A runner that exists only to receive a snapshot
    /// ([`Runner::import_shell`]).
    pub fn shell(&self) -> Runner {
        Runner::import_shell(self.lif, self.stdp, self.model, self.learning)
    }
}

/// What a preload is doing, for its progress log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PreloadPhase {
    Starting = 0,
    Decoding = 1,
    Fingerprinting = 2,
    BuildingShell = 3,
    BuildingFromConfig = 4,
    Importing = 5,
    Done = 6,
}

impl PreloadPhase {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Decoding,
            2 => Self::Fingerprinting,
            3 => Self::BuildingShell,
            4 => Self::BuildingFromConfig,
            5 => Self::Importing,
            6 => Self::Done,
            _ => Self::Starting,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Decoding => "decoding the startup snapshot",
            Self::Fingerprinting => "fingerprinting the startup snapshot",
            Self::BuildingShell => "building the import shell",
            Self::BuildingFromConfig => "building the network from its configuration",
            Self::Importing => "importing the startup snapshot",
            Self::Done => "done",
        }
    }
}

/// A preload's phase and start time, shared with its progress log.
pub struct PreloadProgress {
    phase: AtomicU8,
    started: Instant,
}

impl Default for PreloadProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl PreloadProgress {
    pub fn new() -> Self {
        Self {
            phase: AtomicU8::new(PreloadPhase::Starting as u8),
            started: Instant::now(),
        }
    }

    pub fn set(&self, phase: PreloadPhase) {
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    pub fn phase(&self) -> PreloadPhase {
        PreloadPhase::from_u8(self.phase.load(Ordering::Relaxed))
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// What a node's startup runner was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportBase {
    /// No snapshot: the network was built from its configuration.
    NoSnapshot,
    /// A shell the snapshot was imported into ([`RunnerRecipe::shell`]).
    Shell,
}

/// A node's startup runner.
pub struct StartupRunner {
    pub runner: Runner,
    /// The decoded snapshot's fingerprint, when it was asked for.
    pub snapshot_hash: Option<u64>,
    /// Whether `runner` holds the startup snapshot.
    pub snapshot_imported: bool,
    pub base: ImportBase,
    /// Time spent building `base` (the whole network for
    /// [`ImportBase::NoSnapshot`]): the part of a preload the shell cuts.
    pub base_build: Duration,
}

/// A runner a snapshot was imported into ([`import_into_new_runner`]).
pub struct ImportedRunner {
    pub runner: Runner,
    pub result: anyhow::Result<()>,
    pub base: ImportBase,
    pub base_build: Duration,
}

/// Imports `snapshot` into a new shell ([`RunnerRecipe::shell`]). On an
/// import error the runner returned is the network built from `cfg`, the
/// runner the old path (build, then import) kept; for a snapshot that loads
/// sparse it is the shell, as that build would be dense matrices of the
/// network's size. So it is when that build does not fit in the node's
/// load budget ([`crate::node_loads::admit_configured_build`]).
pub fn import_into_new_runner(
    recipe: &RunnerRecipe,
    cfg: &NetworkConfig,
    snapshot: Snapshot,
    label: &str,
    progress: &PreloadProgress,
) -> ImportedRunner {
    let started = Instant::now();
    progress.set(PreloadPhase::BuildingShell);
    let mut runner = recipe.shell();
    let built = started.elapsed();
    progress.set(PreloadPhase::Importing);
    // A build of the configuration of a snapshot that loads sparse (a
    // complete connectome) is dense matrices of its size, which the node
    // cannot hold: a failed import of one keeps the shell instead.
    let loads_sparse = snapshot.loads_sparse();
    let imported = runner.import_snapshot(snapshot);
    nm_log!(
        "[startup] node {} startup snapshot import: shell built in {:.3}s, import {} in {:.1}s",
        label,
        built.as_secs_f64(),
        if imported.is_ok() { "done" } else { "failed" },
        (started.elapsed() - built).as_secs_f64()
    );
    if imported.is_err() && loads_sparse {
        nm_err!(
            "[warn] node {} keeps the import shell: the snapshot loads sparse, and a network \
             built from its configuration would be dense",
            label
        );
    } else if imported.is_err() {
        match crate::node_loads::admit_configured_build(
            &format!("node {label}: the fallback build after a failed snapshot import"),
            cfg,
            recipe.model,
        ) {
            Ok(permit) => {
                drop(runner);
                progress.set(PreloadPhase::BuildingFromConfig);
                runner = recipe.build(cfg.clone());
                drop(permit);
            }
            Err(error) => nm_err!("[alert] {error}; the node keeps the import shell"),
        }
    }
    ImportedRunner {
        runner,
        result: imported,
        base: ImportBase::Shell,
        base_build: built,
    }
}

/// The runner a node starts with: `snapshot_json` decoded and imported into
/// a shell ([`import_into_new_runner`]), or the network built from `cfg`
/// when there is no snapshot or it cannot be decoded. `hash_snapshot`: also
/// fingerprint the decoded snapshot
/// ([`crate::distributed::snapshot_fingerprint`]). Blocking: run it on the
/// import pool ([`crate::node_loads::run_background`]).
pub fn preload_startup_runner(
    recipe: &RunnerRecipe,
    cfg: &NetworkConfig,
    snapshot_json: Option<String>,
    hash_snapshot: bool,
    label: &str,
    progress: &PreloadProgress,
) -> StartupRunner {
    // `fallback`: the build replaces a snapshot that did not decode, and is
    // admitted into the node's load budget first (else the shell is kept).
    let from_config = |progress: &PreloadProgress, fallback: bool| {
        progress.set(PreloadPhase::BuildingFromConfig);
        let started = Instant::now();
        let admitted = match fallback {
            true => crate::node_loads::admit_configured_build(
                &format!("node {label}: the fallback build for a snapshot that does not decode"),
                cfg,
                recipe.model,
            )
            .map(Some),
            false => Ok(None),
        };
        let runner = match admitted {
            Ok(_permit) => recipe.build(cfg.clone()),
            Err(error) => {
                nm_err!("[alert] {error}; the node keeps an import shell");
                recipe.shell()
            }
        };
        progress.set(PreloadPhase::Done);
        StartupRunner {
            runner,
            snapshot_hash: None,
            snapshot_imported: false,
            base: ImportBase::NoSnapshot,
            base_build: started.elapsed(),
        }
    };
    let Some(json) = snapshot_json else {
        return from_config(progress, false);
    };
    progress.set(PreloadPhase::Decoding);
    let decode_started = Instant::now();
    let text_bytes = json.len();
    let decoded = crate::runner::decode_snapshot_with_profile_backfill(&json);
    // Free the text (2.7 GB for FAFB) before the runner state is built from
    // the decoded copy.
    drop(json);
    let mut snapshot = match decoded {
        Ok(snapshot) => snapshot,
        Err(e) => {
            nm_err!(
                "[warn] Failed to preload startup snapshot for node {}: {}",
                label,
                e
            );
            return from_config(progress, true);
        }
    };
    nm_log!(
        "[startup] node {} decoded its startup snapshot ({} MB) in {:.1}s",
        label,
        text_bytes >> 20,
        decode_started.elapsed().as_secs_f64()
    );
    let snapshot_hash = hash_snapshot.then(|| {
        progress.set(PreloadPhase::Fingerprinting);
        crate::distributed::snapshot_fingerprint(&mut snapshot)
    });
    let imported = import_into_new_runner(recipe, cfg, snapshot, label, progress);
    if let Err(e) = &imported.result {
        nm_err!(
            "[warn] Failed to preload startup snapshot for node {}: {}",
            label,
            e
        );
    }
    progress.set(PreloadPhase::Done);
    StartupRunner {
        runner: imported.runner,
        snapshot_hash,
        snapshot_imported: imported.result.is_ok(),
        base: imported.base,
        base_build: imported.base_build,
    }
}

/// Awaits `work`, logging every `every` what the preload is doing and for
/// how long, so a long load reads as progress rather than a silent node.
pub async fn log_progress_until<F: Future>(
    work: F,
    progress: &PreloadProgress,
    label: &str,
    every: Duration,
) -> F::Output {
    tokio::pin!(work);
    let every = every.max(Duration::from_millis(1));
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            out = &mut work => return out,
            _ = ticker.tick() => nm_log!(
                "[startup] node {} still preloading its startup network: {} ({:.0}s so far)",
                label,
                progress.phase().label(),
                progress.elapsed().as_secs_f64()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe() -> RunnerRecipe {
        RunnerRecipe {
            lif: LIFParams::default(),
            stdp: STDPParams::default(),
            model: NeuronModel::Aarnn,
            learning: Learning::Aarnn,
        }
    }

    /// A network far from the default one: three hidden layers, sensory and
    /// motor I/O, morphology and growth.
    fn network(hidden_per_layer: usize) -> NetworkConfig {
        NetworkConfig {
            num_sensory_neurons: 24,
            num_output_neurons: 10,
            num_hidden_layers: 3,
            num_hidden_per_layer_initial: hidden_per_layer,
            use_morphology: true,
            growth_enabled: true,
            ..NetworkConfig::default()
        }
    }

    /// A trained snapshot of `net`: built, stepped with input, exported.
    fn snapshot_json(net: &NetworkConfig) -> String {
        let mut source = recipe().build(net.clone());
        let input: Vec<i8> = (0..net.num_sensory_neurons)
            .map(|i| i8::from(i % 3 == 0))
            .collect();
        for _ in 0..8 {
            source.step(Some(&input));
        }
        source.export_network_json().unwrap()
    }

    /// The old path: a runner built for the snapshot's network, then the
    /// import.
    fn full_build_import(cfg: &NetworkConfig, json: &str) -> Runner {
        let mut runner = recipe().build(cfg.clone());
        runner
            .import_snapshot(crate::runner::decode_snapshot_with_profile_backfill(json).unwrap())
            .unwrap();
        runner
    }

    /// Makes `runner` evolve its morphology on the stepping thread, for a
    /// runner-against-runner comparison. Asynchronous morphology (the `ui`
    /// default, so on in an `--all-features` build) applies a result when
    /// its thread has finished, so two runners stepped on the same input can
    /// diverge by timing alone: the #199 X64 failure of
    /// `shell_preload_matches_full_build_preload`. The choice is not in a
    /// snapshot, so it is set on each runner after its import.
    fn synchronous(runner: &mut Runner) {
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        runner.set_morpho_async(false);
        #[cfg(not(all(feature = "morpho", feature = "growth3d")))]
        let _ = runner;
    }

    fn preload(cfg: &NetworkConfig, json: &str) -> StartupRunner {
        preload_startup_runner(
            &recipe(),
            cfg,
            Some(json.to_owned()),
            false,
            "test",
            &PreloadProgress::new(),
        )
    }

    /// A startup snapshot imported into a shell exports byte for byte what
    /// the old path (full build, then import) exports, and both keep doing
    /// so after stepping on the same input.
    #[test]
    fn shell_preload_matches_full_build_preload() {
        let net = network(48);
        let json = snapshot_json(&net);

        let mut old = full_build_import(&net, &json);
        let new = preload(&net, &json);
        assert_eq!(new.base, ImportBase::Shell);
        assert!(new.snapshot_imported);
        let mut new = new.runner;
        synchronous(&mut old);
        synchronous(&mut new);
        assert_eq!(
            new.export_network_json().unwrap(),
            old.export_network_json().unwrap()
        );

        let input: Vec<i8> = (0..net.num_sensory_neurons)
            .map(|i| i8::from(i % 2 == 0))
            .collect();
        for _ in 0..3 {
            old.step(Some(&input));
            new.step(Some(&input));
        }
        assert_eq!(
            new.export_network_json().unwrap(),
            old.export_network_json().unwrap()
        );
    }

    /// A network file rather than a runner's export (no runtime state, as
    /// the MaleCNS fly's and NAO's) preloads into the old path's runner too:
    /// the import gives the shell its network's feedback map and growth I/O
    /// targets (the runner's own test covers each branch of those). Profiled
    /// I/O, where the feedback map is not the default network's.
    #[test]
    fn network_file_preload_matches_full_build_preload() {
        let mut net = network(24);
        net.io_channels_are_biological = false;
        let mut snapshot =
            crate::runner::decode_snapshot_with_profile_backfill(&snapshot_json(&net)).unwrap();
        snapshot.runtime_state = None;
        let json = serde_json::to_string(&snapshot).unwrap();
        let cfg = snapshot.net.clone();

        let mut old = full_build_import(&cfg, &json);
        assert!(old.feedback_map.iter().any(|&target| target >= 0));
        let new = preload(&cfg, &json);
        assert_eq!(new.base, ImportBase::Shell);
        let mut new = new.runner;
        synchronous(&mut old);
        synchronous(&mut new);
        assert_eq!(
            new.export_network_json().unwrap(),
            old.export_network_json().unwrap()
        );
        let input: Vec<i8> = (0..old.net.num_sensory_neurons)
            .map(|i| i8::from(i % 2 == 0))
            .collect();
        for _ in 0..3 {
            old.step(Some(&input));
            new.step(Some(&input));
        }
        assert_eq!(
            new.export_network_json().unwrap(),
            old.export_network_json().unwrap()
        );
    }

    /// A connectome-like startup snapshot (trained weights far sparser than
    /// the random network its configuration describes, as an imported
    /// connectome keeps the default connection probabilities). The old path
    /// built that dense random network, morphology included, only for the
    /// import to replace it; the shell the new path builds instead costs a
    /// small fraction of it, and the whole preload is faster by about that
    /// build. The import itself is the same work on both paths.
    #[test]
    fn shell_preload_is_well_below_a_full_build() {
        let mut sparse = network(160);
        sparse.p_in = 0.02;
        sparse.p_hidden = 0.02;
        sparse.p_out = 0.02;
        let mut snapshot =
            crate::runner::decode_snapshot_with_profile_backfill(&snapshot_json(&sparse)).unwrap();
        snapshot.net.p_in = 0.9;
        snapshot.net.p_hidden = 0.9;
        snapshot.net.p_out = 0.9;
        let json = serde_json::to_string(&snapshot).unwrap();
        let cfg = snapshot.net.clone();
        drop(snapshot);

        // The best of three rounds, each timing both paths and the full
        // build in turn, so a busy machine slows all three alike.
        let (mut old, mut new) = (Duration::MAX, Duration::MAX);
        let (mut shell_build, mut full_build) = (Duration::MAX, Duration::MAX);
        for _ in 0..3 {
            let started = Instant::now();
            let runner = full_build_import(&cfg, &json);
            old = old.min(started.elapsed());
            drop(runner);

            let started = Instant::now();
            let loaded = preload(&cfg, &json);
            new = new.min(started.elapsed());
            assert_eq!(loaded.base, ImportBase::Shell);
            shell_build = shell_build.min(loaded.base_build);
            drop(loaded);

            let started = Instant::now();
            let runner = recipe().build(cfg.clone());
            full_build = full_build.min(started.elapsed());
            drop(runner);
        }
        assert!(
            new < old,
            "shell preload {new:?} vs the old path {old:?} (its build alone {full_build:?})"
        );
        assert!(
            shell_build * 20 < full_build,
            "shell build {shell_build:?} vs the build it replaces {full_build:?}"
        );
    }

    /// No snapshot, or one that does not decode: the network is built from
    /// its configuration, as before.
    #[test]
    fn preload_without_a_usable_snapshot_builds_from_config() {
        let net = network(8);
        for json in [None, Some("{ not a snapshot".to_owned())] {
            let loaded = preload_startup_runner(
                &recipe(),
                &net,
                json,
                true,
                "test",
                &PreloadProgress::new(),
            );
            assert_eq!(loaded.base, ImportBase::NoSnapshot);
            assert!(!loaded.snapshot_imported);
            assert_eq!(loaded.snapshot_hash, None);
            assert_eq!(loaded.runner.net.num_hidden_layers, net.num_hidden_layers);
            assert_eq!(
                loaded.runner.net.num_sensory_neurons,
                net.num_sensory_neurons
            );
        }
    }

    /// A snapshot that loads sparse and fails to import keeps the shell (a
    /// network built from its configuration would be dense); a dense one
    /// falls back to that build, as before.
    #[test]
    fn failed_sparse_import_keeps_the_shell() {
        let mut net = network(8);
        net.use_morphology = false;
        let text = snapshot_json(&net);
        for storage in ["sparse", "dense"] {
            let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v["net"]["weight_storage"] = storage.into();
            // Sparse layers refuse routed morphology; a dense import is
            // refused by a snapshot format newer than this binary's.
            if storage == "sparse" {
                v["net"]["use_morphology"] = true.into();
            } else {
                v["format_version"] = 99.into();
            }
            let snapshot =
                crate::runner::decode_snapshot_with_profile_backfill(&v.to_string()).unwrap();
            assert_eq!(snapshot.loads_sparse(), storage == "sparse");
            let loaded =
                import_into_new_runner(&recipe(), &net, snapshot, "test", &PreloadProgress::new());
            assert!(loaded.result.is_err(), "{storage}: the import fails");
            assert_eq!(
                loaded.runner.is_import_shell(),
                storage == "sparse",
                "{storage}"
            );
            if storage == "dense" {
                assert_eq!(loaded.runner.net.num_hidden_layers, net.num_hidden_layers);
            }
        }
    }

    /// Review of #201, finding 2: after a dense snapshot fails to import, or
    /// does not decode, the node built its configuration outside any
    /// budget. A configuration that does not fit in the node's load budget
    /// keeps the import shell instead.
    #[test]
    fn a_fallback_build_that_does_not_fit_keeps_the_shell() {
        if crate::monitor::resource_sample().headroom_bytes.is_none() {
            return; // no memory to judge by
        }
        let mut net = network(8);
        net.use_morphology = false;
        let mut v: serde_json::Value = serde_json::from_str(&snapshot_json(&net)).unwrap();
        // Refused by its import: a format newer than this binary's.
        v["format_version"] = 99.into();
        let snapshot =
            crate::runner::decode_snapshot_with_profile_backfill(&v.to_string()).unwrap();
        assert!(!snapshot.loads_sparse());
        let mut huge = net.clone();
        huge.num_hidden_layers = 6;
        huge.num_hidden_per_layer_initial = 50_000_000;
        let loaded =
            import_into_new_runner(&recipe(), &huge, snapshot, "test", &PreloadProgress::new());
        assert!(loaded.result.is_err());
        assert!(loaded.runner.is_import_shell());

        let loaded = preload_startup_runner(
            &recipe(),
            &huge,
            Some("{ not a snapshot".to_owned()),
            false,
            "test",
            &PreloadProgress::new(),
        );
        assert!(!loaded.snapshot_imported);
        assert!(loaded.runner.is_import_shell());
    }

    /// The fingerprint is taken from the decoded snapshot, as the load path
    /// takes it.
    #[test]
    fn preload_fingerprints_the_snapshot_when_asked() {
        let net = network(8);
        let json = snapshot_json(&net);
        let loaded = preload_startup_runner(
            &recipe(),
            &net,
            Some(json.clone()),
            true,
            "test",
            &PreloadProgress::new(),
        );
        let mut decoded = crate::runner::decode_snapshot_with_profile_backfill(&json).unwrap();
        assert_eq!(
            loaded.snapshot_hash,
            Some(crate::distributed::snapshot_fingerprint(&mut decoded))
        );
    }

    /// The progress log ticks while the work runs and returns its output.
    #[tokio::test]
    async fn progress_log_waits_for_the_work() {
        let progress = PreloadProgress::new();
        progress.set(PreloadPhase::Importing);
        let out = log_progress_until(
            async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                7
            },
            &progress,
            "test",
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(out, 7);
        assert_eq!(progress.phase(), PreloadPhase::Importing);
    }

    /// The realtime-IPC policy is read once per process, so each case runs
    /// in a child test process with its own environment.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    mod realtime_ipc {
        use super::*;

        const SNAPSHOT_ENV: &str = "NM_TEST_NODE_PRELOAD_SNAPSHOT";
        const EXPECT_ENV: &str = "NM_TEST_NODE_PRELOAD_EXPECT";

        fn run_child(snapshot: &std::path::Path, expect: &str, env: &[(&str, &str)]) {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "node_preload::tests::realtime_ipc::child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(SNAPSHOT_ENV, snapshot)
                .env(EXPECT_ENV, expect)
                .env_remove("NM_REALTIME_IPC")
                .env_remove("NM_REALTIME_DISABLE_MORPHO")
                .env_remove("NM_REALTIME_MORPHO_MAX_SYNAPSES");
            for (name, value) in env {
                command.env(name, value);
            }
            let output = command.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "child {expect} {env:?} failed:\n{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn soma_count(morph: &crate::morphology::Morphology) -> usize {
            morph.somas.iter().map(Vec::len).sum()
        }

        /// Under realtime IPC the preloaded runner is the old path's, byte
        /// for byte, before and after stepping: a snapshot's stored
        /// morphology is kept; one without stored morphology ends with none
        /// where the policy skips the rebuild (no rebuild from the weights,
        /// never the shell's), and with the one its weights give where it
        /// does not.
        #[test]
        fn realtime_ipc_preload_keeps_the_snapshot_morphology() {
            // Exported without realtime IPC, so it carries a real morphology.
            let net = network(40);
            let json = snapshot_json(&net);
            let snapshot = crate::runner::decode_snapshot_with_profile_backfill(&json).unwrap();
            let morph = snapshot
                .runtime_state
                .as_ref()
                .and_then(|state| state.morph.as_ref())
                .expect("an exported snapshot carries its morphology");
            assert!(soma_count(morph) >= 3 * 40);

            let mut without = snapshot;
            without.runtime_state.as_mut().unwrap().morph = None;
            let without_json = serde_json::to_string(&without).unwrap();

            let dir = std::env::temp_dir().join(format!(
                "aarnn-node-preload-{}-{}",
                std::process::id(),
                fastrand::u64(..)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let with_path = dir.join("with-morph.json");
            let without_path = dir.join("without-morph.json");
            std::fs::write(&with_path, &json).unwrap();
            std::fs::write(&without_path, &without_json).unwrap();

            let policy_off = [("NM_REALTIME_IPC", "0")];
            // The default realtime policy: no morphology at all.
            let realtime = [("NM_REALTIME_IPC", "1")];
            // Morphology on, but skipped for networks over the bound: above
            // the shell's synapse bound, below the snapshot's.
            let realtime_morpho = [
                ("NM_REALTIME_IPC", "1"),
                ("NM_REALTIME_DISABLE_MORPHO", "0"),
                ("NM_REALTIME_MORPHO_MAX_SYNAPSES", "1000"),
            ];
            run_child(&with_path, "stored-morph", &realtime);
            run_child(&with_path, "stored-morph", &realtime_morpho);
            run_child(&without_path, "rebuilt-morph", &policy_off);
            run_child(&without_path, "no-morph", &realtime);
            run_child(&without_path, "no-morph", &realtime_morpho);
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// One case of the test above, in its own process.
        #[test]
        #[ignore = "run by realtime_ipc_preload_keeps_the_snapshot_morphology"]
        fn child() {
            let (Ok(path), Ok(expect)) = (std::env::var(SNAPSHOT_ENV), std::env::var(EXPECT_ENV))
            else {
                return;
            };
            let json = std::fs::read_to_string(path).unwrap();
            let snapshot = crate::runner::decode_snapshot_with_profile_backfill(&json).unwrap();
            let cfg = snapshot.net.clone();
            let stored = snapshot
                .runtime_state
                .as_ref()
                .and_then(|state| state.morph.as_ref())
                .map(|morph| serde_json::to_string(morph).unwrap());

            let mut old = full_build_import(&cfg, &json);
            let mut new = preload(&cfg, &json);
            assert_eq!(new.base, ImportBase::Shell);
            assert!(new.snapshot_imported);
            match expect.as_str() {
                "stored-morph" => assert_eq!(
                    serde_json::to_string(&new.runner.morph).unwrap(),
                    stored.expect("this case's snapshot carries morphology")
                ),
                "rebuilt-morph" => {
                    assert!(stored.is_none());
                    assert!(soma_count(&new.runner.morph) >= 3 * 40);
                }
                "no-morph" => {
                    assert!(stored.is_none());
                    assert_eq!(soma_count(&new.runner.morph), 0);
                }
                other => panic!("unknown case {other}"),
            }
            assert_eq!(
                new.runner.export_network_json().unwrap(),
                old.export_network_json().unwrap()
            );
            synchronous(&mut old);
            synchronous(&mut new.runner);
            let input: Vec<i8> = (0..cfg.num_sensory_neurons)
                .map(|i| i8::from(i % 2 == 0))
                .collect();
            for _ in 0..2 {
                old.step(Some(&input));
                new.runner.step(Some(&input));
            }
            assert_eq!(
                new.runner.export_network_json().unwrap(),
                old.export_network_json().unwrap()
            );
        }
    }

    /// Before/after timing of a node preload for a snapshot file:
    /// `NM_PRELOAD_BENCH_SNAPSHOT=<file> cargo test --release --lib
    /// node_preload::tests::bench_preload -- --ignored --nocapture`.
    /// `NM_PRELOAD_BENCH_PATHS`: the paths to run in order, `new` or `old`
    /// (full build, then import), comma-separated (default `new,old`); each
    /// export after the first is compared with the first, and the top-level
    /// and runtime-state keys that differ are listed (`old,old` is the
    /// control for a snapshot whose old-path load is not reproducible).
    /// `NM_PRELOAD_BENCH_POOL_THREADS=<n>`: run the new path on a pool of
    /// its own of `n` lower-priority threads, as a node runs it on its
    /// import pool. `NM_PRELOAD_BENCH_WRITE=<file>` first writes a trained
    /// snapshot of `NM_PRELOAD_BENCH_HIDDEN` (default 1000) neurons per
    /// layer there.
    #[test]
    #[ignore = "benchmark; needs NM_PRELOAD_BENCH_SNAPSHOT"]
    fn bench_preload() {
        if let Ok(path) = std::env::var("NM_PRELOAD_BENCH_WRITE") {
            let hidden = std::env::var("NM_PRELOAD_BENCH_HIDDEN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000);
            let started = Instant::now();
            std::fs::write(&path, snapshot_json(&network(hidden))).unwrap();
            println!(
                "[bench] wrote a {hidden}-per-layer snapshot to {path} in {:.1}s",
                started.elapsed().as_secs_f64()
            );
        }
        let Ok(path) = std::env::var("NM_PRELOAD_BENCH_SNAPSHOT") else {
            return;
        };
        let paths = std::env::var("NM_PRELOAD_BENCH_PATHS").unwrap_or_else(|_| "new,old".into());
        let json = std::fs::read_to_string(&path).unwrap();
        let cfg = crate::runner::decode_snapshot_metadata_from_path(std::path::Path::new(&path))
            .unwrap()
            .net;
        #[cfg(feature = "parallel")]
        let rayon_threads = rayon::current_num_threads();
        #[cfg(not(feature = "parallel"))]
        let rayon_threads = 1;
        println!(
            "[bench] {path}: {} MB, layers={} x {} sensory={} outputs={} rayon_threads={}",
            json.len() >> 20,
            cfg.num_hidden_layers,
            cfg.num_hidden_per_layer_initial,
            cfg.num_sensory_neurons,
            cfg.num_output_neurons,
            rayon_threads
        );
        let pool_threads = std::env::var("NM_PRELOAD_BENCH_POOL_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok());
        let mut exports: Vec<(String, String)> = Vec::new();
        for (index, path_name) in paths.split(',').map(str::trim).enumerate() {
            let label = format!("{index}:{path_name}");
            let started = Instant::now();
            let runner = match path_name {
                "new" => {
                    let run = || {
                        preload_startup_runner(
                            &recipe(),
                            &cfg,
                            Some(json.clone()),
                            false,
                            "bench",
                            &PreloadProgress::new(),
                        )
                    };
                    let new = match pool_threads {
                        Some(threads) => crate::node_loads::run_on_own_pool(threads, run),
                        None => run(),
                    };
                    println!(
                        "[bench] {label} ({:?}, pool threads {:?}): {:.2}s, imported={}",
                        new.base,
                        pool_threads,
                        started.elapsed().as_secs_f64(),
                        new.snapshot_imported
                    );
                    new.runner
                }
                "old" => {
                    let mut old = recipe().build(cfg.clone());
                    let built = started.elapsed();
                    println!("[bench] {label}: build {:.2}s", built.as_secs_f64());
                    old.import_snapshot(
                        crate::runner::decode_snapshot_with_profile_backfill(&json).unwrap(),
                    )
                    .unwrap();
                    let total = started.elapsed();
                    println!(
                        "[bench] {label}: {:.2}s (build {:.2}s, decode+import {:.2}s)",
                        total.as_secs_f64(),
                        built.as_secs_f64(),
                        (total - built).as_secs_f64()
                    );
                    old
                }
                other => panic!("unknown path {other}"),
            };
            exports.push((label, runner.export_network_json().unwrap()));
        }
        let Some((first_label, first)) = exports.first() else {
            return;
        };
        let keys = |json: &str| -> std::collections::BTreeMap<String, serde_json::Value> {
            let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
            let mut keys = std::collections::BTreeMap::new();
            if let Some(state) = value
                .get_mut("runtime_state")
                .and_then(serde_json::Value::as_object_mut)
            {
                for (key, field) in std::mem::take(state) {
                    keys.insert(format!("runtime_state.{key}"), field);
                }
            }
            if let Some(object) = value.as_object_mut() {
                for (key, field) in std::mem::take(object) {
                    keys.insert(key, field);
                }
            }
            keys
        };
        for (label, export) in &exports[1..] {
            if export == first {
                println!("[bench] {label} export identical to {first_label}'s");
                continue;
            }
            let (a, b) = (keys(first), keys(export));
            let differing: Vec<&String> = a
                .keys()
                .chain(b.keys().filter(|key| !a.contains_key(*key)))
                .filter(|key| a.get(*key) != b.get(*key))
                .collect();
            println!(
                "[bench] {label} export differs from {first_label}'s in {} keys: {differing:?}",
                differing.len()
            );
        }
    }
}
