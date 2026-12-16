// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
//! The process-wide accelerator, taken and given back through nm-gpu.
//!
//! On a host with an NVIDIA GPU, AARNN asks nm-gpu (purpose `aarnn`,
//! `NM_GPU_AARNN_NEED_MIB`, default 512) before it touches the GPU: Gail
//! keeps priority, and nothing is probed (a CUDA context alone takes VRAM)
//! unless the GPU is spare. A controller thread then watches the lease. It
//! gives the GPU back when nm-gpu no longer finds it spare for us or when a
//! release request names us (`nm-gpu release-request`; we poll the request
//! files, so the lease is `notify = file`), and it takes the GPU again after
//! `NM_GPU_AARNN_REACQUIRE_CHECKS` consecutive spare checks (default 6) and
//! at least `NM_GPU_AARNN_MIN_CPU_SECS` on the CPU (default 120), so a busy
//! GPU does not make the simulation flap between devices.
//!
//! Giving the GPU back replaces the global manager with `None` and bumps the
//! generation ([`crate::cl_compute::global_cl_generation`]). Each runner
//! compares the generation at its next step boundary, where host state is
//! authoritative, drops its device buffers and continues on the CPU (or on a
//! newly acquired manager). The lease is removed once the last runner has
//! dropped the old manager. Hosts without an NVIDIA GPU (none listed in
//! `/proc/driver/nvidia`) keep the plain device selection, and
//! `NM_GPU_LEASE=0` turns the arbitration off.

use crate::cl_compute::{OpenCLManager, global_cl_generation, replace_global_cl_manager};
use nm_gpu::{Arbiter, Notify, Request};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const PURPOSE: &str = "aarnn";

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn lease_disabled() -> bool {
    matches!(
        std::env::var("NM_GPU_LEASE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "no" | "off"
    )
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// What the controller needs to know about the GPU it holds.
struct Held {
    index: u32,
    uuid: String,
    since_unix_ms: u64,
    manager: Weak<OpenCLManager>,
}

/// The lease settings, read once from the environment.
#[derive(Clone, Copy)]
struct Settings {
    need_mib: u64,
    poll: Duration,
    reacquire_checks: u32,
    min_cpu: Duration,
}

impl Settings {
    fn from_env() -> Self {
        Self {
            need_mib: env_u64("NM_GPU_AARNN_NEED_MIB", 512),
            poll: Duration::from_secs(env_u64("NM_GPU_AARNN_POLL_SECS", 5).max(1)),
            reacquire_checks: env_u64("NM_GPU_AARNN_REACQUIRE_CHECKS", 6).max(1) as u32,
            min_cpu: Duration::from_secs(env_u64("NM_GPU_AARNN_MIN_CPU_SECS", 120)),
        }
    }
}

/// How the first manager is chosen.
pub(crate) enum Initial {
    /// No NVIDIA GPU, or arbitration off: select devices as before.
    Unarbitrated,
    /// nm-gpu leased this GPU; build the manager on it.
    Leased {
        index: u32,
        uuid: String,
        since_unix_ms: u64,
    },
    /// The GPU is not spare for us: stay on the CPU for now.
    NotSpare,
    /// More than one NVIDIA GPU: nm-gpu's index cannot yet be matched with
    /// the CUDA/OpenCL device order, so the GPU is not used at all.
    CpuOnly,
}

/// `true` when the accelerator is arbitrated by nm-gpu on this host (an
/// NVIDIA GPU is present and `NM_GPU_LEASE` is not off). Cheap: reads
/// `/proc/driver/nvidia` only.
pub(crate) fn arbitrated() -> bool {
    !lease_disabled() && !nm_gpu::detect::proc_gpus(&nm_gpu::Host::from_env()).is_empty()
}

/// Decide how to start. Takes the lease when the GPU is spare.
pub(crate) fn initial() -> Initial {
    if lease_disabled() {
        return Initial::Unarbitrated;
    }
    let arbiter = Arbiter::from_env();
    let gpus = nm_gpu::detect::proc_gpus(&arbiter.host).len();
    if gpus == 0 {
        return Initial::Unarbitrated;
    }
    if gpus > 1 {
        nm_log!(
            "[compute.lease] nvidia_gpus={gpus} action=cpu_reference reason=\"device order cannot be matched with nm-gpu's index yet\""
        );
        return Initial::CpuOnly;
    }
    let settings = Settings::from_env();
    match take(&arbiter, settings) {
        Some((index, uuid, since_unix_ms)) => Initial::Leased {
            index,
            uuid,
            since_unix_ms,
        },
        None => Initial::NotSpare,
    }
}

/// Lease a spare GPU for this process: `(index, uuid, since)` where `since`
/// is the time just before the lease (release requests made from then on
/// apply to us, even while the manager is still being built), or `None`
/// when nothing is spare. Without a usable lease directory the decision is
/// still made (Gail keeps priority) but not recorded; a busy arbiter lock
/// counts as not spare.
fn take(arbiter: &Arbiter, settings: Settings) -> Option<(u32, String, u64)> {
    let pid = std::process::id();
    let since = unix_ms();
    let decision = match arbiter.lease(PURPOSE, settings.need_mib, pid, None, Notify::File) {
        Ok(decision) => decision,
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            nm_log!("[compute.lease] acquired=0 reason={error:?} action=cpu_reference");
            return None;
        }
        Err(error) => {
            nm_log!(
                "[compute.lease] lease_dir_unusable=1 detail={error:?} action=decide_without_lease"
            );
            arbiter.decide(&Request {
                purpose: PURPOSE,
                need_mib: settings.need_mib,
                holder_pid: Some(pid),
                device: None,
            })
        }
    };
    match decision.chosen {
        Some(chosen) => {
            nm_log!(
                "[compute.lease] acquired=1 device={} uuid={} spare_mib={} need_mib={}",
                chosen.device,
                chosen.uuid,
                chosen.spare_mib,
                settings.need_mib
            );
            Some((chosen.device, chosen.uuid, since))
        }
        None => {
            nm_log!(
                "[compute.lease] acquired=0 reason={:?} action=cpu_reference",
                decision.reason
            );
            None
        }
    }
}

fn give_back(arbiter: &Arbiter) {
    if let Err(error) = arbiter.unlease(PURPOSE, Some(std::process::id())) {
        nm_log!("[compute.lease] unlease_failed=1 detail={error:?}");
    }
}

/// Give the start-up lease back: the GPU did not yield a manager.
pub(crate) fn give_back_now() {
    give_back(&Arbiter::from_env());
    nm_log!("[compute.lease] released=1 reason=no_gpu_manager action=cpu_reference");
}

/// Why the GPU we hold must be given back, if it must.
fn release_reason(arbiter: &Arbiter, held: &Held, settings: Settings) -> Option<String> {
    if let Some(request) = arbiter.store.release_requested_since(
        held.since_unix_ms,
        PURPOSE,
        Some(held.index),
        Some(&held.uuid),
    ) {
        return Some(format!("release request by pid {}", request.requester_pid));
    }
    let decision = arbiter.decide(&Request {
        purpose: PURPOSE,
        need_mib: settings.need_mib,
        holder_pid: Some(std::process::id()),
        device: Some(&held.uuid),
    });
    (!decision.is_spare()).then(|| format!("not spare: {}", decision.reason))
}

/// Start the controller for the manager built on a leased GPU (or for none,
/// when the GPU was not spare at start-up). Only called when [`initial`]
/// arbitrated.
pub(crate) fn start(
    leased: Option<(u32, String, u64, &Arc<OpenCLManager>)>,
    build: fn(u32) -> Option<Arc<OpenCLManager>>,
) {
    let settings = Settings::from_env();
    let arbiter = Arbiter::from_env();
    let held = leased.map(|(index, uuid, since_unix_ms, manager)| Held {
        index,
        uuid,
        since_unix_ms,
        manager: Arc::downgrade(manager),
    });
    let spawned = std::thread::Builder::new()
        .name("aarnn-gpu-lease".into())
        .spawn(move || run(arbiter, settings, held, build));
    if let Err(error) = spawned {
        nm_log!("[compute.lease] controller_start_failed=1 detail={error:?}");
    }
}

fn run(
    arbiter: Arbiter,
    settings: Settings,
    mut held: Option<Held>,
    build: fn(u32) -> Option<Arc<OpenCLManager>>,
) {
    let mut on_cpu_since = Instant::now();
    let mut spare_streak = 0u32;
    // A manager given back but still held by a runner that has not stepped
    // since (a paused runner keeps its device buffers until its next step).
    // The lease goes at once: the VRAM it still holds shows as used to
    // nm-gpu. Re-acquiring waits until it is dropped, so two managers never
    // coexist.
    let mut draining: Option<(Weak<OpenCLManager>, Instant)> = None;
    let mut drain_warned = Instant::now();
    loop {
        std::thread::sleep(settings.poll);
        if let Some((manager, since)) = draining.as_ref() {
            let users = manager.strong_count();
            if users == 0 {
                draining = None;
                nm_log!("[compute.lease] drained=1 last_user_dropped=1");
            } else if drain_warned.elapsed() >= Duration::from_secs(60) {
                drain_warned = Instant::now();
                nm_log!(
                    "[compute.lease] draining=1 users={users} for_secs={} (runners drop the device at their next step)",
                    since.elapsed().as_secs()
                );
            }
        }
        if let Some(current) = held.as_ref() {
            if let Some(reason) = release_reason(&arbiter, current, settings) {
                replace_global_cl_manager(None);
                give_back(&arbiter);
                nm_log!(
                    "[compute.lease] yielding=1 released=1 reason={reason:?} generation={} action=cpu_reference",
                    global_cl_generation()
                );
                draining = held.take().map(|held| (held.manager, Instant::now()));
                drain_warned = Instant::now();
                on_cpu_since = Instant::now();
                spare_streak = 0;
            }
            continue;
        }
        if draining.is_some() {
            continue;
        }
        let spare = arbiter
            .decide(&Request {
                purpose: PURPOSE,
                need_mib: settings.need_mib,
                holder_pid: Some(std::process::id()),
                device: None,
            })
            .is_spare();
        spare_streak = if spare { spare_streak + 1 } else { 0 };
        if spare_streak < settings.reacquire_checks || on_cpu_since.elapsed() < settings.min_cpu {
            continue;
        }
        spare_streak = 0;
        let Some((index, uuid, since_unix_ms)) = take(&arbiter, settings) else {
            continue;
        };
        match build(index) {
            Some(manager) => {
                held = Some(Held {
                    index,
                    uuid,
                    since_unix_ms,
                    manager: Arc::downgrade(&manager),
                });
                replace_global_cl_manager(Some(manager));
                nm_log!(
                    "[compute.lease] reacquired=1 device={index} generation={}",
                    global_cl_generation()
                );
            }
            None => {
                give_back(&arbiter);
                on_cpu_since = Instant::now();
            }
        }
    }
}
