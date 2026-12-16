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
//! nm-gpu decide --purpose <name> --need-mib <N> [--json]
//!     exit 0: prints `vendor=nvidia device=<index> uuid=<uuid>`
//!     exit 3: not spare; prints `reason=<why>`
//!     exit 4: no GPU
//! nm-gpu lease --purpose <name> --need-mib <N> --pid <pid>
//! nm-gpu unlease --purpose <name> [--pid <pid>]
//! nm-gpu release-request [--purpose <name>]
//! ```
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

/// Detection, policy and leases for one host.
#[derive(Clone, Debug)]
pub struct Arbiter {
    pub host: Host,
    pub store: LeaseStore,
    pub config: Config,
    pub config_status: ConfigStatus,
}

/// Everything `nm-gpu status` reports.
#[derive(Clone, Debug, Serialize)]
pub struct StatusReport {
    pub config: ConfigStatus,
    pub driver_version: Option<String>,
    pub smi_error: Option<String>,
    pub apps_error: Option<String>,
    pub gpus: Vec<Gpu>,
    pub apps: Vec<ComputeApp>,
    pub leases: Vec<Lease>,
    /// The policy's view of each GPU for a zero-MiB request.
    pub assessments: Vec<GpuAssessment>,
}

impl Arbiter {
    /// The host, store and configuration named by the environment
    /// (`NM_GPU_*`, defaults `/proc`, `/run/nm-gpu`, `/etc/neuralmimicry/nm-gpu.toml`).
    pub fn from_env() -> Self {
        Self::for_host(Host::from_env())
    }

    pub fn for_host(host: Host) -> Self {
        let (config, config_status) = config::load(&host.config_path);
        Self {
            store: LeaseStore::for_host(&host),
            host,
            config,
            config_status,
        }
    }

    fn detect_options(&self) -> DetectOptions {
        DetectOptions {
            util_samples: self.config.util_samples.max(1),
            util_interval: Duration::from_millis(self.config.util_interval_ms),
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
                &self.inputs(inventory, &[], &BTreeMap::new(), BTreeMap::new()),
                request,
            );
        }
        if inventory.smi_error.is_none() && inventory.apps_error.is_none() {
            self.store
                .remember_gail(&self.gail_resident(inventory), self.config.gail_memory_secs);
        }
        let seen = self.store.gail_seen(self.config.gail_memory_secs);
        let leases = self.store.live_leases(&self.host);
        let holder_sm = self.holder_sm_share(inventory, request);
        policy::decide(&self.inputs(inventory, &leases, &seen, holder_sm), request)
    }

    fn inputs<'a>(
        &'a self,
        inventory: &'a Inventory,
        leases: &'a [Lease],
        seen: &'a BTreeMap<String, lease::GailSeen>,
        holder_sm_pct: BTreeMap<u32, u32>,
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

    /// Ask lease holders to give their GPU back.
    pub fn release_request(
        &self,
        purpose: Option<&str>,
        device: Option<&str>,
    ) -> std::io::Result<ReleaseReport> {
        let _lock = self.lock_if_present()?;
        self.store.request_release(&self.host, purpose, device)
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
            driver_version: inventory.driver_version.clone(),
            smi_error: inventory.smi_error.clone(),
            apps_error: inventory.apps_error.clone(),
            leases: self.store.live_leases(&self.host),
            gpus: inventory.gpus,
            apps: inventory.apps,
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
}
