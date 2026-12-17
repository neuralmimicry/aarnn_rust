// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
//! The process-wide accelerator, taken and given back through nm-gpu.
//!
//! On a host with an NVIDIA GPU, AARNN asks nm-gpu (purpose `aarnn`) before
//! it touches the GPU: Gail keeps priority, and nothing is probed (a CUDA
//! context alone takes VRAM) unless the GPU is spare. The lease asks for
//! the device contexts the probe opens (`NM_GPU_AARNN_CONTEXT_MIB`, default
//! 640: a CUDA and an OpenCL context) plus the device buffers of every
//! runner that follows the global manager ([`DeviceNeed`]); the lease grows
//! at the next poll when the networks grow, and the GPU is given back when
//! it is not spare for the grown need. `NM_GPU_AARNN_NEED_MIB` fixes the
//! need instead.
//!
//! A controller thread watches the lease. It gives the GPU back when nm-gpu
//! no longer finds it spare for us or when a release request names us
//! (`nm-gpu release-request`; we poll the request files, so the lease is
//! `notify = file`), and it takes the GPU again after
//! `NM_GPU_AARNN_REACQUIRE_CHECKS` consecutive spare checks (default 6) and
//! at least `NM_GPU_AARNN_MIN_CPU_SECS` on the CPU (default 120), so a busy
//! GPU does not make the simulation flap between devices. A reacquire that
//! fails (no usable manager, or a release request during the probe) backs
//! off exponentially from that minimum, capped at
//! `NM_GPU_AARNN_RETRY_CAP_SECS` (default 3600): each attempt is a
//! two-backend probe of about a minute.
//!
//! Giving the GPU back replaces the global manager with `None` and bumps the
//! generation ([`crate::cl_compute::global_cl_generation`]). Runners compare
//! the generation at their next step boundary, where host state is
//! authoritative, or in their idle loop while paused, drop their device
//! buffers and continue on the CPU (or on a newly acquired manager); the
//! spiking simulator checks it every step and GA evaluations never use the
//! leased manager. **The lease is removed only once the last holder has
//! dropped the old manager**: until then its contexts and buffers still
//! take VRAM, and the lease says so. A holder that is slow to drop is
//! logged every minute. If the controller cannot start or panics, the GPU
//! is given back the same way and AARNN stays on the CPU.
//!
//! Hosts without an NVIDIA GPU (no `/proc/driver/nvidia/gpus` entries and
//! no NVIDIA device nodes) keep the plain device selection. A host with
//! NVIDIA device nodes whose GPUs nm-gpu cannot see cannot be arbitrated
//! and stays on the CPU. `NM_GPU_LEASE=0` turns the arbitration off: the
//! GPU is then used without a lease.

use crate::cl_compute::{OpenCLManager, global_cl_generation, replace_global_cl_manager};
use nm_gpu::{Arbiter, Notify, Request};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const PURPOSE: &str = "aarnn";
const MIB: u64 = 1024 * 1024;
/// How often a holder that keeps a given-back manager is logged.
const DRAIN_WARN: Duration = Duration::from_secs(60);

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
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

/// Device memory a runner's buffers take while it follows the global
/// manager, counted in the lease for as long as the runner lives.
pub struct DeviceNeed(Arc<AtomicU64>);

/// The live [`DeviceNeed`]s.
struct Needs(Mutex<Vec<Weak<AtomicU64>>>);

static NEEDS: Needs = Needs(Mutex::new(Vec::new()));

impl Needs {
    fn register(&self) -> DeviceNeed {
        let bytes = Arc::new(AtomicU64::new(0));
        let mut needs = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Runners come and go (GA builds one per evaluation) and nothing
        // may poll the total on a host without a lease: prune here too.
        needs.retain(|need| need.strong_count() > 0);
        needs.push(Arc::downgrade(&bytes));
        DeviceNeed(bytes)
    }

    fn total_bytes(&self) -> u64 {
        let mut needs = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        needs.retain(|need| need.strong_count() > 0);
        needs
            .iter()
            .filter_map(Weak::upgrade)
            .fold(0u64, |sum, need| {
                sum.saturating_add(need.load(Ordering::Relaxed))
            })
    }
}

impl DeviceNeed {
    pub fn new() -> Self {
        NEEDS.register()
    }

    /// The runner's current estimate (0 when it does not follow the global
    /// manager).
    pub fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Default for DeviceNeed {
    fn default() -> Self {
        Self::new()
    }
}

/// The device buffers of every live runner that follows the global manager.
pub fn registered_buffer_bytes() -> u64 {
    NEEDS.total_bytes()
}

/// A lease nm-gpu recorded for us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lease {
    pub index: u32,
    pub uuid: String,
    /// Just before the lease was taken: release requests made from then on
    /// apply to us, even while the manager is still being built.
    pub since_unix_ms: u64,
    pub need_mib: u64,
}

/// The lease settings, read once from the environment.
#[derive(Clone, Copy, Debug)]
struct Settings {
    fixed_need_mib: Option<u64>,
    context_mib: u64,
    poll: Duration,
    reacquire_checks: u32,
    min_cpu: Duration,
    retry_cap: Duration,
}

impl Settings {
    fn from_env() -> Self {
        Self {
            fixed_need_mib: env_u64("NM_GPU_AARNN_NEED_MIB"),
            context_mib: env_u64("NM_GPU_AARNN_CONTEXT_MIB").unwrap_or(640),
            poll: Duration::from_secs(env_u64("NM_GPU_AARNN_POLL_SECS").unwrap_or(5).max(1)),
            reacquire_checks: env_u64("NM_GPU_AARNN_REACQUIRE_CHECKS")
                .unwrap_or(6)
                .clamp(1, u32::MAX as u64) as u32,
            min_cpu: Duration::from_secs(env_u64("NM_GPU_AARNN_MIN_CPU_SECS").unwrap_or(120)),
            retry_cap: Duration::from_secs(env_u64("NM_GPU_AARNN_RETRY_CAP_SECS").unwrap_or(3600)),
        }
    }

    /// The MiB to lease for `buffer_bytes` of runner buffers.
    fn need_mib(&self, buffer_bytes: u64) -> u64 {
        self.fixed_need_mib
            .unwrap_or_else(|| self.context_mib.saturating_add(buffer_bytes.div_ceil(MIB)))
    }

    /// The wait after `failures` consecutive failed reacquires: twice the
    /// minimum time on the CPU after the first, doubling up to the cap.
    fn backoff(&self, failures: u32) -> Duration {
        let base = self.min_cpu.max(Duration::from_secs(1));
        let doubled = base.saturating_mul(1u32 << failures.min(20));
        doubled.min(self.retry_cap.max(base))
    }
}

/// Whether nm-gpu arbitrates the GPU on this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// No NVIDIA GPU, or `NM_GPU_LEASE=0`: select devices as before.
    Unarbitrated,
    /// nm-gpu sees this many NVIDIA GPUs.
    Arbitrated { gpus: usize },
    /// GPU device nodes exist but nm-gpu sees no GPU (no
    /// `/proc/driver/nvidia/gpus`: a container without the driver's proc
    /// tree, or WSL2, whose GPU is `/dev/dxg` with no NVIDIA nodes at all):
    /// the GPU cannot be arbitrated, so it is not used (fail closed;
    /// `NM_GPU_LEASE=0` opts out).
    CannotArbitrate,
}

fn classify(lease_disabled: bool, proc_gpus: usize, nvidia_device_nodes: bool) -> Mode {
    if lease_disabled {
        Mode::Unarbitrated
    } else if proc_gpus > 0 {
        Mode::Arbitrated { gpus: proc_gpus }
    } else if nvidia_device_nodes {
        Mode::CannotArbitrate
    } else {
        Mode::Unarbitrated
    }
}

/// `nvidiactl`, `nvidiaN` or WSL2's `dxg` (the paravirtualised GPU every
/// CUDA/OpenCL call on WSL2 goes through) in `dev`.
fn has_nvidia_device_nodes(dev: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dev) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name == "nvidiactl"
            || name == "dxg"
            || name
                .strip_prefix("nvidia")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub(crate) fn mode() -> Mode {
    if lease_disabled() {
        return Mode::Unarbitrated;
    }
    let gpus = nm_gpu::detect::proc_gpus(&nm_gpu::Host::from_env()).len();
    classify(
        false,
        gpus,
        gpus == 0 && has_nvidia_device_nodes(std::path::Path::new("/dev")),
    )
}

/// `true` unless the GPU is selected without nm-gpu (no NVIDIA GPU, or
/// `NM_GPU_LEASE=0`): code other than the global manager must then not
/// open contexts of its own. Cheap: reads `/proc/driver/nvidia` and `/dev`.
pub(crate) fn arbitrated() -> bool {
    mode() != Mode::Unarbitrated
}

/// How the first manager is chosen.
pub(crate) enum Initial {
    /// No NVIDIA GPU, or arbitration off: select devices as before.
    Unarbitrated,
    /// nm-gpu leased this GPU; build the manager on it.
    Leased(Lease),
    /// The GPU is not spare for us: stay on the CPU for now.
    NotSpare,
    /// The GPU is not used at all: more than one NVIDIA GPU (nm-gpu's index
    /// cannot yet be matched with the CUDA/OpenCL device order), or a GPU
    /// nm-gpu cannot see.
    CpuOnly,
}

/// Decide how to start. Takes the lease when the GPU is spare.
pub(crate) fn initial() -> Initial {
    match mode() {
        Mode::Unarbitrated => Initial::Unarbitrated,
        Mode::CannotArbitrate => {
            nm_log!(
                "[compute.lease] action=cpu_reference reason=\"NVIDIA device nodes but no /proc/driver/nvidia/gpus: nm-gpu cannot arbitrate (NM_GPU_LEASE=0 uses the GPU without a lease)\""
            );
            Initial::CpuOnly
        }
        Mode::Arbitrated { gpus } if gpus > 1 => {
            nm_log!(
                "[compute.lease] nvidia_gpus={gpus} action=cpu_reference reason=\"device order cannot be matched with nm-gpu's index yet\""
            );
            Initial::CpuOnly
        }
        Mode::Arbitrated { .. } => {
            let port = NmGpu::from_env();
            let need = port.settings.need_mib(registered_buffer_bytes());
            match port.take(need, None) {
                Some(lease) => Initial::Leased(lease),
                None => Initial::NotSpare,
            }
        }
    }
}

/// What the controller does to the outside world: nm-gpu and the global
/// manager in production ([`NmGpu`]), a recording fake in the tests.
trait Port<M> {
    /// Why the GPU of `lease` must be given back: a release request since
    /// the lease, or the GPU no longer spare for `need_mib`.
    fn release_reason(&self, lease: &Lease, need_mib: u64) -> Option<String>;
    fn spare(&self, need_mib: u64) -> bool;
    /// Lease (or re-lease, replacing ours) `need_mib`, on `uuid` if given;
    /// `None` when not spare or when the lease cannot be recorded.
    fn take(&self, need_mib: u64, uuid: Option<&str>) -> Option<Lease>;
    fn give_back(&self);
    fn build(&self, index: u32) -> Option<Arc<M>>;
    fn publish(&self, manager: Option<Arc<M>>);
    fn buffer_bytes(&self) -> u64;
}

/// The production [`Port`].
struct NmGpu {
    arbiter: Arbiter,
    settings: Settings,
    build: fn(u32) -> Option<Arc<OpenCLManager>>,
}

impl NmGpu {
    fn from_env() -> Self {
        Self {
            arbiter: Arbiter::from_env(),
            settings: Settings::from_env(),
            build: |_| None,
        }
    }
}

impl Port<OpenCLManager> for NmGpu {
    fn release_reason(&self, lease: &Lease, need_mib: u64) -> Option<String> {
        if let Some(request) = self.arbiter.store.release_requested_since(
            lease.since_unix_ms,
            PURPOSE,
            Some(lease.index),
            Some(&lease.uuid),
        ) {
            return Some(format!("release request by pid {}", request.requester_pid));
        }
        let decision = self.arbiter.decide(&Request {
            purpose: PURPOSE,
            need_mib,
            holder_pid: Some(std::process::id()),
            device: Some(&lease.uuid),
        });
        (!decision.is_spare()).then(|| format!("not spare: {}", decision.reason))
    }

    fn spare(&self, need_mib: u64) -> bool {
        self.arbiter
            .decide(&Request {
                purpose: PURPOSE,
                need_mib,
                holder_pid: Some(std::process::id()),
                device: None,
            })
            .is_spare()
    }

    /// A lease that cannot be taken or recorded (busy arbiter lock,
    /// unusable lease directory) counts as not spare: without a recorded
    /// lease other launchers would not see our reservation, and nm-gpu
    /// refuses the GPU anyway when it cannot read the leases (Gail keeps
    /// priority). A failed re-lease keeps the previous lease.
    fn take(&self, need_mib: u64, uuid: Option<&str>) -> Option<Lease> {
        let pid = std::process::id();
        let since_unix_ms = unix_ms();
        let decision = match self
            .arbiter
            .lease(PURPOSE, need_mib, pid, uuid, Notify::File)
        {
            Ok(decision) => decision,
            Err(error) => {
                nm_log!(
                    "[compute.lease] acquired=0 lease_failed=1 detail={error:?} dir={} action=cpu_reference",
                    self.arbiter.store.dir().display()
                );
                return None;
            }
        };
        match decision.chosen {
            Some(chosen) => {
                nm_log!(
                    "[compute.lease] acquired=1 device={} uuid={} spare_mib={} need_mib={need_mib}",
                    chosen.device,
                    chosen.uuid,
                    chosen.spare_mib,
                );
                Some(Lease {
                    index: chosen.device,
                    uuid: chosen.uuid,
                    since_unix_ms,
                    need_mib,
                })
            }
            None => {
                nm_log!(
                    "[compute.lease] acquired=0 need_mib={need_mib} reason={:?} action=cpu_reference",
                    decision.reason
                );
                None
            }
        }
    }

    fn give_back(&self) {
        if let Err(error) = self.arbiter.unlease(PURPOSE, Some(std::process::id())) {
            nm_log!("[compute.lease] unlease_failed=1 detail={error:?}");
        }
    }

    fn build(&self, index: u32) -> Option<Arc<OpenCLManager>> {
        (self.build)(index)
    }

    fn publish(&self, manager: Option<Arc<OpenCLManager>>) {
        replace_global_cl_manager(manager);
    }

    fn buffer_bytes(&self) -> u64 {
        registered_buffer_bytes()
    }
}

/// Give the start-up lease back: the GPU did not yield a usable manager.
pub(crate) fn give_back_now(reason: &str) {
    NmGpu::from_env().give_back();
    nm_log!("[compute.lease] released=1 reason={reason:?} action=cpu_reference");
}

/// A manager given back but possibly still held by a runner.
struct Draining<M> {
    manager: Weak<M>,
    since: Instant,
    warned: Instant,
}

/// The lease state machine; [`Controller::tick`] runs once per poll.
struct Controller<M> {
    settings: Settings,
    held: Option<(Lease, Weak<M>)>,
    /// Re-acquiring waits until the given-back manager is dropped, so two
    /// managers never coexist, and the lease stays until then.
    draining: Option<Draining<M>>,
    on_cpu_since: Instant,
    spare_streak: u32,
    failures: u32,
    retry_at: Option<Instant>,
    /// After a panic: give the GPU back and stop.
    abandoned: bool,
}

impl<M> Controller<M> {
    fn new(settings: Settings, held: Option<(Lease, Weak<M>)>, now: Instant) -> Self {
        Self {
            settings,
            held,
            draining: None,
            on_cpu_since: now,
            spare_streak: 0,
            failures: 0,
            retry_at: None,
            abandoned: false,
        }
    }

    fn tick(&mut self, port: &impl Port<M>, now: Instant) {
        if self.drain(port, now) || self.abandoned {
            return;
        }
        if let Some((lease, _)) = self.held.as_mut() {
            let need = self.settings.need_mib(port.buffer_bytes());
            let mut reason = None;
            if need > lease.need_mib {
                match port.take(need, Some(&lease.uuid)) {
                    Some(grown) if grown.index == lease.index => lease.need_mib = need,
                    _ => reason = Some(format!("not spare for the grown need of {need} MiB")),
                }
            }
            let reason = reason.or_else(|| port.release_reason(lease, lease.need_mib));
            if let Some(reason) = reason {
                self.yield_gpu(port, now, &reason);
            }
            return;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        let need = self.settings.need_mib(port.buffer_bytes());
        self.spare_streak = if port.spare(need) {
            self.spare_streak.saturating_add(1)
        } else {
            0
        };
        if self.spare_streak < self.settings.reacquire_checks
            || now.saturating_duration_since(self.on_cpu_since) < self.settings.min_cpu
        {
            return;
        }
        self.spare_streak = 0;
        let Some(lease) = port.take(need, None) else {
            return;
        };
        let Some(manager) = port.build(lease.index) else {
            port.give_back();
            self.failed(now, "no usable manager on the leased GPU");
            return;
        };
        // A release request during the probe (about a minute) wins: the
        // manager is dropped before anyone can launch on it.
        if let Some(reason) = port.release_reason(&lease, lease.need_mib) {
            drop(manager);
            port.give_back();
            self.failed(now, &reason);
            return;
        }
        let index = lease.index;
        self.held = Some((lease, Arc::downgrade(&manager)));
        port.publish(Some(manager));
        self.failures = 0;
        self.retry_at = None;
        nm_log!(
            "[compute.lease] reacquired=1 device={index} generation={}",
            global_cl_generation()
        );
    }

    /// `true` while a given-back manager is still held; gives the lease back
    /// once it is not.
    fn drain(&mut self, port: &impl Port<M>, now: Instant) -> bool {
        let Some(draining) = self.draining.as_mut() else {
            return false;
        };
        let users = draining.manager.strong_count();
        if users == 0 {
            let for_ms = now.saturating_duration_since(draining.since).as_millis();
            self.draining = None;
            port.give_back();
            nm_log!("[compute.lease] released=1 last_user_dropped=1 drained_ms={for_ms}");
            return false;
        }
        if now.saturating_duration_since(draining.warned) >= DRAIN_WARN {
            draining.warned = now;
            nm_log!(
                "[compute.lease] draining=1 users={users} for_secs={} (the lease stays until every holder drops the device)",
                now.saturating_duration_since(draining.since).as_secs()
            );
        }
        true
    }

    /// Moves a held manager to draining. The state changes before any call
    /// that can panic (publish, logging): a panic part-way through then
    /// finds the manager draining, and the lease stays until every holder
    /// has dropped it.
    fn start_draining(&mut self, now: Instant) {
        if let Some((_, manager)) = self.held.take() {
            self.draining = Some(Draining {
                manager,
                since: now,
                warned: now,
            });
        }
    }

    fn yield_gpu(&mut self, port: &impl Port<M>, now: Instant, reason: &str) {
        if self.held.is_none() {
            return;
        }
        self.start_draining(now);
        self.on_cpu_since = now;
        self.spare_streak = 0;
        port.publish(None);
        nm_log!(
            "[compute.lease] yielding=1 reason={reason:?} generation={} action=cpu_reference",
            global_cl_generation()
        );
        self.drain(port, now);
    }

    fn failed(&mut self, now: Instant, reason: &str) {
        self.failures = self.failures.saturating_add(1);
        self.on_cpu_since = now;
        let wait = self.settings.backoff(self.failures);
        self.retry_at = Some(now + wait);
        nm_log!(
            "[compute.lease] reacquire_failed=1 reason={reason:?} failures={} retry_in_secs={} action=cpu_reference",
            self.failures,
            wait.as_secs()
        );
    }

    /// After a panic: the GPU goes as on a release, the lease once drained,
    /// and the controller stops (AARNN stays on the CPU).
    fn abandon(&mut self, port: &impl Port<M>, now: Instant) {
        self.abandoned = true;
        self.start_draining(now);
        port.publish(None);
        if self.draining.is_none() {
            port.give_back();
        } else {
            self.drain(port, now);
        }
    }

    /// `false` once the controller has stopped.
    fn running(&self) -> bool {
        !(self.abandoned && self.draining.is_none())
    }
}

/// One tick with panics contained: a panicking tick gives the GPU back.
fn guarded_tick<M>(ctl: &mut Controller<M>, port: &impl Port<M>, now: Instant) -> bool {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| ctl.tick(port, now))) {
        let detail = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        nm_err!(
            "[compute.lease] controller_panicked=1 detail={detail:?} action=cpu_reference (the GPU is given back once released)"
        );
        if catch_unwind(AssertUnwindSafe(|| ctl.abandon(port, now))).is_err() {
            // Fail closed: a manager someone may still hold keeps the lease
            // (later ticks drain it); only an unheld one is given back now.
            ctl.abandoned = true;
            ctl.start_draining(now);
            if ctl.draining.is_none() {
                let _ = catch_unwind(AssertUnwindSafe(|| port.give_back()));
            }
        }
    }
    ctl.running()
}

/// Start the controller. `leased`: the start-up lease and the manager built
/// on it. Returns the manager to install as the global one: `None` (and the
/// lease given back) when the controller cannot run or a release request
/// arrived during the probe. The controller then keeps running for a
/// later reacquire unless it could not start at all.
fn start_with<M, P>(
    port: Arc<P>,
    settings: Settings,
    leased: Option<(Lease, Arc<M>)>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Option<Arc<M>>
where
    M: Send + Sync + 'static,
    P: Port<M> + Send + Sync + 'static,
{
    let now = Instant::now();
    let leased = leased.and_then(|(lease, manager)| {
        match port.release_reason(&lease, lease.need_mib) {
            Some(reason) => {
                drop(manager);
                port.give_back();
                nm_log!(
                    "[compute.lease] released=1 reason={reason:?} during=probe action=cpu_reference"
                );
                None
            }
            None => Some((lease, manager)),
        }
    });
    let held = leased
        .as_ref()
        .map(|(lease, manager)| (lease.clone(), Arc::downgrade(manager)));
    let controller = Controller::new(settings, held, now);
    let thread_port = Arc::clone(&port);
    let spawned = spawn(Box::new(move || {
        let mut controller = controller;
        loop {
            std::thread::sleep(controller.settings.poll);
            if !guarded_tick(&mut controller, &*thread_port, Instant::now()) {
                nm_log!("[compute.lease] controller_stopped=1 action=cpu_reference");
                return;
            }
        }
    }));
    match spawned {
        Ok(()) => leased.map(|(_, manager)| manager),
        Err(error) => {
            nm_err!(
                "[compute.lease] controller_start_failed=1 detail={error:?} action=cpu_reference"
            );
            if let Some((_, manager)) = leased {
                // Nobody else holds it yet: the context goes now.
                drop(manager);
                port.give_back();
            }
            None
        }
    }
}

/// Start the controller for the manager built on a leased GPU (or for none,
/// when the GPU was not spare at start-up) and return the manager to
/// install. Only called when [`initial`] arbitrated.
pub(crate) fn start(
    leased: Option<(Lease, Arc<OpenCLManager>)>,
    build: fn(u32) -> Option<Arc<OpenCLManager>>,
) -> Option<Arc<OpenCLManager>> {
    let mut port = NmGpu::from_env();
    port.build = build;
    let settings = port.settings;
    start_with(Arc::new(port), settings, leased, |run| {
        std::thread::Builder::new()
            .name("aarnn-gpu-lease".into())
            .spawn(run)
            .map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Cell` that is `Sync`, for the controller thread's bounds.
    #[derive(Default)]
    struct Cell<T>(Mutex<T>);

    impl<T: Clone> Cell<T> {
        fn get(&self) -> T {
            self.0.lock().unwrap().clone()
        }
        fn set(&self, value: T) {
            *self.0.lock().unwrap() = value;
        }
    }

    /// A fake GPU: what nm-gpu would say, and a record of what was done.
    #[derive(Default)]
    struct Fake {
        spare: Cell<bool>,
        release: Mutex<Option<String>>,
        /// `release_reason` answers this only after `take` (a request that
        /// arrives during the probe).
        release_after_take: Mutex<Option<String>>,
        build_ok: Cell<bool>,
        panic_on_release_check: Cell<bool>,
        /// The next this-many publishes panic.
        panic_on_publish: Cell<u32>,
        buffer_bytes: Cell<u64>,
        leased_mib: Cell<Option<u64>>,
        takes: Cell<u32>,
        builds: Cell<u32>,
        give_backs: Cell<u32>,
        published: Mutex<Vec<Option<Arc<u32>>>>,
        /// The managers the fake built, to see whether they were dropped.
        built: Mutex<Vec<Weak<u32>>>,
    }

    impl Port<u32> for Fake {
        fn release_reason(&self, _lease: &Lease, need_mib: u64) -> Option<String> {
            if self.panic_on_release_check.get() {
                panic!("nm-gpu went away");
            }
            if let Some(reason) = self.release.lock().unwrap().clone() {
                return Some(reason);
            }
            if self.takes.get() > 0
                && let Some(reason) = self.release_after_take.lock().unwrap().clone()
            {
                return Some(reason);
            }
            (!self.spare.get()).then(|| format!("not spare for {need_mib}"))
        }
        fn spare(&self, _need_mib: u64) -> bool {
            self.spare.get()
        }
        fn take(&self, need_mib: u64, _uuid: Option<&str>) -> Option<Lease> {
            self.takes.set(self.takes.get() + 1);
            if !self.spare.get() {
                return None;
            }
            self.leased_mib.set(Some(need_mib));
            Some(Lease {
                index: 0,
                uuid: "GPU-fake".into(),
                since_unix_ms: 0,
                need_mib,
            })
        }
        fn give_back(&self) {
            self.give_backs.set(self.give_backs.get() + 1);
            self.leased_mib.set(None);
        }
        fn build(&self, _index: u32) -> Option<Arc<u32>> {
            self.builds.set(self.builds.get() + 1);
            if !self.build_ok.get() {
                return None;
            }
            let manager = Arc::new(7);
            self.built.lock().unwrap().push(Arc::downgrade(&manager));
            Some(manager)
        }
        fn publish(&self, manager: Option<Arc<u32>>) {
            let panics = self.panic_on_publish.get();
            if panics > 0 {
                self.panic_on_publish.set(panics - 1);
                panic!("publishing the global manager failed");
            }
            self.published.lock().unwrap().push(manager);
        }
        fn buffer_bytes(&self) -> u64 {
            self.buffer_bytes.get()
        }
    }

    impl Fake {
        /// The global manager as published last (`None` before any publish).
        fn current(&self) -> Option<Arc<u32>> {
            self.published.lock().unwrap().last().cloned().flatten()
        }
        /// Drop the fake's copies of published managers (the global slot
        /// keeps only the current one).
        fn forget_old(&self) {
            let current = self.current();
            self.published.lock().unwrap().clear();
            self.published.lock().unwrap().push(current);
        }
    }

    fn settings() -> Settings {
        Settings {
            fixed_need_mib: None,
            context_mib: 640,
            poll: Duration::from_secs(5),
            reacquire_checks: 2,
            min_cpu: Duration::from_secs(120),
            retry_cap: Duration::from_secs(1000),
        }
    }

    fn lease(need_mib: u64) -> Lease {
        Lease {
            index: 0,
            uuid: "GPU-fake".into(),
            since_unix_ms: 0,
            need_mib,
        }
    }

    fn held(fake: &Fake, manager: Arc<u32>) -> Controller<u32> {
        fake.leased_mib.set(Some(640));
        Controller::new(
            settings(),
            Some((lease(640), Arc::downgrade(&manager))),
            Instant::now(),
        )
    }

    #[test]
    fn the_lease_stays_until_every_holder_drops_the_old_manager() {
        let fake = Fake::default();
        fake.spare.set(true);
        let manager = Arc::new(7u32);
        fake.publish(Some(Arc::clone(&manager)));
        let mut ctl = held(&fake, Arc::clone(&manager));
        let runner_copy = Arc::clone(&manager);
        drop(manager);
        let t0 = Instant::now();
        *fake.release.lock().unwrap() = Some("release request by pid 42".into());
        ctl.tick(&fake, t0);
        assert!(fake.current().is_none(), "the global manager is given back");
        fake.forget_old();
        assert_eq!(fake.give_backs.get(), 0, "a runner still holds the device");
        assert!(fake.leased_mib.get().is_some());
        ctl.tick(&fake, t0 + Duration::from_secs(5));
        assert_eq!(fake.give_backs.get(), 0);
        drop(runner_copy);
        ctl.tick(&fake, t0 + Duration::from_secs(10));
        assert_eq!(
            fake.give_backs.get(),
            1,
            "given back once the last holder dropped it"
        );
        assert!(fake.leased_mib.get().is_none());
    }

    #[test]
    fn an_unheld_manager_is_given_back_at_once() {
        let fake = Fake::default();
        let manager = Arc::new(7u32);
        let mut ctl = held(&fake, Arc::clone(&manager));
        drop(manager);
        ctl.tick(&fake, Instant::now());
        assert_eq!(fake.give_backs.get(), 1);
    }

    #[test]
    fn a_release_request_during_the_reacquire_probe_wins() {
        let fake = Fake::default();
        fake.spare.set(true);
        fake.build_ok.set(true);
        *fake.release_after_take.lock().unwrap() = Some("release request by pid 9".into());
        let t0 = Instant::now();
        let mut ctl: Controller<u32> = Controller::new(settings(), None, t0);
        for step in 1..=30u64 {
            ctl.tick(&fake, t0 + Duration::from_secs(5 * step));
            if fake.builds.get() > 0 {
                break;
            }
        }
        assert_eq!(fake.builds.get(), 1);
        assert!(
            fake.published.lock().unwrap().is_empty(),
            "nothing is published after a release request"
        );
        assert_eq!(fake.give_backs.get(), 1);
        assert!(
            fake.built
                .lock()
                .unwrap()
                .iter()
                .all(|m| m.strong_count() == 0),
            "the probed manager is dropped"
        );
    }

    #[test]
    fn failed_reacquires_back_off_up_to_a_cap() {
        let fake = Fake::default();
        fake.spare.set(true);
        fake.build_ok.set(false);
        let t0 = Instant::now();
        let mut ctl: Controller<u32> = Controller::new(settings(), None, t0);
        let mut now = t0;
        let mut build_times = Vec::new();
        while now < t0 + Duration::from_secs(4 * 3600) {
            now += Duration::from_secs(5);
            let before = fake.builds.get();
            ctl.tick(&fake, now);
            if fake.builds.get() > before {
                build_times.push(now.duration_since(t0).as_secs());
            }
        }
        let gaps: Vec<u64> = build_times.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.len() >= 4, "{build_times:?}");
        // 120 s, then doubling: 240, 480, 960, then the 1000 s cap.
        assert!(gaps[0] >= 240 && gaps[0] < 260, "{gaps:?}");
        assert!(gaps[1] >= 480 && gaps[1] < 500, "{gaps:?}");
        assert!(gaps[2] >= 960 && gaps[2] < 980, "{gaps:?}");
        assert!(
            gaps[3..].iter().all(|&g| (1000..1020).contains(&g)),
            "{gaps:?}"
        );
        assert_eq!(fake.give_backs.get(), fake.builds.get());
    }

    #[test]
    fn a_panicking_tick_gives_the_gpu_back_and_stops() {
        let fake = Fake::default();
        fake.spare.set(true);
        fake.build_ok.set(true);
        let manager = Arc::new(7u32);
        fake.publish(Some(Arc::clone(&manager)));
        let mut ctl = held(&fake, Arc::clone(&manager));
        let runner_copy = Arc::clone(&manager);
        drop(manager);
        fake.panic_on_release_check.set(true);
        let t0 = Instant::now();
        assert!(guarded_tick(&mut ctl, &fake, t0), "draining a held copy");
        assert!(fake.current().is_none(), "the global manager is given back");
        fake.forget_old();
        assert_eq!(fake.give_backs.get(), 0);
        drop(runner_copy);
        assert!(!guarded_tick(&mut ctl, &fake, t0 + Duration::from_secs(5)));
        assert_eq!(fake.give_backs.get(), 1);
        // Stopped: no reacquire however spare the GPU is.
        fake.panic_on_release_check.set(false);
        for step in 2..200u64 {
            ctl.tick(&fake, t0 + Duration::from_secs(5 * step));
        }
        assert_eq!(fake.builds.get(), 0);
    }

    /// J: a panic while yielding (in publish, or again in abandon's
    /// publish) must not give the lease back while a runner, or the global
    /// slot, still holds the manager.
    #[test]
    fn a_panic_while_yielding_keeps_the_lease_until_every_holder_drops() {
        for panicking_publishes in [1u32, 2] {
            let fake = Fake::default();
            fake.spare.set(true);
            let manager = Arc::new(7u32);
            fake.publish(Some(Arc::clone(&manager)));
            let mut ctl = held(&fake, Arc::clone(&manager));
            let runner_copy = Arc::clone(&manager);
            drop(manager);
            *fake.release.lock().unwrap() = Some("release request by pid 42".into());
            fake.panic_on_publish.set(panicking_publishes);
            let t0 = Instant::now();
            assert!(
                guarded_tick(&mut ctl, &fake, t0),
                "{panicking_publishes}: draining a held copy"
            );
            assert_eq!(
                fake.give_backs.get(),
                0,
                "{panicking_publishes}: a runner still holds the device"
            );
            assert!(fake.leased_mib.get().is_some());
            if panicking_publishes == 1 {
                assert!(fake.current().is_none(), "abandon published None");
                fake.forget_old();
            }
            assert!(guarded_tick(&mut ctl, &fake, t0 + Duration::from_secs(5)));
            assert_eq!(fake.give_backs.get(), 0);
            drop(runner_copy);
            if panicking_publishes == 2 {
                // Both publishes failed: the global slot still holds the
                // manager, so the lease stays until it is cleared.
                assert!(guarded_tick(&mut ctl, &fake, t0 + Duration::from_secs(10)));
                assert_eq!(fake.give_backs.get(), 0, "the global slot holds it");
                fake.published.lock().unwrap().clear();
            }
            assert!(!guarded_tick(&mut ctl, &fake, t0 + Duration::from_secs(15)));
            assert_eq!(fake.give_backs.get(), 1, "{panicking_publishes}");
        }
    }

    #[test]
    fn a_controller_that_cannot_start_gives_the_gpu_back() {
        let fake = Arc::new(Fake::default());
        fake.spare.set(true);
        fake.leased_mib.set(Some(640));
        let manager = Arc::new(7u32);
        let weak = Arc::downgrade(&manager);
        let installed = start_with(
            Arc::clone(&fake),
            settings(),
            Some((lease(640), manager)),
            |_| Err(std::io::Error::other("no threads left")),
        );
        assert!(installed.is_none(), "the GPU is not used");
        assert_eq!(weak.strong_count(), 0, "the context is dropped");
        assert_eq!(fake.give_backs.get(), 1);
    }

    #[test]
    fn a_release_request_during_the_start_up_probe_wins() {
        let fake = Arc::new(Fake::default());
        fake.spare.set(true);
        *fake.release.lock().unwrap() = Some("release request by pid 3".into());
        let manager = Arc::new(7u32);
        let weak = Arc::downgrade(&manager);
        let installed = start_with(
            Arc::clone(&fake),
            settings(),
            Some((lease(640), manager)),
            |_| Ok(()),
        );
        assert!(installed.is_none());
        assert_eq!(weak.strong_count(), 0);
        assert_eq!(fake.give_backs.get(), 1);
    }

    #[test]
    fn the_lease_grows_with_the_networks_and_yields_when_not_spare() {
        let fake = Fake::default();
        fake.spare.set(true);
        let manager = Arc::new(7u32);
        let mut ctl = held(&fake, Arc::clone(&manager));
        let t0 = Instant::now();
        fake.buffer_bytes.set(300 * MIB + 1);
        ctl.tick(&fake, t0);
        assert_eq!(fake.leased_mib.get(), Some(640 + 301));
        assert!(ctl.held.is_some());
        fake.buffer_bytes.set(2000 * MIB);
        fake.spare.set(false);
        ctl.tick(&fake, t0 + Duration::from_secs(5));
        assert!(ctl.held.is_none(), "not spare for the grown need: yield");
        assert!(fake.current().is_none());
    }

    #[test]
    fn the_need_counts_contexts_and_registered_buffers() {
        let s = settings();
        assert_eq!(s.need_mib(0), 640);
        assert_eq!(s.need_mib(1), 641);
        assert_eq!(s.need_mib(10 * MIB), 650);
        let fixed = Settings {
            fixed_need_mib: Some(512),
            ..s
        };
        assert_eq!(fixed.need_mib(10_000 * MIB), 512);

        let needs = Needs(Mutex::new(Vec::new()));
        let a = needs.register();
        let b = needs.register();
        a.set(3 * MIB);
        b.set(5 * MIB);
        assert_eq!(needs.total_bytes(), 8 * MIB);
        drop(b);
        assert_eq!(needs.total_bytes(), 3 * MIB);
        a.set(0);
        assert_eq!(needs.total_bytes(), 0);

        // Dropped needs do not pile up when nothing polls the total.
        for _ in 0..1000 {
            drop(needs.register());
        }
        assert!(needs.0.lock().unwrap().len() <= 2);
    }

    #[test]
    fn a_gpu_nm_gpu_cannot_see_is_not_used_without_an_explicit_opt_out() {
        assert_eq!(classify(false, 0, true), Mode::CannotArbitrate);
        assert_eq!(classify(true, 0, true), Mode::Unarbitrated);
        assert_eq!(classify(false, 0, false), Mode::Unarbitrated);
        assert_eq!(classify(false, 1, true), Mode::Arbitrated { gpus: 1 });
        let dir = std::env::temp_dir().join(format!("aarnn-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nvidia-modeset"), b"").unwrap();
        std::fs::write(dir.join("null"), b"").unwrap();
        assert!(!has_nvidia_device_nodes(&dir));
        std::fs::write(dir.join("nvidia0"), b"").unwrap();
        assert!(has_nvidia_device_nodes(&dir));
        std::fs::remove_file(dir.join("nvidia0")).unwrap();
        std::fs::write(dir.join("nvidiactl"), b"").unwrap();
        assert!(has_nvidia_device_nodes(&dir));
        std::fs::remove_file(dir.join("nvidiactl")).unwrap();
        assert!(!has_nvidia_device_nodes(&dir));
        // L: WSL2 has /dev/dxg and no NVIDIA nodes or proc tree; it fails
        // closed instead of using the GPU unarbitrated.
        std::fs::write(dir.join("dxg"), b"").unwrap();
        assert!(has_nvidia_device_nodes(&dir));
        assert_eq!(
            classify(false, 0, has_nvidia_device_nodes(&dir)),
            Mode::CannotArbitrate
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
