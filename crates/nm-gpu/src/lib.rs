// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # nm-gpu: GPU detector and arbiter
//!
//! Decides whether a GPU is *spare* for a purpose that needs a given amount
//! of VRAM, without ever taking what Gail's llama.cpp servers hold or will
//! need. AARNN uses it as a library; Webots, dphys and the other launchers use
//! the `nm-gpu` CLI:
//!
//! ```text
//! nm-gpu status [--json]
//! nm-gpu lease --purpose <name> --need-mib <N> --pid <pid>
//!     exit 0: prints `vendor=nvidia device=<index> uuid=<uuid>`
//!     exit 3: not spare; prints `reason=<why>`
//!     exit 4: no GPU
//! nm-gpu unlease --purpose <name> --pid <pid>
//! nm-gpu release-request [--purpose <name>]
//! nm-gpu decide --purpose <name> --need-mib <N> [--json]   # advisory only
//! ```
//!
//! Launchers must use `lease`: it decides and records the reservation under
//! the arbiter lock. `decide` takes no lock and records nothing, so two
//! launchers deciding at once would both be handed the same VRAM; it answers
//! "would this be spare now" for status checks and for holders re-checking.
//!
//! Detection reads `/proc/driver/nvidia/gpus/*` and runs `nvidia-smi` with a
//! timeout; it keeps no NVML handle. A host without the NVIDIA driver reports
//! "no GPU" without running anything. See [`policy`] for the rules and
//! [`config`] for `/etc/neuralmimicry/nm-gpu.toml`.

pub mod config;
pub mod detect;
pub mod host;
pub mod lease;
pub mod policy;
pub mod smi;

pub use config::{Config, ConfigStatus};
pub use detect::{ComputeApp, DetectOptions, Gpu, Inventory, Vendor};
pub use host::Host;
pub use lease::{Lease, LeaseStore, Notify, ReleaseReport, ReleaseRequest};
pub use policy::{Decision, GpuAssessment, Outcome, Request};

use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Duration;

/// The value, or its default with the error noted in `errors`.
fn or_note<T: Default>(result: std::io::Result<T>, what: &str, errors: &mut Vec<String>) -> T {
    result.unwrap_or_else(|error| {
        errors.push(format!("cannot read {what}: {error}"));
        T::default()
    })
}

/// A process that may be one of Gail's, judged from the proc tree alone
/// (an unreadable command line counts: it is never signalled).
fn maybe_gail(host: &Host, config: &Config, pid: u32) -> bool {
    let cmdline = host.cmdline(pid);
    let app = ComputeApp {
        gpu_uuid: String::new(),
        pid,
        process_name: host.comm(pid).unwrap_or_default(),
        used_mib: None,
    };
    cmdline.is_none() || policy::is_gail(&app, cmdline.as_deref(), config)
}

/// Detection, policy and leases for one host.
#[derive(Clone, Debug)]
pub struct Arbiter {
    pub host: Host,
    pub store: LeaseStore,
    pub config: Config,
    pub config_status: ConfigStatus,
    /// The environment hooks that replaced a policy input ([`host::env_overrides`]).
    pub overrides: Vec<String>,
}

/// Everything `nm-gpu status` reports.
#[derive(Clone, Debug, Serialize)]
pub struct StatusReport {
    pub config: ConfigStatus,
    /// Environment hooks in effect (`NM_GPU_CONFIG=...`); empty normally.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<String>,
    pub driver_version: Option<String>,
    pub smi_error: Option<String>,
    pub apps_error: Option<String>,
    pub gpus: Vec<Gpu>,
    pub apps: Vec<ComputeApp>,
    /// Graphics-only processes, when they were read.
    pub graphics_apps: Vec<ComputeApp>,
    pub leases: Vec<Lease>,
    /// The policy's view of each GPU for a zero-MiB request.
    pub assessments: Vec<GpuAssessment>,
}

impl Arbiter {
    /// The host, store and configuration named by the environment
    /// (`NM_GPU_*`, defaults `/proc`, `/run/nm-gpu`, `/etc/neuralmimicry/nm-gpu.toml`).
    /// Any hook that is set is reported once per process on stderr and in
    /// `status`, so a value inherited by a service (AARNN, a launcher)
    /// cannot change the policy unnoticed.
    pub fn from_env() -> Self {
        let mut arbiter = Self::for_host(Host::from_env());
        arbiter.overrides = host::env_overrides(|name| std::env::var_os(name));
        if !arbiter.overrides.is_empty() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                eprintln!(
                    "nm-gpu: warning: {} set: these replace nm-gpu's policy inputs",
                    arbiter.overrides.join(" ")
                );
            });
        }
        arbiter
    }

    pub fn for_host(host: Host) -> Self {
        let (config, config_status) = config::load(&host.config_path);
        Self {
            store: LeaseStore::for_host(&host),
            host,
            config,
            config_status,
            overrides: Vec::new(),
        }
    }

    fn detect_options(&self) -> DetectOptions {
        DetectOptions {
            util_samples: self.config.util_samples.max(1),
            util_interval: Duration::from_millis(self.config.util_interval_ms),
            unaccounted_mib: self.config.max_unaccounted_mib,
        }
    }

    /// Detect the GPUs now.
    pub fn inventory(&self) -> Inventory {
        detect::detect(&self.host, &self.detect_options())
    }

    /// Gail's resident VRAM per GPU UUID in `inventory`.
    pub fn gail_resident(&self, inventory: &Inventory) -> BTreeMap<String, u64> {
        let mut resident = BTreeMap::new();
        for gpu in &inventory.gpus {
            let mib = inventory
                .apps_on(&gpu.uuid)
                .filter(|app| {
                    policy::is_gail(app, self.host.cmdline(app.pid).as_deref(), &self.config)
                })
                .filter_map(|app| app.used_mib)
                .sum();
            resident.insert(gpu.uuid.clone(), mib);
        }
        resident
    }

    /// Apply the policy to an inventory that was already detected. Updates
    /// Gail's remembered VRAM as a side effect.
    pub fn decide_with(&self, inventory: &Inventory, request: &Request<'_>) -> Decision {
        // Only the caller's own process (any process for root) gets its VRAM
        // and leases credited; naming another user's process (or Gail's)
        // must not free what that process holds.
        let request = &Request {
            holder_pid: request.holder_pid.filter(|&pid| self.host.may_act_for(pid)),
            ..*request
        };
        if !inventory.has_gpu() {
            return policy::decide(
                &self.inputs(inventory, &[], &BTreeMap::new(), BTreeMap::new(), &[], None),
                request,
            );
        }
        // The lease directory holds other users' leases, Gail's remembered
        // VRAM and the release requests: when it cannot be read or written,
        // all of that is unknown and nothing is spare.
        let mut state_errors: Vec<String> = Vec::new();
        let dir = self.store.dir().display().to_string();
        if let Err(error) = self.store.ensure_dir() {
            state_errors.push(format!("{dir}: {error}"));
        }
        if inventory.smi_error.is_none()
            && inventory.apps_error.is_none()
            && let Err(error) = self
                .store
                .remember_gail(&self.gail_resident(inventory), self.config.gail_memory_secs)
        {
            state_errors.push(format!("cannot record Gail's VRAM: {error}"));
        }
        let seen = or_note(
            self.store.gail_seen(self.config.gail_memory_secs),
            "Gail's VRAM",
            &mut state_errors,
        );
        let leases = or_note(
            self.store.live_leases(&self.host),
            "the leases",
            &mut state_errors,
        );
        let now = host::unix_now_ms();
        let hold_ms = self.config.release_hold_secs.min(600) * 1000;
        let requests = or_note(
            self.store
                .release_requests_since(now.saturating_sub(hold_ms)),
            "the release requests",
            &mut state_errors,
        );
        state_errors.dedup();
        let state_error = (!state_errors.is_empty()).then(|| state_errors.join("; "));
        let holder_sm = self.holder_sm_share(inventory, request);
        policy::decide(
            &self.inputs(inventory, &leases, &seen, holder_sm, &requests, state_error),
            request,
        )
    }

    fn inputs<'a>(
        &'a self,
        inventory: &'a Inventory,
        leases: &'a [Lease],
        seen: &'a BTreeMap<String, lease::GailSeen>,
        holder_sm_pct: BTreeMap<u32, u32>,
        release_requests: &'a [ReleaseRequest],
        state_error: Option<String>,
    ) -> policy::PolicyInputs<'a> {
        policy::PolicyInputs {
            inventory,
            config: &self.config,
            config_status: &self.config_status,
            leases,
            gail_seen: seen,
            cmdline: Box::new(|pid| self.host.effective_cmdline(pid)),
            holder_sm_pct,
            foreign_pid_namespace: self.host.foreign_pid_namespace,
            release_requests,
            state_error,
            now_unix_ms: host::unix_now_ms(),
        }
    }

    /// A holder's own SM share per GPU index, fetched only when it holds
    /// VRAM on a GPU over the utilisation limit (pmon costs about a second).
    fn holder_sm_share(&self, inventory: &Inventory, request: &Request<'_>) -> BTreeMap<u32, u32> {
        let Some(pid) = request.holder_pid else {
            return BTreeMap::new();
        };
        let busy_here = inventory.gpus.iter().any(|gpu| {
            inventory.used_by(&gpu.uuid, pid) > 0
                && gpu
                    .utilization_pct
                    .is_some_and(|u| u > self.config.max_util_pct)
        });
        if !busy_here {
            return BTreeMap::new();
        }
        let mut share = BTreeMap::new();
        for (gpu, p, sm) in detect::process_sm_share(&self.host).unwrap_or_default() {
            if p == pid {
                *share.entry(gpu).or_insert(0u32) += sm;
            }
        }
        share
    }

    /// Detect and decide.
    pub fn decide(&self, request: &Request<'_>) -> Decision {
        let inventory = self.inventory();
        self.decide_with(&inventory, request)
    }

    /// Decide for `pid` and, when spare, record a lease for it, holding the
    /// arbiter lock throughout (detection included, so the decision is made
    /// on the GPU state of the moment) so concurrent launchers cannot both
    /// take the same VRAM. The pid's own VRAM counts as available to it.
    pub fn lease(
        &self,
        purpose: &str,
        need_mib: u64,
        pid: u32,
        device: Option<&str>,
        notify: Notify,
    ) -> std::io::Result<Decision> {
        // A lease on a pid that is not running (or pid 0) would never count:
        // refuse it instead of reporting success.
        if !self.host.pid_alive(pid) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("pid {pid} is not running"),
            ));
        }
        // The arbiter ignores a lease whose pid is not its owner's, so it
        // would reserve nothing: refuse it instead of reporting success.
        if !self.host.may_act_for(pid) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("pid {pid} is not a process of this user"),
            ));
        }
        // A host without the driver needs no lock (and runs nothing).
        let _lock = if detect::proc_gpus(&self.host).is_empty() {
            None
        } else {
            Some(self.store.lock_arbiter()?)
        };
        let inventory = self.inventory();
        if !inventory.has_gpu() {
            return Ok(self.decide_with(
                &inventory,
                &Request {
                    purpose,
                    need_mib,
                    holder_pid: Some(pid),
                    device,
                },
            ));
        }
        let decision = self.decide_with(
            &inventory,
            &Request {
                purpose,
                need_mib,
                holder_pid: Some(pid),
                device,
            },
        );
        if let Some(chosen) = &decision.chosen {
            self.store.add(
                &self.host,
                Lease {
                    purpose: purpose.to_string(),
                    pid,
                    mib: need_mib,
                    uuid: chosen.uuid.clone(),
                    device_index: chosen.device,
                    uid: host::current_uid(),
                    time_unix: host::unix_now(),
                    notify,
                    start_time: self.host.pid_start_time(pid),
                },
            )?;
        }
        Ok(decision)
    }

    /// Remove the caller's leases for `purpose` (and `pid`).
    pub fn unlease(&self, purpose: &str, pid: Option<u32>) -> std::io::Result<usize> {
        let _lock = self.lock_if_present()?;
        self.store.remove(&self.host, purpose, pid)
    }

    /// Ask lease holders to give their GPU back. Takes no arbiter lock: the
    /// request file is the caller's own, and Gail's rotation must not wait
    /// behind a slow lease. Gail's processes are never signalled.
    pub fn release_request(
        &self,
        purpose: Option<&str>,
        device: Option<&str>,
    ) -> std::io::Result<ReleaseReport> {
        self.store
            .request_release(&self.host, purpose, device, &|pid| {
                maybe_gail(&self.host, &self.config, pid)
            })
    }

    /// The arbiter lock, when the lease directory exists (without it there
    /// is nothing to race on).
    fn lock_if_present(&self) -> std::io::Result<Option<lease::ArbiterLock>> {
        if self.store.dir().is_dir() {
            self.store.lock_arbiter().map(Some)
        } else {
            Ok(None)
        }
    }

    /// Everything `nm-gpu status` shows.
    pub fn status(&self) -> StatusReport {
        let inventory = self.inventory();
        let assessments = if inventory.has_gpu() {
            self.decide_with(
                &inventory,
                &Request {
                    purpose: "status",
                    need_mib: 0,
                    holder_pid: None,
                    device: None,
                },
            )
            .gpus
        } else {
            Vec::new()
        };
        StatusReport {
            config: self.config_status.clone(),
            overrides: self.overrides.clone(),
            driver_version: inventory.driver_version.clone(),
            smi_error: inventory.smi_error.clone(),
            apps_error: inventory.apps_error.clone(),
            leases: self.store.live_leases(&self.host).unwrap_or_default(),
            gpus: inventory.gpus,
            apps: inventory.apps,
            graphics_apps: inventory.graphics_apps,
            assessments,
        }
    }
}

/// A cheap identity for the GPUs the driver lists: the kernel driver version
/// and each GPU's UUID, read from `/proc/driver/nvidia` without running
/// anything. Callers use it as a cache key for expensive device probes.
pub fn driver_identity(host: &Host) -> Option<(String, Vec<String>)> {
    let gpus = detect::proc_gpus(host);
    if gpus.is_empty() {
        return None;
    }
    let version = detect::proc_driver_version(host).unwrap_or_else(|| "unknown".to_string());
    Some((version, gpus.into_iter().map(|g| g.uuid).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leasing_or_crediting_another_users_pid_is_refused() {
        if host::current_uid() == 0 {
            return; // root may act for any pid
        }
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-foreign-holder-{}-{}",
            std::process::id(),
            host::unix_now_ms()
        ));
        // The real /proc: pid 1 (init) belongs to root.
        let arbiter = Arbiter::for_host(Host {
            run_dir: root.join("run"),
            ..Host::default()
        });
        assert!(!arbiter.host.may_act_for(1));
        assert!(arbiter.host.may_act_for(std::process::id()));
        let error = arbiter
            .lease("aarnn", 64, 1, None, Notify::File)
            .expect_err("a lease on another user's pid must be refused");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        let _ = std::fs::remove_dir_all(&root);
    }

    // Review finding 5: a release request could SIGUSR2 Gail's server.
    #[test]
    fn gails_processes_are_never_signalled() {
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-nosignal-gail-{}-{}",
            std::process::id(),
            host::unix_now_ms()
        ));
        let proc_root = root.join("proc");
        for (pid, cmdline) in [
            (100u32, "/opt/llama.cpp/bin/llama-server\0--model\0/m\0"),
            (101, "webots-bin\0"),
        ] {
            std::fs::create_dir_all(proc_root.join(pid.to_string())).unwrap();
            std::fs::write(proc_root.join(pid.to_string()).join("cmdline"), cmdline).unwrap();
            std::fs::write(
                proc_root.join(pid.to_string()).join("stat"),
                format!("{pid} (x) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 4242 0 0\n"),
            )
            .unwrap();
        }
        let arbiter = Arbiter::for_host(Host {
            proc_root,
            run_dir: root.join("run"),
            config_path: root.join("absent.toml"),
            ..Host::default()
        });
        for pid in [100, 101] {
            arbiter
                .store
                .add(
                    &arbiter.host,
                    Lease {
                        purpose: "x".into(),
                        pid,
                        mib: 1,
                        uuid: "GPU-a".into(),
                        device_index: 0,
                        uid: host::current_uid(),
                        time_unix: 0,
                        notify: Notify::Signal,
                        start_time: Some(4242),
                    },
                )
                .unwrap();
        }
        let report = arbiter.release_request(None, None).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(report.matched.len(), 2);
        let reason = |pid: u32| {
            report
                .signal_errors
                .iter()
                .find(|(p, _)| *p == pid)
                .map(|(_, e)| e.clone())
                .unwrap_or_default()
        };
        assert!(reason(100).contains("Gail"), "{report:?}");
        assert!(!reason(101).contains("Gail"), "{report:?}");
    }
}
