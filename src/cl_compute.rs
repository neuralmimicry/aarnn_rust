// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # OpenCL GPGPU Acceleration Manager
//!
//! This module provides the infrastructure to accelerate neural simulation
//! tasks using OpenCL on compatible GPUs.
//!
//! ## Accelerated Operations:
//! - **Neuron Step**: Parallel update of membrane potentials (LIF/Izhikevich).
//! - **Synaptic Accumulation**: Both dense and sparse (CSR) matrix-vector
//!   multiplication for current integration.
//! - **Synaptic Plasticity**: Online weight updates (STDP/Hebb/Oja).
//! - **Morphology Energy**: Spatial density calculations for growth guidance.
//!
//! The manager handles OpenCL context creation, program compilation, and
//! command queue orchestration. Data is managed via `CLBuffers` and `CLSparseBuffers`.

#![cfg(feature = "opencl")]

use crate::aarnn::dynamics::{
    NmdaGate, NmdaGateDeviceArgs, SynapticDriveParams, apply_synaptic_filter,
};
use crate::aarnn::maintenance::{
    PlasticityTerms, apply_matrix_plasticity, homeostasis_decay_reference,
    homeostasis_spikes_reference,
};
use crate::aarnn::plasticity::{
    PlasticityRule, ShortTermPlasticityParams, ShortTermPlasticityState, release_draw,
    release_probability, stp_step,
};
use crate::config::{IzhikevichParams, LIFParams};
use crate::gpu_api::{
    CL_DEVICE_TYPE_CPU, CL_DEVICE_TYPE_GPU, CommandQueue, Context, Device, Kernel, Program,
    cl_device_id, cl_device_type,
};
use crate::neuron_kernels::{izh_transition, lif_transition};
use ndarray::Array1;
use opencl3::platform::get_platforms;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
#[cfg(feature = "cuda")]
use std::{fs, process::Command};

/// Which backend won the start-up latency probe on this host, remembered
/// so a restart builds and certifies only that one (the probe built and
/// gated both: 57 s on sm01). The key covers everything that can change the
/// answer: the driver version and GPU UUIDs, the device index, both kernel
/// sources and the binary's version. The cache only skips the losing
/// backend; the bit-exact gate always runs. `NM_GPU_PROBE_CACHE=0` turns it
/// off; files live in `$XDG_CACHE_HOME/aarnn` (or `~/.cache/aarnn`).
mod probe_cache {
    use std::hash::{Hash, Hasher};
    use std::path::PathBuf;

    fn dir() -> Option<PathBuf> {
        let off = std::env::var("NM_GPU_PROBE_CACHE")
            .map(|value| matches!(value.trim(), "0" | "false" | "no" | "off"))
            .unwrap_or(false);
        if off {
            return None;
        }
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .map(|base| base.join("aarnn"))
    }

    /// The CUDA kernel source, part of the cache key. It exists only in
    /// `cuda` builds; an `opencl`-only build hashes an empty string, and
    /// `cfg!(feature = "cuda")` in the key keeps the two builds apart.
    #[cfg(feature = "cuda")]
    fn cuda_source() -> &'static str {
        super::CUDA_PROGRAM_SOURCE
    }

    #[cfg(not(feature = "cuda"))]
    fn cuda_source() -> &'static str {
        ""
    }

    /// `None` without an NVIDIA driver: nothing identifies the hardware.
    fn path(index: usize) -> Option<PathBuf> {
        let (driver, uuids) = nm_gpu::driver_identity(&nm_gpu::Host::from_env())?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            driver,
            uuids,
            index,
            super::PROGRAM_SOURCE,
            cuda_source(),
            cfg!(feature = "cuda"),
            env!("CARGO_PKG_VERSION"),
        )
            .hash(&mut hasher);
        Some(dir()?.join(format!("gpu-probe-{:016x}.json", hasher.finish())))
    }

    /// The remembered winner: `"cuda"` or `"opencl"`.
    pub(super) fn winner(index: usize) -> Option<String> {
        let bytes = std::fs::read(path(index)?).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let winner = value.get("winner")?.as_str()?;
        matches!(winner, "cuda" | "opencl").then(|| winner.to_string())
    }

    pub(super) fn remember(index: usize, winner: &str, opencl_ms: f64, cuda_ms: f64) {
        let Some(path) = path(index) else {
            return;
        };
        let body = serde_json::json!({
            "winner": winner,
            "opencl_ms": opencl_ms,
            "cuda_ms": cuda_ms,
        });
        let written = path
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|()| {
                let tmp = path.with_extension(format!("tmp{}", std::process::id()));
                std::fs::write(&tmp, body.to_string())?;
                std::fs::rename(&tmp, &path)
            });
        if let Err(error) = written {
            nm_log!("[compute.probe_cache] write_failed=1 path={path:?} detail={error}");
        }
    }
}

/// The process-wide manager (`None`: the CPU path) and its generation,
/// which changes whenever the manager is replaced or given back (see
/// [`crate::gpu_lease`]).
struct GlobalManager {
    current: Mutex<Option<Arc<OpenCLManager>>>,
    generation: AtomicU64,
}

static GLOBAL_CL_MANAGER: OnceLock<GlobalManager> = OnceLock::new();
#[cfg(feature = "cuda")]
static CUDA_GPU_COUNT: OnceLock<usize> = OnceLock::new();
static CPU_REFERENCE_FALLBACK_COUNT: AtomicU64 = AtomicU64::new(0);

/// Device stages that fell back to the CPU so far (counted unless logging
/// is silenced).
pub fn compute_cpu_fallback_count() -> u64 {
    CPU_REFERENCE_FALLBACK_COUNT.load(Ordering::Relaxed)
}

pub fn log_compute_cpu_fallback(stage: &'static str, reason: &'static str) {
    if crate::obs::is_silent() {
        return;
    }
    let count = CPU_REFERENCE_FALLBACK_COUNT
        .fetch_add(1, Ordering::Relaxed)
        .saturating_add(1);
    // NM_COMPUTE_FALLBACK_LOG_ALL=1 logs every transition, so a per-stage
    // tally shows which device stages never run (read once per process).
    static LOG_ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let log_all =
        *LOG_ALL.get_or_init(|| parse_env_bool("NM_COMPUTE_FALLBACK_LOG_ALL") == Some(true));
    if count <= 8 || count.is_power_of_two() || log_all {
        nm_err!(
            "[warn][compute.backend] transition=CPU_reference_fallback stage={stage} reason={reason} transition_count={count}"
        );
    }
}

pub use crate::gpu_api::{
    Buffer, CL_INVALID_VALUE, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE, CL_TRUE, ClError, ExecuteKernel,
    Result as ClResult,
};

/// Sets the NMDA gate arguments of the `syn_filter` kernels in the order the
/// kernel sources declare them (after `vmem`).
pub trait SetNmdaGateArgs<'a>: Sized {
    /// # Safety
    /// As [`ExecuteKernel::set_arg`]: the kernel must declare these
    /// arguments at this position.
    unsafe fn set_nmda_gate_args(self, gate: &'a NmdaGateDeviceArgs) -> Self;
}

impl<'a> SetNmdaGateArgs<'a> for ExecuteKernel<'a> {
    unsafe fn set_nmda_gate_args(self, gate: &'a NmdaGateDeviceArgs) -> Self {
        unsafe {
            self.set_arg(&gate.model)
                .set_arg(&gate.sensitivity)
                .set_arg(&gate.mg_over_kd)
                .set_arg(&gate.slope_per_mv)
                .set_arg(&gate.e_rev_mv)
                .set_arg(&gate.peak_drive_mv)
                .set_arg(&gate.v_rest_mv)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenCLExecutionTarget {
    Gpu,
    Cpu,
}

impl OpenCLExecutionTarget {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }
}

/// The current process-wide manager, `None` for the CPU path. It may be
/// given back and acquired again while the process runs; runners follow it
/// at step boundaries through [`global_cl_generation`].
pub fn get_global_cl_manager() -> Option<Arc<OpenCLManager>> {
    global_manager()
        .current
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Changes whenever the global manager is replaced or given back.
pub fn global_cl_generation() -> u64 {
    global_manager().generation.load(Ordering::Acquire)
}

/// Replace the global manager (`None`: give the device back) and bump the
/// generation.
pub(crate) fn replace_global_cl_manager(manager: Option<Arc<OpenCLManager>>) {
    let global = global_manager();
    let previous = std::mem::replace(
        &mut *global
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        manager,
    );
    global.generation.fetch_add(1, Ordering::AcqRel);
    // Dropped outside the lock: the last reference tears down the device
    // context, which can take a while and must not block readers.
    drop(previous);
}

/// The global manager if the accelerator was started, without starting it
/// (no probe, no GPU lease).
pub fn started_global_cl_manager() -> Option<Arc<OpenCLManager>> {
    GLOBAL_CL_MANAGER
        .get()?
        .current
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The generation if the accelerator was started, without starting it.
pub fn started_global_cl_generation() -> Option<u64> {
    GLOBAL_CL_MANAGER
        .get()
        .map(|global| global.generation.load(Ordering::Acquire))
}

/// Drop `value` on a short-lived thread when this is its last reference:
/// tearing a device context down takes a while and must not stall a
/// simulation step. Otherwise (or if no thread can be started) it is
/// dropped here.
pub(crate) fn retire<T: Send + Sync + 'static>(value: Option<Arc<T>>) {
    let Some(value) = value else {
        return;
    };
    if Arc::strong_count(&value) > 1 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("aarnn-gpu-teardown".into())
        .spawn(move || drop(value));
}

#[cfg(test)]
thread_local! {
    /// Calls on this thread that start the accelerator if it is not yet
    /// started (the probe, and the GPU lease where nm-gpu arbitrates).
    pub(crate) static GLOBAL_START_REQUESTS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

fn global_manager() -> &'static GlobalManager {
    #[cfg(test)]
    GLOBAL_START_REQUESTS.with(|requests| requests.set(requests.get() + 1));
    GLOBAL_CL_MANAGER.get_or_init(|| started_manager(initial_global_manager))
}

fn started_manager(initial: fn() -> Option<Arc<OpenCLManager>>) -> GlobalManager {
    GlobalManager {
        current: Mutex::new(initial()),
        generation: AtomicU64::new(0),
    }
}

/// Set once a background start of the accelerator was asked for.
static BACKGROUND_START: AtomicBool = AtomicBool::new(false);

/// The generation if the accelerator has started. Otherwise starts it on a
/// background thread (once per process) and returns `None`: the probe, the
/// kernel gate and the nm-gpu lease take up to a minute, and no simulation
/// step (nor another network, waiting on the same start) may wait for
/// them. Until the start has finished, callers step on the CPU.
pub fn global_cl_generation_starting_in_background() -> Option<u64> {
    #[cfg(test)]
    GLOBAL_START_REQUESTS.with(|requests| requests.set(requests.get() + 1));
    generation_or_background_start(
        &GLOBAL_CL_MANAGER,
        &BACKGROUND_START,
        initial_global_manager,
    )
}

fn generation_or_background_start(
    global: &'static OnceLock<GlobalManager>,
    requested: &'static AtomicBool,
    initial: fn() -> Option<Arc<OpenCLManager>>,
) -> Option<u64> {
    if let Some(started) = global.get() {
        return Some(started.generation.load(Ordering::Acquire));
    }
    if !requested.swap(true, Ordering::AcqRel) {
        let spawned = std::thread::Builder::new()
            .name("aarnn-gpu-start".into())
            .spawn(move || {
                global.get_or_init(|| started_manager(initial));
            });
        if let Err(error) = spawned {
            // Asked again at the next step.
            requested.store(false, Ordering::Release);
            nm_log!(
                "[compute.backend] transition=CPU_reference reason=start_thread_failed detail={error}"
            );
        }
    }
    None
}

/// The device index the user asked for (`NM_UI_CL_DEVICE_INDEX` or
/// `NM_CL_DEVICE_INDEX`).
fn requested_device_index() -> Option<usize> {
    parse_env_usize("NM_UI_CL_DEVICE_INDEX").or_else(|| parse_env_usize("NM_CL_DEVICE_INDEX"))
}

fn is_gpu_manager(manager: &OpenCLManager) -> bool {
    manager.is_cuda_backend() || manager.execution_target() == OpenCLExecutionTarget::Gpu
}

/// The first manager. On a host with an NVIDIA GPU the GPU is used only
/// when nm-gpu finds it spare (see [`crate::gpu_lease`]).
fn initial_global_manager() -> Option<Arc<OpenCLManager>> {
    if accelerated_compute_disabled() {
        let source = if parse_env_bool("NM_DISABLE_OPENCL").unwrap_or(false) {
            "NM_DISABLE_OPENCL"
        } else {
            "test default"
        };
        nm_log!(
            "[compute.backend] transition=CPU_reference reason=accelerated_compute_disabled source={source}"
        );
        return None;
    }
    match crate::gpu_lease::initial() {
        crate::gpu_lease::Initial::Unarbitrated => {
            build_global_manager(requested_device_index().unwrap_or(0))
                .filter(|manager| worth_keeping(manager, false))
        }
        crate::gpu_lease::Initial::Leased(lease) => {
            let index = requested_device_index().unwrap_or(lease.index as usize);
            match build_global_manager(index).filter(|manager| worth_keeping(manager, true)) {
                Some(on_gpu) => crate::gpu_lease::start(Some((lease, on_gpu)), build_leased),
                // The GPU failed: the lease is for nothing, and trying again
                // later would fail the same way.
                None => {
                    crate::gpu_lease::give_back_now("no usable manager on the leased GPU");
                    None
                }
            }
        }
        crate::gpu_lease::Initial::NotSpare => crate::gpu_lease::start(None, build_leased),
        crate::gpu_lease::Initial::CpuOnly => None,
    }
}

/// Whether a manager is worth its device context. On a leased GPU only a
/// GPU manager that serves the whole [`CORE_PIPELINE`] is: the per-call
/// kernels alone do not justify holding VRAM Gail could use. Elsewhere a
/// manager that certifies nothing but the exp port (which only the core
/// pipeline's filter calls) is dropped as well.
fn worth_keeping(manager: &OpenCLManager, leased: bool) -> bool {
    let keep = worth_keeping_kernels(manager.certified_kernels(), is_gpu_manager(manager), leased);
    if !keep {
        nm_log!(
            "[compute.backend] transition=CPU_reference reason=device_not_worth_its_context leased={} certified={:?} action=release_context",
            u8::from(leased),
            manager.certified_kernels()
        );
    }
    keep
}

fn worth_keeping_kernels(certified: KernelSet, on_gpu: bool, leased: bool) -> bool {
    if leased {
        on_gpu && certified.contains_all(&CORE_PIPELINE)
    } else {
        let mut beyond_exp = certified;
        beyond_exp.remove(GpuKernel::Exp);
        !beyond_exp.is_empty()
    }
}

/// A manager on the leased GPU `device`, or `None` (also when only a CPU
/// device would pass, or the device does not serve the core pipeline).
fn build_leased(device: u32) -> Option<Arc<OpenCLManager>> {
    build_global_manager(requested_device_index().unwrap_or(device as usize))
        .filter(|manager| worth_keeping(manager, true))
}

fn build_global_manager(index: usize) -> Option<Arc<OpenCLManager>> {
    let init_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        OpenCLManager::new_with_preferred_device_index(index)
    }));
    match init_result {
        Ok(Ok(manager)) => {
            let device_name = manager
                .device
                .name()
                .unwrap_or_else(|_| "<unknown>".to_string());
            let device_vendor = manager
                .device
                .vendor()
                .unwrap_or_else(|_| "<unknown vendor>".to_string());
            let namespace = if manager.is_cuda_backend() {
                "compute.cuda"
            } else {
                "compute.opencl"
            };
            nm_log!(
                "[{namespace}] backend_initialized=1 execution_target={} device={device_name:?} vendor={device_vendor:?}",
                manager.execution_target().label(),
            );
            Some(Arc::new(manager))
        }
        Ok(Err(e)) => {
            nm_err!(
                "[compute.backend] transition=CPU_reference reason=accelerator_initialization_failed detail={e}"
            );
            None
        }
        Err(payload) => {
            nm_err!(
                "[compute.backend] transition=CPU_reference reason=accelerator_initialization_panicked detail={}",
                panic_payload_to_string(payload)
            );
            None
        }
    }
}

fn parse_env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
}

fn parse_env_bool(name: &str) -> Option<bool> {
    std::env::var(name)
        .ok()
        .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        })
}

fn accelerated_compute_disabled() -> bool {
    if parse_env_bool("NM_DISABLE_OPENCL").unwrap_or(false) {
        return true;
    }

    cfg!(test) && !parse_env_bool("NM_ENABLE_OPENCL_IN_TESTS").unwrap_or(false)
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn opencl_device_ids_by_type(
    device_type: cl_device_type,
    label: &str,
) -> anyhow::Result<Vec<cl_device_id>> {
    let platforms = get_platforms().map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?;
    if platforms.is_empty() {
        return Err(anyhow::anyhow!("No OpenCL platforms found"));
    }

    let mut devices = Vec::new();
    let mut errors = Vec::new();
    for platform in &platforms {
        match platform.get_devices(device_type) {
            Ok(mut ids) => devices.append(&mut ids),
            Err(e) => errors.push(format!("{}", e)),
        }
    }

    if devices.is_empty() {
        if errors.is_empty() {
            return Err(anyhow::anyhow!("No OpenCL {} devices found", label));
        }
        return Err(anyhow::anyhow!(
            "No OpenCL {} devices found (platform query errors: {})",
            label,
            errors.join(" | ")
        ));
    }
    Ok(devices)
}

fn gpu_device_ids() -> anyhow::Result<Vec<cl_device_id>> {
    opencl_device_ids_by_type(CL_DEVICE_TYPE_GPU, "GPU")
}

fn cpu_device_ids() -> anyhow::Result<Vec<cl_device_id>> {
    opencl_device_ids_by_type(CL_DEVICE_TYPE_CPU, "CPU")
}

#[cfg(feature = "cuda")]
fn probe_nvidia_cuda_gpu_count() -> usize {
    let query_count = |args: &[&str], starts_with_gpu_prefix: bool| -> Option<usize> {
        let output = Command::new("nvidia-smi").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let count = stdout
            .lines()
            .map(str::trim)
            .filter(|line| {
                !line.is_empty()
                    && (!starts_with_gpu_prefix
                        || line.starts_with("GPU ")
                        || line.starts_with("GPU"))
            })
            .count();
        if count > 0 { Some(count) } else { None }
    };

    if let Some(count) = query_count(&["--query-gpu=name", "--format=csv,noheader"], false) {
        return count;
    }
    if let Some(count) = query_count(&["-L"], true) {
        return count;
    }

    fs::read_dir("/proc/driver/nvidia/gpus")
        .ok()
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

#[cfg(feature = "cuda")]
fn nvidia_cuda_gpu_count() -> usize {
    *CUDA_GPU_COUNT.get_or_init(|| {
        let count = probe_nvidia_cuda_gpu_count();
        nm_log!(
            "[compute.cuda] gpu_count_probe=completed gpu_count={count} cache=process_lifetime_once"
        );
        count
    })
}

fn select_device_id(
    devices: &[cl_device_id],
    preferred_index: usize,
    target: OpenCLExecutionTarget,
) -> anyhow::Result<cl_device_id> {
    if devices.is_empty() {
        return Err(anyhow::anyhow!(
            "No OpenCL {} devices available",
            target.label()
        ));
    }
    if let Some(device_id) = devices.get(preferred_index) {
        return Ok(*device_id);
    }
    nm_log!(
        "[warn] Requested OpenCL {} device index {} is out of range ({} devices); using index 0.",
        target.label(),
        preferred_index,
        devices.len()
    );
    Ok(devices[0])
}

pub fn gpu_device_ids_for_indices(indices: Option<&[usize]>) -> anyhow::Result<Vec<cl_device_id>> {
    if accelerated_compute_disabled() {
        return Err(anyhow::anyhow!(
            "accelerated compute backend disabled by configuration"
        ));
    }
    let devices = gpu_device_ids()?;
    if let Some(indices) = indices {
        let mut selected = Vec::new();
        for &idx in indices {
            if let Some(id) = devices.get(idx) {
                selected.push(*id);
            }
        }
        if selected.is_empty() {
            return Err(anyhow::anyhow!(
                "No matching GPU devices for requested indices"
            ));
        }
        return Ok(selected);
    }
    Ok(devices)
}

pub struct CLBuffers {
    pub v: Buffer<f64>,
    pub u: Option<Buffer<f64>>,
    pub refr: Option<Buffer<i32>>,
    /// AARNN adaptive-threshold offset.  It is allocated for every population
    /// so changing models does not require a device-buffer layout transition.
    pub threshold_offset: Buffer<f64>,
    pub i_total: Buffer<f64>,
    pub spk: Buffer<i8>,
    /// The presynaptic spikes of the dense sums that read this population,
    /// uploaded from host state before each sum: `spk` holds this step's
    /// spikes only if the population stepped on the device (and nothing
    /// before it first does), and the reference reads the step-start
    /// spikes for some sums and this step's for others.
    pub pre_spk: Buffer<i8>,
    pub x_trace: Buffer<f64>,
    pub size: usize,
}

impl CLBuffers {
    pub fn create(context: &Context, size: usize, has_u: bool, has_refr: bool) -> ClResult<Self> {
        let f64_size = size * std::mem::size_of::<f64>();
        let i32_size = size * std::mem::size_of::<i32>();
        let i8_size = size * std::mem::size_of::<i8>();

        let v = unsafe { Buffer::create(context, CL_MEM_READ_WRITE, f64_size, ptr::null_mut())? };
        let u = if has_u {
            Some(unsafe { Buffer::create(context, CL_MEM_READ_WRITE, f64_size, ptr::null_mut())? })
        } else {
            None
        };
        let refr = if has_refr {
            Some(unsafe { Buffer::create(context, CL_MEM_READ_WRITE, i32_size, ptr::null_mut())? })
        } else {
            None
        };
        let threshold_offset =
            unsafe { Buffer::create(context, CL_MEM_READ_WRITE, f64_size, ptr::null_mut())? };
        let i_total =
            unsafe { Buffer::create(context, CL_MEM_READ_WRITE, f64_size, ptr::null_mut())? };
        let spk = unsafe { Buffer::create(context, CL_MEM_READ_WRITE, i8_size, ptr::null_mut())? };
        let pre_spk =
            unsafe { Buffer::create(context, CL_MEM_READ_ONLY, i8_size, ptr::null_mut())? };
        let x_trace =
            unsafe { Buffer::create(context, CL_MEM_READ_WRITE, f64_size, ptr::null_mut())? };

        Ok(Self {
            v,
            u,
            refr,
            threshold_offset,
            i_total,
            spk,
            pre_spk,
            x_trace,
            size,
        })
    }

    /// Uploads `spikes` (one per cell) into `pre_spk`.
    pub fn write_pre_spikes(&mut self, queue: &CommandQueue, spikes: &[i8]) -> ClResult<()> {
        unsafe { queue.enqueue_write_buffer(&mut self.pre_spk, CL_TRUE, 0, spikes, &[]) }
    }
}

#[allow(dead_code)]
pub struct CLSparseBuffers {
    pub row_ptr: Buffer<i32>,
    pub col_indices: Buffer<i32>,
    pub weights: Buffer<f64>,
    pub delays: Option<Buffer<i32>>,
    /// Per-synapse admission mask for the current logical step.  The mask is
    /// populated from the certified deterministic release stream immediately
    /// before an AARNN sparse transaction.  It is deliberately separate from
    /// `weights`: STP remains a per-presynaptic state transition and release
    /// probability is a per-synapse event decision.
    pub release_mask: Buffer<i8>,
    /// Host-side mapping used to project the global morphology synapse IDs
    /// onto the CSR order without making topology state device-owned.
    pub synapse_ids: Vec<usize>,
    pub n_syn: usize,
    pub n_post: usize,
}

impl CLSparseBuffers {
    #[allow(dead_code)]
    pub fn create(
        context: &Context,
        n_syn: usize,
        n_post: usize,
        has_delays: bool,
    ) -> ClResult<Self> {
        let row_ptr = unsafe {
            Buffer::create(
                context,
                CL_MEM_READ_ONLY,
                (n_post + 1) * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )?
        };
        let col_indices = unsafe {
            Buffer::create(
                context,
                CL_MEM_READ_ONLY,
                n_syn * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )?
        };
        let weights = unsafe {
            Buffer::create(
                context,
                CL_MEM_READ_WRITE,
                n_syn * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )?
        };
        let delays = if has_delays {
            Some(unsafe {
                Buffer::create(
                    context,
                    CL_MEM_READ_ONLY,
                    n_syn * std::mem::size_of::<i32>(),
                    ptr::null_mut(),
                )?
            })
        } else {
            None
        };
        let release_mask = unsafe {
            Buffer::create(
                context,
                CL_MEM_READ_ONLY,
                n_syn * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )?
        };
        Ok(Self {
            row_ptr,
            col_indices,
            weights,
            delays,
            release_mask,
            synapse_ids: Vec::with_capacity(n_syn),
            n_syn,
            n_post,
        })
    }
}

/// A kernel (or family of kernels sharing one CPU reference) that the
/// bit-exact gate certifies on its own. A device serves a kernel only when
/// the gate found it bit-identical with the CPU path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GpuKernel {
    Lif,
    Izhikevich,
    AarnnStep,
    /// Dense, sparse and delayed synaptic accumulation (sequential sums).
    SynAccumulate,
    SynFilter,
    StpUpdate,
    ReleaseDecision,
    Homeostasis,
    GrowthCandidates,
    Plasticity,
    /// The libm exp port the filter kernels call.
    Exp,
    /// CPU-only: the CPU rounds `retain` to f32, the kernel does not.
    Neuromodulation,
    /// CPU-only: the CPU sums in spatial-index order, the kernel does not.
    MorphoEnergy,
}

impl GpuKernel {
    pub const ALL: [GpuKernel; 13] = [
        GpuKernel::Lif,
        GpuKernel::Izhikevich,
        GpuKernel::AarnnStep,
        GpuKernel::SynAccumulate,
        GpuKernel::SynFilter,
        GpuKernel::StpUpdate,
        GpuKernel::ReleaseDecision,
        GpuKernel::Homeostasis,
        GpuKernel::GrowthCandidates,
        GpuKernel::Plasticity,
        GpuKernel::Exp,
        GpuKernel::Neuromodulation,
        GpuKernel::MorphoEnergy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            GpuKernel::Lif => "lif",
            GpuKernel::Izhikevich => "izhikevich",
            GpuKernel::AarnnStep => "aarnn_step",
            GpuKernel::SynAccumulate => "syn_accumulate",
            GpuKernel::SynFilter => "syn_filter",
            GpuKernel::StpUpdate => "stp_update",
            GpuKernel::ReleaseDecision => "release_decision",
            GpuKernel::Homeostasis => "homeostasis",
            GpuKernel::GrowthCandidates => "growth_candidates",
            GpuKernel::Plasticity => "plasticity",
            GpuKernel::Exp => "exp",
            GpuKernel::Neuromodulation => "neuromodulation",
            GpuKernel::MorphoEnergy => "morpho_energy",
        }
    }

    /// Kernels that never serve the simulation, whatever the gate finds:
    /// their CPU reference rounds or sums in an order the kernel cannot
    /// reproduce, so they stay on the CPU. ([`GateReport::certified`]
    /// never certifies them; the tests use this list.)
    #[cfg(test)]
    pub fn cpu_only(self) -> bool {
        matches!(self, GpuKernel::Neuromodulation | GpuKernel::MorphoEnergy)
    }

    fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// A set of [`GpuKernel`]s.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct KernelSet(u32);

impl KernelSet {
    pub fn insert(&mut self, kernel: GpuKernel) {
        self.0 |= kernel.bit();
    }

    pub fn remove(&mut self, kernel: GpuKernel) {
        self.0 &= !kernel.bit();
    }

    pub fn contains(self, kernel: GpuKernel) -> bool {
        self.0 & kernel.bit() != 0
    }

    pub fn contains_all(self, kernels: &[GpuKernel]) -> bool {
        kernels.iter().all(|&kernel| self.contains(kernel))
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn labels(self) -> Vec<&'static str> {
        GpuKernel::ALL
            .iter()
            .filter(|&&kernel| self.contains(kernel))
            .map(|kernel| kernel.label())
            .collect()
    }
}

impl std::fmt::Debug for KernelSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.labels()).finish()
    }
}

/// Kernels that hand state to each other in device memory within a step:
/// accumulation feeds the filter and the neuron transition through device
/// buffers, STP release factors and the plasticity weight buffers stay
/// resident between launches. Mixing device and CPU members would read
/// stale or missing state, so the runner uses them only as a unit
/// (`Runner::cl` is set only when the device certifies all of them). The
/// other kernels copy their inputs and outputs per call and are checked one
/// by one at their call sites.
pub const CORE_PIPELINE: [GpuKernel; 7] = [
    GpuKernel::Lif,
    GpuKernel::Izhikevich,
    GpuKernel::AarnnStep,
    GpuKernel::SynAccumulate,
    GpuKernel::SynFilter,
    GpuKernel::StpUpdate,
    GpuKernel::Plasticity,
];

/// `manager` when it certifies the whole [`CORE_PIPELINE`], else `None`.
pub fn core_pipeline(manager: Option<Arc<OpenCLManager>>) -> Option<Arc<OpenCLManager>> {
    manager.filter(|m| m.certifies(&CORE_PIPELINE))
}

/// Whether a cell may grow: saturated and out of its cooldown (the rule of
/// the `growth_candidates` kernel; a NaN rate or time is never eligible).
fn growth_candidate_reference(
    firing_rate: f64,
    since_growth: f64,
    saturation: f64,
    cooldown: f64,
) -> i8 {
    i8::from(firing_rate >= saturation && since_growth >= cooldown)
}

/// Device and CPU results agree: the same bits, or both NaN (payloads are
/// not reproducible), or both zero (the sign of a zero is not reproducible
/// even on the CPU: Rust's f64::max/min of +0 and -0 differ between
/// optimised and debug builds of the same code).
fn bits_match(actual: f64, expected: f64) -> bool {
    actual.to_bits() == expected.to_bits()
        || (actual.is_nan() && expected.is_nan())
        || (actual == 0.0 && expected == 0.0)
}

/// LIF parameter sets the gate runs (decay, parameters): refractory on and
/// off, thresholds above and below reset, the decay extremes and decays
/// derived from τ_m and dt the way the runner derives them.
fn lif_gate_cases() -> Vec<(f64, LIFParams)> {
    let base = LIFParams::default();
    let derived = |tau_m: f64, dt: f64, refractory: usize| {
        let params = LIFParams {
            tau_m,
            dt,
            refractory,
            ..base
        };
        (libm::exp(-dt / tau_m), params)
    };
    vec![
        (0.95, base),
        (
            0.95,
            LIFParams {
                refractory: 0,
                ..base
            },
        ),
        (
            0.95,
            LIFParams {
                refractory: 7,
                ..base
            },
        ),
        (
            0.9,
            LIFParams {
                v_th: -0.5,
                v_reset: -2.0,
                ..base
            },
        ),
        (
            0.8,
            LIFParams {
                v_reset: base.v_th + 1.0,
                refractory: 1,
                ..base
            },
        ),
        derived(3.0, 0.25, 2),
        derived(200.0, 1.0, 1),
        derived(20.0, 1.0, 5),
        (0.0, base),
        (
            1.0,
            LIFParams {
                refractory: 0,
                ..base
            },
        ),
    ]
}

/// One AARNN transition parameter set for the gate.
#[derive(Clone, Copy, Debug)]
struct AarnnGateCase {
    params: IzhikevichParams,
    increment: f64,
    min: f64,
    max: f64,
    adaptive: bool,
    refractory: bool,
    refractory_steps: i32,
}

/// AARNN parameter sets the gate runs: every adaptive-threshold ×
/// refractory branch combination, for several presets, time steps,
/// refractory periods and threshold bounds.
fn aarnn_gate_cases() -> Vec<AarnnGateCase> {
    let mut cases = Vec::new();
    for preset in ["RS", "FS", "IB", "CH", "LTS"] {
        for dt in [1.0, 0.25] {
            let params = IzhikevichParams::from_preset(preset, dt);
            for adaptive in [false, true] {
                for refractory in [false, true] {
                    for refractory_steps in [0, 3] {
                        for (increment, min, max) in [(2.0, 0.0, 10.0), (0.5, -1.0, 3.0)] {
                            cases.push(AarnnGateCase {
                                params,
                                increment,
                                min,
                                max,
                                adaptive,
                                refractory,
                                refractory_steps,
                            });
                        }
                    }
                }
            }
        }
    }
    cases
}

/// STP parameter sets the gate runs: baseline utilisation from 0 to 1,
/// decays derived from τ_rec/τ_facil and dt the way
/// `precalculate_decays` derives them, and the decay extremes.
fn stp_gate_cases() -> Vec<ShortTermPlasticityParams> {
    let derived = |u: f64, dt: f64, tau_rec: f64, tau_facil: f64| ShortTermPlasticityParams {
        baseline_utilization: u,
        recovery_decay: libm::exp(-(dt / tau_rec)),
        facilitation_decay: libm::exp(-(dt / tau_facil)),
    };
    let fixed = |u: f64, recovery_decay: f64, facilitation_decay: f64| ShortTermPlasticityParams {
        baseline_utilization: u,
        recovery_decay,
        facilitation_decay,
    };
    vec![
        fixed(0.2, 0.9, 0.9),
        derived(0.2, 1.0, 800.0, 50.0),
        derived(0.5, 0.25, 100.0, 1_000.0),
        derived(0.05, 1.0, 20.0, 5.0),
        derived(0.9, 0.1, 300.0, 300.0),
        fixed(0.0, 0.5, 0.5),
        fixed(1.0, 0.99, 0.1),
        fixed(0.3, 0.0, 0.0),
        fixed(0.3, 1.0, 1.0),
    ]
}

/// Neuromodulator excitability gains the syn_filter gate runs: off,
/// attenuated, a value with no exact binary form, unity, boosted and
/// strongly boosted. A gain other than 1 exercises the order of the two
/// gain multiplications.
const SYN_FILTER_GATE_GAINS: [f64; 7] = [0.0, 0.25, 1.0 / 3.0, 0.83, 1.0, 1.7, 3.0];

/// Synaptic-filter cases the gate runs: both NMDA gate forms (the legacy
/// one gated and ungated) × every gain
/// in [`SYN_FILTER_GATE_GAINS`] × two drive parameter sets (one with
/// decays derived from time constants, NMDA ratio at its extremes).
fn syn_filter_gate_cases() -> Vec<(NmdaGate, SynapticDriveParams)> {
    let drives = [
        SynapticDriveParams {
            nmda_ratio: 0.25,
            synaptic_gain: 1.2,
            decay_ampa: 0.9,
            decay_nmda: 0.8,
            decay_gaba: 0.7,
            neuromod_excitability_gain: 1.0,
        },
        SynapticDriveParams {
            nmda_ratio: 1.0,
            synaptic_gain: 0.35,
            decay_ampa: libm::exp(-(1.0 / 5.0)),
            decay_nmda: libm::exp(-(1.0 / 100.0)),
            decay_gaba: libm::exp(-(1.0 / 10.0)),
            neuromod_excitability_gain: 1.0,
        },
        SynapticDriveParams {
            nmda_ratio: 0.0,
            synaptic_gain: 2.5,
            decay_ampa: 0.0,
            decay_nmda: 1.0,
            decay_gaba: 0.5,
            neuromod_excitability_gain: 1.0,
        },
    ];
    let mut cases = Vec::new();
    for gate in [
        NmdaGate::legacy(0.0),
        NmdaGate::legacy(0.05),
        NmdaGate::default(),
    ] {
        for drive in drives {
            for neuromod_excitability_gain in SYN_FILTER_GATE_GAINS {
                cases.push((
                    gate,
                    SynapticDriveParams {
                        neuromod_excitability_gain,
                        ..drive
                    },
                ));
            }
        }
    }
    cases
}

/// Release-decision cases the gate runs (base, heterogeneity, time step):
/// the hand-picked edge cases, then a grid of bases (including the
/// neuromodulated products the runner hands the kernel) × spreads × times.
fn release_gate_cases() -> Vec<(f32, f32, u64)> {
    let mut cases = vec![
        (0.61f32, 0.17f32, 37u64),
        (0.0, 1.0, 1),
        (1.0, 0.5, u64::from(u32::MAX) + 7),
        (0.3, f32::NAN, 99),
        (f32::NAN, 0.2, 5),
        (0.5, 0.0, 12_345),
        (1.5, -0.5, 77),
        (f32::INFINITY, 0.3, 4),
        (-0.25, 0.3, 8),
        (f32::MIN_POSITIVE, 0.1, 9),
    ];
    let bases = [
        0.05f32,
        0.1,
        0.25,
        0.35 * 1.3,
        0.35 * 0.7,
        0.5 * 1.7,
        0.6,
        0.75,
        0.9,
        0.99,
    ];
    for (b, base) in bases.into_iter().enumerate() {
        for (h, heterogeneity) in [0.0f32, 0.05, 0.3, 1.0].into_iter().enumerate() {
            for time_step in [0u64, 1 + 31 * b as u64 + h as u64, 1 << 40] {
                cases.push((base, heterogeneity, time_step));
            }
        }
    }
    cases
}

/// A gate vector as a fixed-size array.
fn gate_array<const N: usize>(values: Vec<f64>) -> [f64; N] {
    values.try_into().expect("gate vector length")
}

/// What the gate found, kernel by kernel.
#[derive(Default)]
struct GateReport {
    /// Kernels whose check ran to the end (passed or failed).
    ran: KernelSet,
    failed: KernelSet,
    reasons: Vec<String>,
}

impl GateReport {
    fn ran(&mut self, kernel: GpuKernel) {
        self.ran.insert(kernel);
    }

    /// Deny by default: a kernel is certified only when its check ran and
    /// passed. The match is exhaustive, so a new [`GpuKernel`] cannot be
    /// certified before someone decides how the gate checks it.
    fn certified(&self) -> KernelSet {
        let mut certified = KernelSet::default();
        for kernel in GpuKernel::ALL {
            let checked = match kernel {
                GpuKernel::Neuromodulation | GpuKernel::MorphoEnergy => false,
                GpuKernel::Lif
                | GpuKernel::Izhikevich
                | GpuKernel::AarnnStep
                | GpuKernel::SynAccumulate
                | GpuKernel::SynFilter
                | GpuKernel::StpUpdate
                | GpuKernel::ReleaseDecision
                | GpuKernel::Homeostasis
                | GpuKernel::GrowthCandidates
                | GpuKernel::Plasticity
                | GpuKernel::Exp => self.ran.contains(kernel),
            };
            if checked && !self.failed.contains(kernel) {
                certified.insert(kernel);
            }
        }
        certified
    }

    fn fail(&mut self, kernel: GpuKernel, why: impl Into<String>) {
        if !self.failed.contains(kernel) {
            self.reasons
                .push(format!("{}: {}", kernel.label(), why.into()));
        }
        self.failed.insert(kernel);
    }
}

/// Deterministic test vectors for the gate (splitmix64).
struct GateRng(u64);

impl GateRng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in [lo, hi).
    fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        let unit = (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        lo + (hi - lo) * unit
    }

    /// Mostly uniform in [lo, hi), one value in 16 an IEEE edge case.
    fn value(&mut self, lo: f64, hi: f64) -> f64 {
        if self.next_u64().is_multiple_of(16) {
            GATE_EDGES[(self.next_u64() % GATE_EDGES.len() as u64) as usize]
        } else {
            self.uniform(lo, hi)
        }
    }

    /// `n` values: `fixed` first (hand-picked cases), then [`Self::value`].
    fn vector(&mut self, n: usize, fixed: &[f64], lo: f64, hi: f64) -> Vec<f64> {
        let mut out: Vec<f64> = fixed.iter().copied().take(n).collect();
        while out.len() < n {
            out.push(self.value(lo, hi));
        }
        out
    }
}

const GATE_EDGES: [f64; 11] = [
    0.0,
    -0.0,
    f64::MIN_POSITIVE,
    -f64::MIN_POSITIVE,
    5.0e-324,
    -5.0e-324,
    f64::MAX,
    -f64::MAX,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];

#[allow(dead_code)]
pub struct OpenCLManager {
    pub device: Device,
    pub execution_target: OpenCLExecutionTarget,
    is_cuda_backend: bool,
    pub context: Context,
    pub queue: CommandQueue,
    pub program: Program,
    // Kernels
    pub kernel_lif_step: Mutex<Kernel>,
    pub kernel_izh_step: Mutex<Kernel>,
    pub kernel_aarnn_step: Mutex<Kernel>,
    pub kernel_syn_acc: Mutex<Kernel>,
    pub kernel_syn_acc_stp: Mutex<Kernel>,
    pub kernel_syn_acc_sparse: Mutex<Kernel>,
    pub kernel_syn_acc_sparse_stp: Mutex<Kernel>,
    pub kernel_syn_acc_sparse_delay: Mutex<Kernel>,
    pub kernel_syn_acc_sparse_delay_stp: Mutex<Kernel>,
    pub kernel_syn_acc_sparse_delay_release: Mutex<Kernel>,
    pub kernel_syn_acc_sparse_delay_release_stp: Mutex<Kernel>,
    pub kernel_syn_filter: Mutex<Kernel>,
    pub kernel_stp_update: Mutex<Kernel>,
    pub kernel_release_decision: Mutex<Kernel>,
    pub kernel_homeostasis_decay: Mutex<Kernel>,
    pub kernel_homeostasis_spikes: Mutex<Kernel>,
    pub kernel_neuromodulation: Mutex<Kernel>,
    pub kernel_growth_candidates: Mutex<Kernel>,
    pub kernel_plasticity_update: Mutex<Kernel>,
    pub kernel_morpho_energy: Mutex<Kernel>,
    kernel_exp_probe: Mutex<Kernel>,
    /// Kernels the bit-exact gate certified on this device.
    certified: KernelSet,
}

const PROGRAM_SOURCE: &str = r#"
// Bit-exact with the CPU: no fused multiply-add. Every a * b + c rounds twice,
// as Rust computes it.
#pragma OPENCL FP_CONTRACT OFF

// Rust's f64::clamp: x < lo gives lo, x > hi gives hi, anything else
// (including NaN) is x unchanged. OpenCL fmin/fmax would replace NaN.
inline double clamp_rs(double x, double lo, double hi) {
    return x < lo ? lo : (x > hi ? hi : x);
}

inline float clamp_rs_f(float x, float lo, float hi) {
    return x < lo ? lo : (x > hi ? hi : x);
}

// x * 2^n, the libm crate's scalbn (generic/scalbn.rs) step for step.
inline double aarnn_scalbn(double x, int n) {
    if (n > 1023) {
        x *= as_double(0x7fe0000000000000UL);
        n -= 1023;
        if (n > 1023) {
            x *= as_double(0x7fe0000000000000UL);
            n -= 1023;
            if (n > 1023) n = 1023;
        }
    } else if (n < -1022) {
        // 2^-1022 * 2^53: keeps the final multiply out of double rounding.
        x *= as_double(0x0360000000000000UL);
        n += 969;
        if (n < -1022) {
            x *= as_double(0x0360000000000000UL);
            n += 969;
            if (n < -1022) n = -1022;
        }
    }
    return x * as_double(((ulong)(0x3ff + n)) << 52);
}

// e^x exactly as the libm crate computes it (math/exp.rs, FreeBSD e_exp.c).
// The CPU reference calls libm::exp, so device and host results are
// bit-identical; device exp() differs in the last bit for some inputs.
inline double aarnn_exp(double x) {
    const double ln2hi = as_double(0x3fe62e42fee00000UL);
    const double ln2lo = as_double(0x3dea39ef35793c76UL);
    const double invln2 = as_double(0x3ff71547652b82feUL);
    const double p1 = as_double(0x3fc555555555553eUL);
    const double p2 = as_double(0xbf66c16c16bebd93UL);
    const double p3 = as_double(0x3f11566aaf25de2cUL);
    const double p4 = as_double(0xbebbbd41c5d26bf1UL);
    const double p5 = as_double(0x3e66376972bea4d0UL);
    uint hx = (uint)(as_ulong(x) >> 32);
    int sign = (int)(hx >> 31);
    hx &= 0x7fffffffU;
    if (hx >= 0x4086232bU) {
        if (isnan(x)) return x;
        if (x > as_double(0x40862e42fefa39efUL)) return x * as_double(0x7fe0000000000000UL);
        if (x < as_double(0xc0874910d52d3051UL)) return 0.0;
    }
    double hi;
    double lo;
    int k;
    if (hx > 0x3fd62e42U) {
        if (hx >= 0x3ff0a2b2U) {
            k = (int)(invln2 * x + (sign != 0 ? -0.5 : 0.5));
        } else {
            k = 1 - sign - sign;
        }
        hi = x - (double)k * ln2hi;
        lo = (double)k * ln2lo;
        x = hi - lo;
    } else if (hx > 0x3e300000U) {
        k = 0;
        hi = x;
        lo = 0.0;
    } else {
        return 1.0 + x;
    }
    double xx = x * x;
    double c = x - xx * (p1 + xx * (p2 + xx * (p3 + xx * (p4 + xx * p5))));
    double y = 1.0 + (x * c / (2.0 - c) - lo + hi);
    return k == 0 ? y : aarnn_scalbn(y, k);
}

// Certification probe for aarnn_exp (not dispatched by the simulation).
kernel void aarnn_exp_probe(global const double* x, global double* y, const int n) {
    size_t id = get_global_id(0);
    if (id >= (size_t)n) return;
    y[id] = aarnn_exp(x[id]);
}

// LIF neuron step kernel
kernel void lif_step(
    global double* v,
    global int* refr,
    global const double* i_total,
    const double decay_m,
    const double v_th,
    const double v_reset,
    const int refractory_steps,
    global char* spk
) {
    size_t id = get_global_id(0);
    double cur_v = v[id] * decay_m + i_total[id];
    
    // clamp v for stability
    if (cur_v < -5.0) cur_v = -5.0;
    if (cur_v > 5.0) cur_v = 5.0;

    bool active = refr[id] <= 0;
    bool fired = active && (cur_v >= v_th);

    if (fired) {
        v[id] = v_reset;
        refr[id] = refractory_steps;
        spk[id] = 1;
    } else {
        v[id] = cur_v;
        refr[id] = (refr[id] > 0) ? refr[id] - 1 : 0;
        spk[id] = 0;
    }
}

// Izhikevich neuron step kernel
kernel void izh_step(
    global double* v,
    global double* u,
    global const double* i_total,
    const double dt,
    const double recovery_time_constant_a,
    const double recovery_sensitivity_b,
    const double membrane_reset_potential_c,
    const double recovery_increment_d,
    const double v_th,
    global char* spk
) {
    size_t id = get_global_id(0);
    double rest_v = isfinite(membrane_reset_potential_c) ? membrane_reset_potential_c : -65.0;
    double rest_u = recovery_sensitivity_b * rest_v;
    double v_min = fmin(rest_v - 120.0, -150.0);
    double v_max = fmax(v_th + 80.0, 40.0);
    double u_min = fmin(rest_u - 400.0, -600.0);
    double u_max = fmax(rest_u + 400.0, 600.0);
    double nv = v[id];
    double nu = u[id];
    // Mirrors neuron_kernels::integrate exactly: a non-finite pre-state is
    // replaced by rest and advanced by one sub-step only, and an unstable
    // transition never fires.
    int unstable = 0;
    if (!isfinite(nv) || !isfinite(nu)) {
        nv = rest_v;
        nu = rest_u;
        unstable = 1;
    } else {
        nv = fmin(fmax(nv, v_min), v_max);
        nu = fmin(fmax(nu, u_min), u_max);
    }
    double current = isfinite(i_total[id]) ? i_total[id] : 0.0;
    int n = (dt > 0.0 && isfinite(dt)) ? (int)ceil(dt / 0.5) : 1;
    n = n < 1 ? 1 : (n > 64 ? 64 : n);
    double h = dt / (double)n;
    int crossed = 0;
    for (int k = 0; k < n; ++k) {
        double tv = nv + h * (0.04 * nv * nv + 5.0 * nv + 140.0 - nu + current);
        double tu = nu + h * (recovery_time_constant_a * (recovery_sensitivity_b * tv - nu));
        if (!isfinite(tv) || !isfinite(tu)) {
            nv = rest_v;
            nu = rest_u;
            unstable = 1;
        } else {
            nv = fmin(fmax(tv, v_min), v_max);
            nu = fmin(fmax(tu, u_min), u_max);
        }
        if (unstable != 0) {
            break;
        }
        if (nv >= v_th) {
            crossed = 1;
            break;
        }
    }
    int fired = unstable == 0 && crossed != 0;
    if (fired) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu + recovery_increment_d;
        spk[id] = 1;
    } else {
        v[id] = nv;
        u[id] = nu;
        spk[id] = 0;
    }
}

// Full deterministic AARNN membrane transition.  Synaptic currents,
// morphology, delays, release/STP, and structural state are prepared by the
// caller; this kernel owns the same per-neuron transition as
// neuron_kernels::izh_transition, including adaptive threshold and optional
// refractory state.  Keeping those states in device buffers avoids silently
// reverting AARNN populations to the CPU while LIF/Izh populations use the
// accelerator.
kernel void aarnn_step(
    global double* v,
    global double* u,
    global const double* i_total,
    global double* threshold_offset,
    global int* refr,
    const double dt,
    const double recovery_time_constant_a,
    const double recovery_sensitivity_b,
    const double membrane_reset_potential_c,
    const double recovery_increment_d,
    const double v_th,
    const double threshold_increment,
    const double threshold_min,
    const double threshold_max,
    const int adaptive_threshold_enabled,
    const int refractory_enabled,
    const int refractory_steps,
    global char* spk
) {
    size_t id = get_global_id(0);
    double rest_v = isfinite(membrane_reset_potential_c) ? membrane_reset_potential_c : -65.0;
    double rest_u = recovery_sensitivity_b * rest_v;
    double cv = v[id];
    double cu = u[id];
    int unstable = 0;
    if (!isfinite(cv) || !isfinite(cu)) {
        cv = rest_v;
        cu = rest_u;
        unstable = 1;
    }
    double v_min = fmin(rest_v - 120.0, -150.0);
    double v_max = fmax(v_th + 80.0, 40.0);
    double u_min = fmin(rest_u - 400.0, -600.0);
    double u_max = fmax(rest_u + 400.0, 600.0);
    if (unstable == 0) {
        cv = fmin(fmax(cv, v_min), v_max);
        cu = fmin(fmax(cu, u_min), u_max);
    }
    double input_threshold = threshold_offset[id];
    double effective_threshold = 0.0;
    if (adaptive_threshold_enabled != 0) {
        effective_threshold = clamp_rs(input_threshold, threshold_min, threshold_max);
    }
    // Same sub-stepped Euler scheme as neuron_kernels::izh_transition:
    // h <= 0.5 ms, stop at the spike-peak crossing; the adaptive threshold
    // is a subtractive adaptation current. The CPU sanitises the combined
    // drive, so a non-finite current or offset yields zero drive.
    double drive = i_total[id] - effective_threshold;
    if (!isfinite(drive)) {
        drive = 0.0;
    }
    int n = (dt > 0.0 && isfinite(dt)) ? (int)ceil(dt / 0.5) : 1;
    n = n < 1 ? 1 : (n > 64 ? 64 : n);
    double h = dt / (double)n;
    double nv = cv;
    double nu = cu;
    int crossed = 0;
    // A non-finite pre-state is replaced by rest and advanced by one
    // sub-step before the loop stops, exactly as the CPU reference does.
    for (int k = 0; k < n; ++k) {
        double tv = nv + h * (0.04 * nv * nv + 5.0 * nv + 140.0 - nu + drive);
        double tu = nu + h * (recovery_time_constant_a * (recovery_sensitivity_b * tv - nu));
        if (!isfinite(tv) || !isfinite(tu)) {
            nv = rest_v;
            nu = rest_u;
            unstable = 1;
        } else {
            nv = fmin(fmax(tv, v_min), v_max);
            nu = fmin(fmax(tu, u_min), u_max);
        }
        if (unstable != 0) {
            break;
        }
        if (nv >= v_th) {
            crossed = 1;
            break;
        }
    }
    int old_refr = refr[id];
    int blocked = refractory_enabled != 0 && old_refr > 0;
    int fired = unstable == 0 && blocked == 0 && crossed != 0;
    if (fired != 0) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu + recovery_increment_d;
    } else if (crossed != 0) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu;
    } else {
        v[id] = nv;
        u[id] = nu;
    }
    // A state whose branch is off is left as it was: the runner writes
    // these back only while the branch is on, and the host copies them
    // back unconditionally.
    if (adaptive_threshold_enabled != 0) {
        threshold_offset[id] = fired != 0
            ? clamp_rs(input_threshold + threshold_increment, threshold_min, threshold_max)
            : effective_threshold;
    }
    if (refractory_enabled != 0) {
        refr[id] = fired != 0 ? refractory_steps : (old_refr > 0 ? old_refr - 1 : 0);
    }
    spk[id] = (char)fired;
}

// Simple synaptic current accumulation (dense fallback)
kernel void syn_acc_dense(
    global double* i_acc,
    global const char* pre_spks,
    global const double* weights,
    const int n_pre,
    const int n_post
) {
    size_t j = get_global_id(0); // post-synaptic index
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    for (int i = 0; i < n_pre; i++) {
        if (pre_spks[i] != 0) {
            acc += weights[j * n_pre + i];
        }
    }
    i_acc[j] = acc;
}

// Dense synaptic accumulation using STP release factors
kernel void syn_acc_dense_stp(
    global double* i_acc,
    global const double* pre_rel,
    global const double* weights,
    const int n_pre,
    const int n_post
) {
    size_t j = get_global_id(0); // post-synaptic index
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    for (int i = 0; i < n_pre; i++) {
        double rel = pre_rel[i];
        if (rel != 0.0) {
            acc += weights[j * n_pre + i] * rel;
        }
    }
    i_acc[j] = acc;
}

// Sparse synaptic accumulation (CSR)
kernel void syn_acc_sparse(
    global double* i_acc,
    global const char* pre_spks,
    global const int* row_ptr,
    global const int* col_indices,
    global const double* weights,
    const int n_post,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j+1];
    for (int k = start; k < end; k++) {
        if (pre_spks[col_indices[k]] != 0) {
            acc += weights[k];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// Sparse synaptic accumulation (CSR) with STP release scaling
kernel void syn_acc_sparse_stp(
    global double* i_acc,
    global const char* pre_spks,
    global const double* pre_rel,
    global const int* row_ptr,
    global const int* col_indices,
    global const double* weights,
    const int n_post,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j+1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        if (pre_spks[pre_id] != 0) {
            acc += weights[k] * pre_rel[pre_id];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// Sparse synaptic accumulation with delays (CSR)
kernel void syn_acc_sparse_delay(
    global double* i_acc,
    global const char* spk_history, // [hist_len][neurons_per_frame]
    global const int* row_ptr,
    global const int* col_indices,
    global const int* delays,
    global const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j+1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (delay >= 0 && delay < hist_len) {
            if (spk_history[delay * neurons_per_frame + pre_id] != 0) {
                acc += weights[k];
            }
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// Sparse synaptic accumulation with delays (CSR) and STP release scaling
kernel void syn_acc_sparse_delay_stp(
    global double* i_acc,
    global const char* spk_history, // [hist_len][neurons_per_frame]
    global const double* pre_rel,
    global const int* row_ptr,
    global const int* col_indices,
    global const int* delays,
    global const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j+1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (delay >= 0 && delay < hist_len) {
            if (spk_history[delay * neurons_per_frame + pre_id] != 0) {
                acc += weights[k] * pre_rel[pre_id];
            }
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// Sparse delayed accumulation with a deterministic per-synapse release mask.
// The mask is supplied by the release-decision stage; no device-side random
// state or packet-arrival order participates in biological admission.
kernel void syn_acc_sparse_delay_release(
    global double* i_acc,
    global const char* spk_history,
    global const char* release_mask,
    global const int* row_ptr,
    global const int* col_indices,
    global const int* delays,
    global const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (release_mask[k] != 0 && delay >= 0 && delay < hist_len &&
            spk_history[delay * neurons_per_frame + pre_id] != 0) {
            acc += weights[k];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

kernel void syn_acc_sparse_delay_release_stp(
    global double* i_acc,
    global const char* spk_history,
    global const double* pre_rel,
    global const char* release_mask,
    global const int* row_ptr,
    global const int* col_indices,
    global const int* delays,
    global const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    size_t j = get_global_id(0);
    if (j >= (size_t)n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (release_mask[k] != 0 && delay >= 0 && delay < hist_len &&
            spk_history[delay * neurons_per_frame + pre_id] != 0) {
            acc += weights[k] * pre_rel[pre_id];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// NMDA current factor of the Mg2+ block over one step (aarnn::dynamics::MgBlock::step_gate):
// B(V) (E - V) / peak_drive with B(V) = 1 / (1 + [Mg]/Kd exp(-k V)), and no
// outward current on a step that starts above the reversal potential.
inline double nmda_mg_gate(
    double v,
    double v_rest,
    double mg_over_kd,
    double slope,
    double e_rev,
    double peak_drive
) {
    if (!isfinite(v)) v = v_rest;
    v = clamp_rs(v, -200.0, 200.0);
    double b = 1.0 / (1.0 + mg_over_kd * aarnn_exp(-slope * v));
    return fmax(b * (e_rev - v) / peak_drive, 0.0);
}

// Synaptic filtering (AMPA/NMDA/GABA) applied in-place to i_acc.
// NMDA gate arguments follow aarnn::dynamics::NmdaGateDeviceArgs: model 1 is
// the Mg2+ block on the current (the state integrates ungated input), model 0
// the legacy input sigmoid (sensitivity 0 = ungated).
kernel void syn_filter(
    global double* i_acc,
    global double* ampa,
    global double* nmda,
    global double* gaba,
    global const double* vmem,
    const int nmda_gate_model,
    const double nmda_voltage_sensitivity,
    const double nmda_mg_over_kd,
    const double nmda_mg_slope,
    const double nmda_e_rev,
    const double nmda_peak_drive,
    const double nmda_v_rest,
    const double decay_ampa,
    const double decay_nmda,
    const double decay_gaba,
    const double nmda_ratio,
    const double syn_gain,
    const double neuromod_gain
) {
    size_t id = get_global_id(0);
    double val = i_acc[id];
    double exc = val > 0.0 ? val : 0.0;
    double inh = val < 0.0 ? -val : 0.0;
    ampa[id] = ampa[id] * decay_ampa + exc * (1.0 - nmda_ratio);
    double nmda_current;
    if (nmda_gate_model == 1) {
        nmda[id] = nmda[id] * decay_nmda + exc * nmda_ratio;
        nmda_current = nmda[id] * nmda_mg_gate(vmem[id], nmda_v_rest, nmda_mg_over_kd,
                                               nmda_mg_slope, nmda_e_rev, nmda_peak_drive);
    } else {
        double nmda_gate = 1.0;
        if (nmda_voltage_sensitivity > 0.0) {
            double x = clamp_rs(nmda_voltage_sensitivity * (vmem[id] + 40.0), -60.0, 60.0);
            nmda_gate = 1.0 / (1.0 + aarnn_exp(-x));
        }
        nmda[id] = nmda[id] * decay_nmda + exc * nmda_ratio * nmda_gate;
        nmda_current = nmda[id];
    }
    gaba[id] = gaba[id] * decay_gaba + inh;
    // Two multiplications in the CPU order (apply_synaptic_filter).
    i_acc[id] = (ampa[id] + nmda_current - gaba[id]) * syn_gain * neuromod_gain;
}

// Short-term plasticity (STP) update kernel
kernel void stp_update(
    global double* u,
    global double* x,
    global const char* pre_spk,
    global double* release,
    const double stp_u,
    const double decay_rec,
    const double decay_facil
) {
    size_t id = get_global_id(0);
    double uu = u[id];
    double xx = x[id];
    uu = uu * decay_facil + stp_u * (1.0 - decay_facil);
    xx = xx * decay_rec + (1.0 - decay_rec);
    if (pre_spk[id] != 0) {
        double rel = uu * xx;
        if (rel < 0.0) rel = 0.0;
        if (rel > 1.0) rel = 1.0;
        xx = xx - rel;
        // Rust f64::max: a NaN difference gives 0.
        if (!(xx >= 0.0)) xx = 0.0;
        uu = uu + stp_u * (1.0 - uu);
        if (uu < 0.0) uu = 0.0;
        if (uu > 1.0) uu = 1.0;
        release[id] = rel;
    } else {
        release[id] = 0.0;
    }
    u[id] = uu;
    x[id] = xx;
}

// Deterministic release decisions.  The hash and its two coordinates mirror
// aarnn::plasticity::release_draw/should_release exactly.  Each work item owns
// one synapse result, so work-group order cannot affect the event stream.
ulong aarnn_mix64(ulong x) {
    x ^= x >> 33;
    x *= (ulong)0xff51afd7ed558ccdUL;
    x ^= x >> 33;
    x *= (ulong)0xc4ceb9fe1a85ec53UL;
    x ^= x >> 33;
    return x;
}

kernel void release_decision(
    global char* decisions,
    const float base_probability,
    const float heterogeneity,
    const int time_low,
    const int time_high,
    const int synapse_count
) {
    size_t id = get_global_id(0);
    if (id >= (size_t)synapse_count) return;
    ulong time_step = ((ulong)(uint)time_high << 32) | (ulong)(uint)time_low;
    ulong syn_seed = ((ulong)id) * (ulong)0x9e3779b185ebca87UL;
    ulong draw_seed = syn_seed + time_step * (ulong)0xd2b74407b1ce6e93UL;
    // The draw is quantized to f32 because the Rust reference returns f32.
    // The heterogeneous probability keeps the reference's f64 hash arithmetic
    // until the final delta cast; changing that cast point can flip a boundary
    // decision for an otherwise identical event stream.
    float draw = (float)((double)aarnn_mix64(draw_seed) / 18446744073709551615.0);
    float base = clamp_rs_f(base_probability, 0.0f, 1.0f);
    float spread = clamp_rs_f(heterogeneity, 0.0f, 1.0f);
    float probability = base;
    // The reference returns base only when heterogeneity <= 0 (NaN spreads).
    if (!(spread <= 0.0f)) {
        double individual = (double)aarnn_mix64(syn_seed) / 18446744073709551615.0;
        float delta = (float)((individual * 2.0) - 1.0) * spread;
        probability = clamp_rs_f(base + delta, 0.0f, 1.0f);
    }
    decisions[id] = (char)(draw <= probability);
}

// The two homeostasis kernels are deliberately split at the same phase
// boundary as Runner: decay is before the neuron transition, spike/rate
// feedback is after it.  This preserves the CPU reference ordering.
kernel void homeostasis_decay(
    global double* threshold_offset,
    global double* rate_ema,
    const double threshold_decay,
    const double homeostasis_decay,
    const int update_threshold,
    const int update_rate,
    const int count
) {
    size_t id = get_global_id(0);
    if (id >= (size_t)count) return;
    if (update_threshold != 0) threshold_offset[id] *= threshold_decay;
    if (update_rate != 0) rate_ema[id] *= homeostasis_decay;
}

kernel void homeostasis_spikes(
    global double* threshold_offset,
    global double* rate_ema,
    global const char* spikes,
    const double homeostasis_decay,
    const double target_rate,
    const double gain,
    const int update_rate,
    const int count
) {
    size_t id = get_global_id(0);
    if (id >= (size_t)count) return;
    if (update_rate != 0 && spikes[id] != 0) {
        rate_ema[id] += 1.0 - homeostasis_decay;
    }
    if (update_rate != 0) {
        threshold_offset[id] += gain * (rate_ema[id] - target_rate);
    }
}

// Neuromodulator and resonance state is a four-scalar transactional update:
// dopamine, acetylcholine, serotonin, resonance.  Signal reduction remains
// explicit and deterministic on the host; this kernel owns only the EMA.
kernel void neuromodulation(
    global double* state,
    global const double* targets,
    const double decay,
    const double resonance_decay,
    const double resonance_target
) {
    if (get_global_id(0) != 0) return;
    double d = clamp(decay, 0.0, 1.0);
    double r = clamp(resonance_decay, 0.0, 1.0);
    state[0] = state[0] * (1.0 - d) + targets[0] * d;
    state[1] = state[1] * (1.0 - d) + targets[1] * d;
    state[2] = state[2] * (1.0 - d) + targets[2] * d;
    state[3] = state[3] * (1.0 - r) + clamp(resonance_target, 0.0, 1.0) * r;
}

// Growth admission is a proposal stage only.  Structural allocation,
// generation publication and deterministic event ordering stay on the CPU
// commit boundary required by INV-009/INV-014.
kernel void growth_candidates(
    global const double* firing_rate,
    global const double* since_growth,
    global char* candidates,
    const double saturation_threshold,
    const double cooldown,
    const int count
) {
    size_t id = get_global_id(0);
    if (id >= (size_t)count) return;
    candidates[id] = (char)(firing_rate[id] >= saturation_threshold && since_growth[id] >= cooldown);
}

// Plasticity learning update kernel
kernel void plasticity_update(
    global double* weights,
    global const char* pre_spks,
    global const char* post_spks,
    global const double* x_pre,
    global const double* x_post,
    const double eta,
    const double w_min,
    const double w_max,
    const int n_pre,
    const int n_post,
    const int rule // 0: stdp, 1: hebb, 2: oja
) {
    size_t j = get_global_id(0); // post
    size_t i = get_global_id(1); // pre
    if (j >= n_post || i >= n_pre) return;
    
    size_t idx = j * n_pre + i;
    double pre = (pre_spks[i] != 0) ? 1.0 : 0.0;
    double post = (post_spks[j] != 0) ? 1.0 : 0.0;
    
    double dw = 0.0;
    if (rule == 0) {
        // STDP: eta * (post * x_pre - pre * x_post)
        dw = eta * (post * x_pre[i] - pre * x_post[j]);
    } else if (rule == 1) {
        // Hebb: eta * post * pre
        dw = eta * post * pre;
    } else if (rule == 2) {
        // Oja: eta * (post * pre - post * post * w)
        dw = eta * (post * pre - post * post * weights[idx]);
    }
    
    // Mirrors maintenance::apply_matrix_plasticity: an absent synapse stays
    // absent and a non-finite weight or delta leaves the synapse unchanged
    // (clamp would turn a NaN into a bound); then plasticity::
    // apply_weight_delta: an existing synapse keeps its sign and at least
    // the silent-synapse floor, and an imported efficacy above the bound is
    // not truncated.
    double w = weights[idx];
    if (w == 0.0 || !isfinite(w) || !isfinite(dw)) return;
    double lo = fmin(w_min, w_max);
    double hi = fmax(w_min, w_max);
    if (w_min >= 0.0) {
        double mag = fabs(w);
        double hi_eff = fmax(hi, mag);
        double lo_eff = fmin(fmax(lo, 1.0e-6), hi_eff);
        weights[idx] = copysign(clamp(mag + dw, lo_eff, hi_eff), w);
    } else {
        weights[idx] = clamp(w + dw, fmin(lo, w), fmax(hi, w));
    }
}

// Morphological energy density at points
kernel void morpho_energy(
    global const float4* points,
    global const float4* syn_sites,
    global const float* syn_stimuli,
    global float* energies,
    const int n_syn,
    const float radius_sq,
    const float kernel_k
) {
    size_t id = get_global_id(0);
    float4 p = points[id];
    float total = 0.0f;
    
    for (int i = 0; i < n_syn; i++) {
        float4 s = syn_sites[i];
        float4 d = p - s;
        float d2 = d.x*d.x + d.y*d.y + d.z*d.z;
        if (d2 < radius_sq) {
            total += syn_stimuli[i] / (1.0f + kernel_k * d2);
        }
    }
    energies[id] = total;
}
"#;

#[cfg(feature = "cuda")]
const CUDA_PROGRAM_SOURCE: &str = r#"
#include <cuda_runtime.h>

// Bit-exact with the CPU. The module is compiled with --fmad=false (every
// a * b + c rounds twice, as Rust computes it), IEEE division and square root
// and subnormals kept (gpu_api.rs). Rust's f64::clamp: x < lo gives lo, x > hi
// gives hi, anything else (including NaN) is x unchanged.
__device__ __forceinline__ double clampd(double x, double lo, double hi) {
    return x < lo ? lo : (x > hi ? hi : x);
}

__device__ __forceinline__ float clampf_rs(float x, float lo, float hi) {
    return x < lo ? lo : (x > hi ? hi : x);
}

// x * 2^n, the libm crate's scalbn (generic/scalbn.rs) step for step.
__device__ __forceinline__ double aarnn_scalbn(double x, int n) {
    if (n > 1023) {
        x *= __longlong_as_double(0x7fe0000000000000LL);
        n -= 1023;
        if (n > 1023) {
            x *= __longlong_as_double(0x7fe0000000000000LL);
            n -= 1023;
            if (n > 1023) n = 1023;
        }
    } else if (n < -1022) {
        // 2^-1022 * 2^53: keeps the final multiply out of double rounding.
        x *= __longlong_as_double(0x0360000000000000LL);
        n += 969;
        if (n < -1022) {
            x *= __longlong_as_double(0x0360000000000000LL);
            n += 969;
            if (n < -1022) n = -1022;
        }
    }
    return x * __longlong_as_double((long long)((unsigned long long)(0x3ff + n) << 52));
}

// e^x exactly as the libm crate computes it (math/exp.rs, FreeBSD e_exp.c).
// The CPU reference calls libm::exp, so device and host results are
// bit-identical; the device exp() differs in the last bit for some inputs.
__device__ double aarnn_exp(double x) {
    const double ln2hi = __longlong_as_double(0x3fe62e42fee00000LL);
    const double ln2lo = __longlong_as_double(0x3dea39ef35793c76LL);
    const double invln2 = __longlong_as_double(0x3ff71547652b82feLL);
    const double p1 = __longlong_as_double(0x3fc555555555553eLL);
    const double p2 = __longlong_as_double((long long)0xbf66c16c16bebd93ULL);
    const double p3 = __longlong_as_double(0x3f11566aaf25de2cLL);
    const double p4 = __longlong_as_double((long long)0xbebbbd41c5d26bf1ULL);
    const double p5 = __longlong_as_double(0x3e66376972bea4d0LL);
    unsigned int hx = (unsigned int)((unsigned long long)__double_as_longlong(x) >> 32);
    int sign = (int)(hx >> 31);
    hx &= 0x7fffffffU;
    if (hx >= 0x4086232bU) {
        if (isnan(x)) return x;
        if (x > __longlong_as_double(0x40862e42fefa39efLL)) return x * __longlong_as_double(0x7fe0000000000000LL);
        if (x < __longlong_as_double((long long)0xc0874910d52d3051ULL)) return 0.0;
    }
    double hi;
    double lo;
    int k;
    if (hx > 0x3fd62e42U) {
        if (hx >= 0x3ff0a2b2U) {
            k = (int)(invln2 * x + (sign != 0 ? -0.5 : 0.5));
        } else {
            k = 1 - sign - sign;
        }
        hi = x - (double)k * ln2hi;
        lo = (double)k * ln2lo;
        x = hi - lo;
    } else if (hx > 0x3e300000U) {
        k = 0;
        hi = x;
        lo = 0.0;
    } else {
        return 1.0 + x;
    }
    double xx = x * x;
    double c = x - xx * (p1 + xx * (p2 + xx * (p3 + xx * (p4 + xx * p5))));
    double y = 1.0 + (x * c / (2.0 - c) - lo + hi);
    return k == 0 ? y : aarnn_scalbn(y, k);
}

// Certification probe for aarnn_exp (not dispatched by the simulation).
extern "C" __global__ void aarnn_exp_probe(const double* x, double* y, const int n) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n) return;
    y[id] = aarnn_exp(x[id]);
}

extern "C" __global__ void lif_step(
    double* v,
    int* refr,
    const double* i_total,
    const double decay_m,
    const double v_th,
    const double v_reset,
    const int refractory_steps,
    signed char* spk,
    const int n_neurons
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_neurons) return;
    double cur_v = v[id] * decay_m + i_total[id];
    cur_v = clampd(cur_v, -5.0, 5.0);
    int active = refr[id] <= 0;
    int fired = active && (cur_v >= v_th);
    if (fired) {
        v[id] = v_reset;
        refr[id] = refractory_steps;
        spk[id] = 1;
    } else {
        v[id] = cur_v;
        refr[id] = (refr[id] > 0) ? refr[id] - 1 : 0;
        spk[id] = 0;
    }
}

// Sub-stepped Izhikevich integration shared by izh_step and aarnn_step.
// Mirrors neuron_kernels::integrate: h <= 0.5 ms, at most 64 sub-steps; a
// non-finite pre-state is replaced by rest and advanced by one sub-step;
// integration stops at the first sub-step that is unstable or reaches the
// spike peak. Returns crossed; *unstable reports a reset.
__device__ __forceinline__ int izh_integrate(
    double* v,
    double* u,
    double drive,
    const double dt,
    const double a,
    const double b,
    const double rest_v,
    const double rest_u,
    const double v_th,
    int* unstable
) {
    double v_min = fmin(rest_v - 120.0, -150.0);
    double v_max = fmax(v_th + 80.0, 40.0);
    double u_min = fmin(rest_u - 400.0, -600.0);
    double u_max = fmax(rest_u + 400.0, 600.0);
    double nv = *v;
    double nu = *u;
    *unstable = 0;
    if (!isfinite(nv) || !isfinite(nu)) {
        nv = rest_v;
        nu = rest_u;
        *unstable = 1;
    } else {
        nv = clampd(nv, v_min, v_max);
        nu = clampd(nu, u_min, u_max);
    }
    if (!isfinite(drive)) {
        drive = 0.0;
    }
    int n = (dt > 0.0 && isfinite(dt)) ? (int)ceil(dt / 0.5) : 1;
    n = n < 1 ? 1 : (n > 64 ? 64 : n);
    double h = dt / (double)n;
    int crossed = 0;
    for (int k = 0; k < n; ++k) {
        double tv = nv + h * (0.04 * nv * nv + 5.0 * nv + 140.0 - nu + drive);
        double tu = nu + h * (a * (b * tv - nu));
        if (!isfinite(tv) || !isfinite(tu)) {
            nv = rest_v;
            nu = rest_u;
            *unstable = 1;
        } else {
            nv = clampd(tv, v_min, v_max);
            nu = clampd(tu, u_min, u_max);
        }
        if (*unstable != 0) {
            break;
        }
        if (nv >= v_th) {
            crossed = 1;
            break;
        }
    }
    *v = nv;
    *u = nu;
    return crossed;
}

extern "C" __global__ void izh_step(
    double* v,
    double* u,
    const double* i_total,
    const double dt,
    const double recovery_time_constant_a,
    const double recovery_sensitivity_b,
    const double membrane_reset_potential_c,
    const double recovery_increment_d,
    const double v_th,
    signed char* spk,
    const int n_neurons
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_neurons) return;
    double rest_v = isfinite(membrane_reset_potential_c) ? membrane_reset_potential_c : -65.0;
    double rest_u = recovery_sensitivity_b * rest_v;
    double nv = v[id];
    double nu = u[id];
    int unstable = 0;
    int crossed = izh_integrate(&nv, &nu, i_total[id], dt, recovery_time_constant_a,
                                recovery_sensitivity_b, rest_v, rest_u, v_th, &unstable);
    int fired = unstable == 0 && crossed != 0;
    if (fired) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu + recovery_increment_d;
        spk[id] = 1;
    } else {
        v[id] = nv;
        u[id] = nu;
        spk[id] = 0;
    }
}

// Full deterministic AARNN membrane transition; see the OpenCL aarnn_step and
// neuron_kernels::izh_transition. The adaptive threshold is a subtractive
// adaptation current, and a refractory-blocked crossing still resets v.
extern "C" __global__ void aarnn_step(
    double* v,
    double* u,
    const double* i_total,
    double* threshold_offset,
    int* refr,
    const double dt,
    const double recovery_time_constant_a,
    const double recovery_sensitivity_b,
    const double membrane_reset_potential_c,
    const double recovery_increment_d,
    const double v_th,
    const double threshold_increment,
    const double threshold_min,
    const double threshold_max,
    const int adaptive_threshold_enabled,
    const int refractory_enabled,
    const int refractory_steps,
    signed char* spk,
    const int n_neurons
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_neurons) return;
    double rest_v = isfinite(membrane_reset_potential_c) ? membrane_reset_potential_c : -65.0;
    double rest_u = recovery_sensitivity_b * rest_v;
    double input_threshold = threshold_offset[id];
    double effective_threshold = adaptive_threshold_enabled != 0
        ? clampd(input_threshold, threshold_min, threshold_max)
        : 0.0;
    double nv = v[id];
    double nu = u[id];
    int unstable = 0;
    int crossed = izh_integrate(&nv, &nu, i_total[id] - effective_threshold, dt,
                                recovery_time_constant_a, recovery_sensitivity_b,
                                rest_v, rest_u, v_th, &unstable);
    int old_refr = refr[id];
    int blocked = refractory_enabled != 0 && old_refr > 0;
    int fired = unstable == 0 && blocked == 0 && crossed != 0;
    if (fired != 0) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu + recovery_increment_d;
    } else if (crossed != 0) {
        v[id] = membrane_reset_potential_c;
        u[id] = nu;
    } else {
        v[id] = nv;
        u[id] = nu;
    }
    // A state whose branch is off is left as it was (see the OpenCL kernel).
    if (adaptive_threshold_enabled != 0) {
        threshold_offset[id] = fired != 0
            ? clampd(input_threshold + threshold_increment, threshold_min, threshold_max)
            : effective_threshold;
    }
    if (refractory_enabled != 0) {
        refr[id] = fired != 0 ? refractory_steps : (old_refr > 0 ? old_refr - 1 : 0);
    }
    spk[id] = (signed char)fired;
}

extern "C" __global__ void syn_acc_dense(
    double* i_acc,
    const signed char* pre_spks,
    const double* weights,
    const int n_pre,
    const int n_post
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    for (int i = 0; i < n_pre; i++) {
        if (pre_spks[i] != 0) acc += weights[j * n_pre + i];
    }
    i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_dense_stp(
    double* i_acc,
    const double* pre_rel,
    const double* weights,
    const int n_pre,
    const int n_post
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    for (int i = 0; i < n_pre; i++) {
        double rel = pre_rel[i];
        if (rel != 0.0) acc += weights[j * n_pre + i] * rel;
    }
    i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse(
    double* i_acc,
    const signed char* pre_spks,
    const int* row_ptr,
    const int* col_indices,
    const double* weights,
    const int n_post,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        if (pre_spks[col_indices[k]] != 0) acc += weights[k];
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse_stp(
    double* i_acc,
    const signed char* pre_spks,
    const double* pre_rel,
    const int* row_ptr,
    const int* col_indices,
    const double* weights,
    const int n_post,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        if (pre_spks[pre_id] != 0) acc += weights[k] * pre_rel[pre_id];
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse_delay(
    double* i_acc,
    const signed char* spk_history,
    const int* row_ptr,
    const int* col_indices,
    const int* delays,
    const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (delay >= 0 && delay < hist_len) {
            if (spk_history[delay * neurons_per_frame + pre_id] != 0) acc += weights[k];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse_delay_stp(
    double* i_acc,
    const signed char* spk_history,
    const double* pre_rel,
    const int* row_ptr,
    const int* col_indices,
    const int* delays,
    const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (delay >= 0 && delay < hist_len) {
            if (spk_history[delay * neurons_per_frame + pre_id] != 0) acc += weights[k] * pre_rel[pre_id];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse_delay_release(
    double* i_acc,
    const signed char* spk_history,
    const signed char* release_mask,
    const int* row_ptr,
    const int* col_indices,
    const int* delays,
    const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (release_mask[k] != 0 && delay >= 0 && delay < hist_len &&
            spk_history[delay * neurons_per_frame + pre_id] != 0) {
            acc += weights[k];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

extern "C" __global__ void syn_acc_sparse_delay_release_stp(
    double* i_acc,
    const signed char* spk_history,
    const double* pre_rel,
    const signed char* release_mask,
    const int* row_ptr,
    const int* col_indices,
    const int* delays,
    const double* weights,
    const int n_post,
    const int hist_len,
    const int neurons_per_frame,
    const int accumulate
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)j >= n_post) return;
    double acc = 0.0;
    int start = row_ptr[j];
    int end = row_ptr[j + 1];
    for (int k = start; k < end; k++) {
        int pre_id = col_indices[k];
        int delay = delays[k];
        if (release_mask[k] != 0 && delay >= 0 && delay < hist_len &&
            spk_history[delay * neurons_per_frame + pre_id] != 0) {
            acc += weights[k] * pre_rel[pre_id];
        }
    }
    if (accumulate != 0) i_acc[j] += acc;
    else i_acc[j] = acc;
}

// NMDA current factor of the Mg2+ block over one step (aarnn::dynamics::MgBlock::step_gate).
__device__ __forceinline__ double nmda_mg_gate(
    double v,
    double v_rest,
    double mg_over_kd,
    double slope,
    double e_rev,
    double peak_drive
) {
    if (!isfinite(v)) v = v_rest;
    v = clampd(v, -200.0, 200.0);
    double b = 1.0 / (1.0 + mg_over_kd * aarnn_exp(-slope * v));
    return fmax(b * (e_rev - v) / peak_drive, 0.0);
}

extern "C" __global__ void syn_filter(
    double* i_acc,
    double* ampa,
    double* nmda,
    double* gaba,
    const double* vmem,
    const int nmda_gate_model,
    const double nmda_voltage_sensitivity,
    const double nmda_mg_over_kd,
    const double nmda_mg_slope,
    const double nmda_e_rev,
    const double nmda_peak_drive,
    const double nmda_v_rest,
    const double decay_ampa,
    const double decay_nmda,
    const double decay_gaba,
    const double nmda_ratio,
    const double syn_gain,
    const double neuromod_gain,
    const int n_post
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_post) return;
    double val = i_acc[id];
    double exc = val > 0.0 ? val : 0.0;
    double inh = val < 0.0 ? -val : 0.0;
    ampa[id] = ampa[id] * decay_ampa + exc * (1.0 - nmda_ratio);
    double nmda_current;
    if (nmda_gate_model == 1) {
        nmda[id] = nmda[id] * decay_nmda + exc * nmda_ratio;
        nmda_current = nmda[id] * nmda_mg_gate(vmem[id], nmda_v_rest, nmda_mg_over_kd,
                                               nmda_mg_slope, nmda_e_rev, nmda_peak_drive);
    } else {
        double nmda_gate = 1.0;
        if (nmda_voltage_sensitivity > 0.0) {
            double x = clampd(nmda_voltage_sensitivity * (vmem[id] + 40.0), -60.0, 60.0);
            nmda_gate = 1.0 / (1.0 + aarnn_exp(-x));
        }
        nmda[id] = nmda[id] * decay_nmda + exc * nmda_ratio * nmda_gate;
        nmda_current = nmda[id];
    }
    gaba[id] = gaba[id] * decay_gaba + inh;
    // Two multiplications in the CPU order (apply_synaptic_filter).
    i_acc[id] = (ampa[id] + nmda_current - gaba[id]) * syn_gain * neuromod_gain;
}

extern "C" __global__ void stp_update(
    double* u,
    double* x,
    const signed char* pre_spk,
    double* release,
    const double stp_u,
    const double decay_rec,
    const double decay_facil,
    const int n_pre
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_pre) return;
    double uu = u[id];
    double xx = x[id];
    uu = uu * decay_facil + stp_u * (1.0 - decay_facil);
    xx = xx * decay_rec + (1.0 - decay_rec);
    if (pre_spk[id] != 0) {
        double rel = uu * xx;
        if (rel < 0.0) rel = 0.0;
        if (rel > 1.0) rel = 1.0;
        xx = xx - rel;
        // Rust f64::max: a NaN difference gives 0.
        if (!(xx >= 0.0)) xx = 0.0;
        uu = uu + stp_u * (1.0 - uu);
        if (uu < 0.0) uu = 0.0;
        if (uu > 1.0) uu = 1.0;
        release[id] = rel;
    } else {
        release[id] = 0.0;
    }
    u[id] = uu;
    x[id] = xx;
}

__device__ __forceinline__ unsigned long long aarnn_mix64(unsigned long long x) {
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    x *= 0xc4ceb9fe1a85ec53ULL;
    x ^= x >> 33;
    return x;
}

extern "C" __global__ void release_decision(
    signed char* decisions,
    const float base_probability,
    const float heterogeneity,
    const int time_low,
    const int time_high,
    const int synapse_count
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= synapse_count) return;
    unsigned long long time_step = ((unsigned long long)(unsigned int)time_high << 32)
        | (unsigned long long)(unsigned int)time_low;
    unsigned long long syn_seed = ((unsigned long long)id) * 0x9e3779b185ebca87ULL;
    unsigned long long draw_seed = syn_seed + time_step * 0xd2b74407b1ce6e93ULL;
    // Match the Rust reference's cast points exactly; release is an event
    // admission decision and must not depend on device precision.
    float draw = (float)((double)aarnn_mix64(draw_seed) / 18446744073709551615.0);
    float base = clampf_rs(base_probability, 0.0f, 1.0f);
    float spread = clampf_rs(heterogeneity, 0.0f, 1.0f);
    float probability = base;
    // The reference returns base only when heterogeneity <= 0 (NaN spreads).
    if (!(spread <= 0.0f)) {
        double individual = (double)aarnn_mix64(syn_seed) / 18446744073709551615.0;
        float delta = (float)((individual * 2.0) - 1.0) * spread;
        probability = clampf_rs(base + delta, 0.0f, 1.0f);
    }
    decisions[id] = (signed char)(draw <= probability);
}

extern "C" __global__ void homeostasis_decay(
    double* threshold_offset,
    double* rate_ema,
    const double threshold_decay,
    const double homeostasis_decay,
    const int update_threshold,
    const int update_rate,
    const int count
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= count) return;
    if (update_threshold != 0) threshold_offset[id] *= threshold_decay;
    if (update_rate != 0) rate_ema[id] *= homeostasis_decay;
}

extern "C" __global__ void homeostasis_spikes(
    double* threshold_offset,
    double* rate_ema,
    const signed char* spikes,
    const double homeostasis_decay,
    const double target_rate,
    const double gain,
    const int update_rate,
    const int count
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= count) return;
    if (update_rate != 0 && spikes[id] != 0) rate_ema[id] += 1.0 - homeostasis_decay;
    if (update_rate != 0) threshold_offset[id] += gain * (rate_ema[id] - target_rate);
}

extern "C" __global__ void neuromodulation(
    double* state,
    const double* targets,
    const double decay,
    const double resonance_decay,
    const double resonance_target
) {
    if (blockIdx.x * blockDim.x + threadIdx.x != 0) return;
    double d = fmin(fmax(decay, 0.0), 1.0);
    double r = fmin(fmax(resonance_decay, 0.0), 1.0);
    state[0] = state[0] * (1.0 - d) + targets[0] * d;
    state[1] = state[1] * (1.0 - d) + targets[1] * d;
    state[2] = state[2] * (1.0 - d) + targets[2] * d;
    double target = fmin(fmax(resonance_target, 0.0), 1.0);
    state[3] = state[3] * (1.0 - r) + target * r;
}

extern "C" __global__ void growth_candidates(
    const double* firing_rate,
    const double* since_growth,
    signed char* candidates,
    const double saturation_threshold,
    const double cooldown,
    const int count
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= count) return;
    candidates[id] = (signed char)(firing_rate[id] >= saturation_threshold && since_growth[id] >= cooldown);
}

extern "C" __global__ void plasticity_update(
    double* weights,
    const signed char* pre_spks,
    const signed char* post_spks,
    const double* x_pre,
    const double* x_post,
    const double eta,
    const double w_min,
    const double w_max,
    const int n_pre,
    const int n_post,
    const int rule
) {
    unsigned int j = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int i = blockIdx.y * blockDim.y + threadIdx.y;
    if ((int)j >= n_post || (int)i >= n_pre) return;
    unsigned int idx = j * n_pre + i;
    double pre = (pre_spks[i] != 0) ? 1.0 : 0.0;
    double post = (post_spks[j] != 0) ? 1.0 : 0.0;
    double dw = 0.0;
    if (rule == 0) dw = eta * (post * x_pre[i] - pre * x_post[j]);
    else if (rule == 1) dw = eta * post * pre;
    else if (rule == 2) dw = eta * (post * pre - post * post * weights[idx]);
    // Mirrors maintenance::apply_matrix_plasticity: an absent synapse stays
    // absent and a non-finite weight or delta leaves the synapse unchanged
    // (clamp would turn a NaN into a bound); then plasticity::
    // apply_weight_delta: an existing synapse keeps its sign and at least
    // the silent-synapse floor, and an imported efficacy above the bound is
    // not truncated.
    double w = weights[idx];
    if (w == 0.0 || !isfinite(w) || !isfinite(dw)) return;
    double lo = fmin(w_min, w_max);
    double hi = fmax(w_min, w_max);
    if (w_min >= 0.0) {
        double mag = fabs(w);
        double hi_eff = fmax(hi, mag);
        double lo_eff = fmin(fmax(lo, 1.0e-6), hi_eff);
        weights[idx] = copysign(clampd(mag + dw, lo_eff, hi_eff), w);
    } else {
        weights[idx] = clampd(w + dw, fmin(lo, w), fmax(hi, w));
    }
}

extern "C" __global__ void morpho_energy(
    const float4* points,
    const float4* syn_sites,
    const float* syn_stimuli,
    float* energies,
    const int n_syn,
    const float radius_sq,
    const float kernel_k,
    const int n_points
) {
    unsigned int id = blockIdx.x * blockDim.x + threadIdx.x;
    if ((int)id >= n_points) return;
    float4 p = points[id];
    float total = 0.0f;
    for (int i = 0; i < n_syn; i++) {
        float4 s = syn_sites[i];
        float dx = p.x - s.x;
        float dy = p.y - s.y;
        float dz = p.z - s.z;
        float d2 = dx*dx + dy*dy + dz*dz;
        if (d2 < radius_sq) total += syn_stimuli[i] / (1.0f + kernel_k * d2);
    }
    energies[id] = total;
}
"#;

impl OpenCLManager {
    #[allow(dead_code)]
    pub fn new() -> anyhow::Result<Self> {
        Self::new_with_device_index(0)
    }

    pub fn new_with_preferred_device_index(index: usize) -> anyhow::Result<Self> {
        let requested_backend = std::env::var("NM_GPU_BACKEND")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let cached_winner = match requested_backend.as_deref() {
            None | Some("auto") => probe_cache::winner(index),
            Some(_) => None,
        };
        if let Some(winner) = cached_winner.as_deref() {
            nm_log!("[compute.probe_cache] hit=1 backend={winner} action=skip_other_backend");
            #[cfg(feature = "cuda")]
            let cuda = |index| Self::new_with_cuda_device_index(index);
            #[cfg(not(feature = "cuda"))]
            let cuda = |_| Err(anyhow::anyhow!("binary built without `--features cuda`"));
            let cached = if winner == "cuda" {
                cuda(index)
            } else {
                gpu_device_ids()
                    .and_then(|devices| {
                        select_device_id(&devices, index, OpenCLExecutionTarget::Gpu)
                    })
                    .and_then(Self::new_with_device_id)
            };
            match cached {
                Ok(manager) => return Ok(manager),
                Err(error) => nm_log!(
                    "[compute.probe_cache] cached_backend_failed=1 backend={winner} detail={error} action=full_probe"
                ),
            }
        }
        let force_opencl = requested_backend.as_deref() == Some("opencl");
        let force_cuda = requested_backend.as_deref() == Some("cuda");
        if let Some(value) = requested_backend.as_deref() {
            if value != "auto" && value != "opencl" && value != "cuda" {
                nm_log!(
                    "[warn] Ignoring unsupported NM_GPU_BACKEND={value:?}; using automatic latency selection."
                );
            }
        }

        let opencl_attempt = if force_cuda {
            Err(anyhow::anyhow!(
                "OpenCL GPU disabled by NM_GPU_BACKEND=cuda"
            ))
        } else {
            match gpu_device_ids() {
                Ok(devices) => {
                    match select_device_id(&devices, index, OpenCLExecutionTarget::Gpu) {
                        Ok(device_id) => Self::new_with_device_id(device_id),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        };
        let opencl_gpu_err = match &opencl_attempt {
            Ok(_) => String::new(),
            Err(error) => {
                let message = format!("OpenCL GPU initialization failed: {error}");
                nm_log!("[warn] {message}");
                message
            }
        };

        #[cfg(feature = "cuda")]
        let cuda_attempt = if force_opencl {
            Err(anyhow::anyhow!(
                "CUDA GPU disabled by NM_GPU_BACKEND=opencl"
            ))
        } else if !crate::gpu_api::cuda_libraries_present() {
            // No libcuda/libcudart: cudarc would panic on its first call
            // (caught, but a backtrace in every node's start-up log).
            nm_log!(
                "[compute.cuda] detected_gpu_count={} libraries=absent action=skip_cuda",
                nvidia_cuda_gpu_count()
            );
            Err(anyhow::anyhow!(
                "the CUDA driver/runtime libraries (libcuda, libcudart) cannot be loaded on this host"
            ))
        } else {
            let probed = nvidia_cuda_gpu_count();
            if probed > 0 {
                nm_log!("[compute.cuda] detected_gpu_count={probed} source=process_lifetime_cache");
            } else {
                nm_log!(
                    "[compute.cuda] detected_gpu_count=0 source=process_lifetime_cache action=attempt_driver_initialization"
                );
            }
            match Self::new_with_cuda_device_index(index) {
                Ok(manager) => Ok(manager),
                Err(error) if index != 0 => {
                    nm_log!(
                        "[warn] CUDA device index {} initialization failed: {}. Retrying index 0.",
                        index,
                        error
                    );
                    Self::new_with_cuda_device_index(0).map_err(|fallback| {
                        anyhow::anyhow!(
                            "CUDA GPU initialization failed for index {index}: {error}; index 0 retry failed: {fallback}"
                        )
                    })
                }
                Err(error) => Err(error),
            }
        };

        #[cfg(not(feature = "cuda"))]
        let cuda_attempt: anyhow::Result<Self> =
            Err(anyhow::anyhow!("binary built without `--features cuda`"));

        let cuda_err = match &cuda_attempt {
            Ok(_) => String::new(),
            Err(error) => {
                let message = format!("CUDA GPU initialization failed: {error}");
                if !force_opencl {
                    nm_log!("[warn] {message}");
                }
                message
            }
        };

        match (opencl_attempt, cuda_attempt) {
            (Ok(opencl), Ok(cuda)) => {
                if force_opencl {
                    nm_log!("[info] GPU backend forced to OpenCL by NM_GPU_BACKEND.");
                    return Ok(opencl);
                }
                if force_cuda {
                    nm_log!("[info] GPU backend forced to CUDA by NM_GPU_BACKEND.");
                    return Ok(cuda);
                }
                return Ok(Self::select_lower_latency_gpu(opencl, cuda, index));
            }
            (Ok(opencl), Err(error)) => {
                nm_log!("[info] Using OpenCL GPU; CUDA candidate unavailable: {error}");
                return Ok(opencl);
            }
            (Err(error), Ok(cuda)) => {
                nm_log!("[info] Using CUDA GPU; OpenCL candidate unavailable: {error}");
                return Ok(cuda);
            }
            (Err(opencl_error), Err(cuda_error)) => {
                let opencl_message = if opencl_gpu_err.is_empty() {
                    format!("OpenCL GPU initialization failed: {opencl_error}")
                } else {
                    opencl_gpu_err
                };
                let cuda_message = if cuda_err.is_empty() {
                    format!("CUDA GPU initialization failed: {cuda_error}")
                } else {
                    cuda_err
                };
                nm_log!("[warn] {}. Attempting OpenCL CPU fallback.", opencl_message);
                let cpu_devices = cpu_device_ids().map_err(|cpu_error| {
                    anyhow::anyhow!(
                        "{}. {}. OpenCL CPU discovery failed: {}",
                        opencl_message,
                        cuda_message,
                        cpu_error
                    )
                })?;
                let device_id = select_device_id(&cpu_devices, index, OpenCLExecutionTarget::Cpu)
                    .map_err(|cpu_error| {
                    anyhow::anyhow!(
                        "{}. {}. OpenCL CPU selection failed: {}",
                        opencl_message,
                        cuda_message,
                        cpu_error
                    )
                })?;
                let cpu_manager = Self::new_with_device_id(device_id).map_err(|cpu_error| {
                    anyhow::anyhow!(
                        "{}. {}. OpenCL CPU initialization failed: {}",
                        opencl_message,
                        cuda_message,
                        cpu_error
                    )
                })?;
                nm_log!(
                    "[compute.backend] transition=OpenCL_GPU_or_CUDA_to_OpenCL_CPU selected_device=cpu reason=both_gpu_backends_unavailable"
                );
                Ok(cpu_manager)
            }
        }
    }

    /// Measure the same small AARNN auxiliary transaction on each candidate.
    /// The probe includes device launch and the readback boundary used by the
    /// transactional runner, so a faster kernel with an expensive transfer is
    /// not selected on kernel time alone.
    fn startup_latency_probe(&self) -> anyhow::Result<Duration> {
        let mut threshold = vec![0.0f64; 256];
        let mut rates = vec![0.25f64; 256];
        let start = Instant::now();
        for _ in 0..4 {
            self.homeostasis_decay(&mut threshold, &mut rates, 0.97, 0.99, true, true)?;
        }
        self.queue.finish().map_err(|error| {
            anyhow::anyhow!("GPU latency probe synchronization failed: {error}")
        })?;
        Ok(start.elapsed())
    }

    fn select_lower_latency_gpu(opencl: Self, cuda: Self, index: usize) -> Self {
        let opencl_latency = opencl.startup_latency_probe();
        let cuda_latency = cuda.startup_latency_probe();
        match (opencl_latency, cuda_latency) {
            (Ok(opencl_time), Ok(cuda_time)) => {
                probe_cache::remember(
                    index,
                    if cuda_time < opencl_time {
                        "cuda"
                    } else {
                        "opencl"
                    },
                    opencl_time.as_secs_f64() * 1_000.0,
                    cuda_time.as_secs_f64() * 1_000.0,
                );
                nm_log!(
                    "[info] GPU latency selection: OpenCL={:.3} ms, CUDA={:.3} ms; selected {}.",
                    opencl_time.as_secs_f64() * 1_000.0,
                    cuda_time.as_secs_f64() * 1_000.0,
                    if cuda_time < opencl_time {
                        "CUDA"
                    } else {
                        "OpenCL"
                    }
                );
                if cuda_time < opencl_time {
                    cuda
                } else {
                    opencl
                }
            }
            (Ok(opencl_time), Err(cuda_error)) => {
                nm_log!(
                    "[warn] CUDA latency probe failed: {cuda_error}; using OpenCL ({:.3} ms).",
                    opencl_time.as_secs_f64() * 1_000.0
                );
                opencl
            }
            (Err(opencl_error), Ok(cuda_time)) => {
                nm_log!(
                    "[warn] OpenCL latency probe failed: {opencl_error}; using CUDA ({:.3} ms).",
                    cuda_time.as_secs_f64() * 1_000.0
                );
                cuda
            }
            (Err(opencl_error), Err(cuda_error)) => {
                nm_log!(
                    "[warn] Both GPU latency probes failed (OpenCL: {opencl_error}; CUDA: {cuda_error}); retaining OpenCL candidate."
                );
                opencl
            }
        }
    }

    #[cfg(feature = "cuda")]
    pub fn new_with_cuda_device_index(index: usize) -> anyhow::Result<Self> {
        let device = Device::cuda(index);
        Self::new_with_device(device)
    }

    pub fn new_with_device_index(index: usize) -> anyhow::Result<Self> {
        let devices = gpu_device_ids()?;
        let device_id = *devices
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("GPU device index {} out of range", index))?;
        Self::new_with_device_id(device_id)
    }

    pub fn new_with_device_id(device_id: cl_device_id) -> anyhow::Result<Self> {
        let device = Device::new(device_id);
        Self::new_with_device(device)
    }

    fn new_with_device(device: Device) -> anyhow::Result<Self> {
        let execution_target = match device.dev_type() {
            Ok(t) if (t & CL_DEVICE_TYPE_GPU) != 0 => OpenCLExecutionTarget::Gpu,
            Ok(_) => OpenCLExecutionTarget::Cpu,
            Err(_) => OpenCLExecutionTarget::Cpu,
        };
        let context =
            Context::from_device(&device).map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?;
        let is_cuda_backend = context.is_cuda();
        let queue = unsafe {
            CommandQueue::create_with_properties(&context, device.id(), 0, 0)
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?
        };
        let program_source = if is_cuda_backend {
            #[cfg(feature = "cuda")]
            {
                CUDA_PROGRAM_SOURCE
            }
            #[cfg(not(feature = "cuda"))]
            {
                PROGRAM_SOURCE
            }
        } else {
            PROGRAM_SOURCE
        };

        // Correctly rounded single-precision division and square root (the
        // release kernel computes in f32, as the CPU does). Older drivers may
        // refuse the option; the double-precision kernels do not need it.
        let program = if is_cuda_backend {
            Program::create_and_build_from_source(&context, program_source, "")
        } else {
            Program::create_and_build_from_source(
                &context,
                program_source,
                "-cl-fp32-correctly-rounded-divide-sqrt",
            )
            .or_else(|error| {
                nm_log!(
                    "[info] OpenCL build with -cl-fp32-correctly-rounded-divide-sqrt failed ({error}); retrying without the option (a source error fails again)."
                );
                Program::create_and_build_from_source(&context, program_source, "")
            })
        }
        .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?;

        let kernel_lif_step = Mutex::new(
            Kernel::create(&program, "lif_step")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_izh_step = Mutex::new(
            Kernel::create(&program, "izh_step")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_aarnn_step = Mutex::new(
            Kernel::create(&program, "aarnn_step")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc = Mutex::new(
            Kernel::create(&program, "syn_acc_dense")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_stp = Mutex::new(
            Kernel::create(&program, "syn_acc_dense_stp")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse_stp = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse_stp")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse_delay = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse_delay")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse_delay_stp = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse_delay_stp")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse_delay_release = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse_delay_release")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_acc_sparse_delay_release_stp = Mutex::new(
            Kernel::create(&program, "syn_acc_sparse_delay_release_stp")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_syn_filter = Mutex::new(
            Kernel::create(&program, "syn_filter")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_stp_update = Mutex::new(
            Kernel::create(&program, "stp_update")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_release_decision = Mutex::new(
            Kernel::create(&program, "release_decision")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_homeostasis_decay = Mutex::new(
            Kernel::create(&program, "homeostasis_decay")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_homeostasis_spikes = Mutex::new(
            Kernel::create(&program, "homeostasis_spikes")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_neuromodulation = Mutex::new(
            Kernel::create(&program, "neuromodulation")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_growth_candidates = Mutex::new(
            Kernel::create(&program, "growth_candidates")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_plasticity_update = Mutex::new(
            Kernel::create(&program, "plasticity_update")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_morpho_energy = Mutex::new(
            Kernel::create(&program, "morpho_energy")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );
        let kernel_exp_probe = Mutex::new(
            Kernel::create(&program, "aarnn_exp_probe")
                .map_err(|e| anyhow::anyhow!("OpenCL error: {}", e))?,
        );

        let mut manager = Self {
            device,
            execution_target,
            is_cuda_backend,
            context,
            queue,
            program,
            kernel_lif_step,
            kernel_izh_step,
            kernel_aarnn_step,
            kernel_syn_acc,
            kernel_syn_acc_stp,
            kernel_syn_acc_sparse,
            kernel_syn_acc_sparse_stp,
            kernel_syn_acc_sparse_delay,
            kernel_syn_acc_sparse_delay_stp,
            kernel_syn_acc_sparse_delay_release,
            kernel_syn_acc_sparse_delay_release_stp,
            kernel_syn_filter,
            kernel_stp_update,
            kernel_release_decision,
            kernel_homeostasis_decay,
            kernel_homeostasis_spikes,
            kernel_neuromodulation,
            kernel_growth_candidates,
            kernel_plasticity_update,
            kernel_morpho_energy,
            kernel_exp_probe,
            certified: KernelSet::default(),
        };
        manager.certified = manager.certify()?;
        Ok(manager)
    }

    /// `true` when the gate certified every kernel in `kernels` on this
    /// device; the caller then may launch them, otherwise it takes the CPU
    /// path. CPU-only kernels are never certified.
    pub fn certifies(&self, kernels: &[GpuKernel]) -> bool {
        self.certified.contains_all(kernels)
    }

    /// The kernels the gate certified on this device.
    pub fn certified_kernels(&self) -> KernelSet {
        self.certified
    }

    fn backend_label(&self) -> &'static str {
        match (self.is_cuda_backend, self.execution_target) {
            (true, _) => "cuda",
            (false, OpenCLExecutionTarget::Gpu) => "opencl-gpu",
            (false, OpenCLExecutionTarget::Cpu) => "opencl-cpu",
        }
    }

    /// Run the bit-exact gate and return the kernels this device may serve.
    /// A kernel whose results differ from the CPU path in any bit (beyond
    /// the NaN and zero-sign rules of [`bits_match`]) is not certified and
    /// its call sites take the CPU path. A device that certifies nothing is
    /// rejected, as is one with device errors (a launch or transfer that
    /// fails).
    fn certify(&self) -> anyhow::Result<KernelSet> {
        let started = Instant::now();
        let mut report = GateReport::default();
        self.verify_reference_equivalence(&mut report)?;
        self.verify_accumulation_kernels(&mut report)?;
        self.verify_exp_port(&mut report)?;
        let mut certified = report.certified();
        let mut uncertified = KernelSet::default();
        for kernel in GpuKernel::ALL {
            if !certified.contains(kernel) {
                uncertified.insert(kernel);
            }
        }
        // The filter kernels call the exp port.
        if !certified.contains(GpuKernel::Exp) && certified.contains(GpuKernel::SynFilter) {
            report.fail(GpuKernel::SynFilter, "the exp port is not certified");
            certified = KernelSet(certified.0 & !GpuKernel::SynFilter.bit());
            uncertified.insert(GpuKernel::SynFilter);
        }
        nm_log!(
            "[compute.gate] backend={} certified={:?} uncertified={:?} core_pipeline={} elapsed_ms={:.1}",
            self.backend_label(),
            certified,
            uncertified,
            if certified.contains_all(&CORE_PIPELINE) {
                "device"
            } else {
                "cpu"
            },
            started.elapsed().as_secs_f64() * 1_000.0
        );
        for reason in &report.reasons {
            nm_log!(
                "[compute.gate] backend={} mismatch {}",
                self.backend_label(),
                reason
            );
        }
        if certified.is_empty() {
            anyhow::bail!(
                "the device is not bit-exact with the CPU for any kernel: {}",
                report.reasons.join("; ")
            );
        }
        Ok(certified)
    }

    /// The exp port against `libm::exp`, bit for bit, over 2^18 inputs:
    /// every IEEE edge case, the whole finite range by random bit patterns
    /// and the range the simulation uses (-750..710, where exp neither
    /// overflows nor flushes to zero) densely.
    fn verify_exp_port(&self, report: &mut GateReport) -> anyhow::Result<()> {
        const N: usize = 1 << 18;
        let mut rng = GateRng(0x5eed_e4b0_0000_0001);
        let mut inputs: Vec<f64> = GATE_EDGES.to_vec();
        inputs.extend([
            -745.1332191019411,
            709.782712893384,
            709.7827128933841,
            -708.3964185322641,
            0.5 * std::f64::consts::LN_2,
            1.5 * std::f64::consts::LN_2,
            // 2^-28 (exact).
            1.0 / 268_435_456.0,
            -1.0 / 268_435_456.0,
        ]);
        while inputs.len() < N {
            let x = if rng.next_u64().is_multiple_of(4) {
                f64::from_bits(rng.next_u64())
            } else {
                rng.uniform(-750.0, 710.0)
            };
            inputs.push(x);
        }
        let bytes = N * size_of::<f64>();
        let mut x_buf =
            unsafe { Buffer::create(&self.context, CL_MEM_READ_WRITE, bytes, ptr::null_mut()) }?;
        let y_buf =
            unsafe { Buffer::create(&self.context, CL_MEM_READ_WRITE, bytes, ptr::null_mut()) }?;
        let mut actual = vec![0.0f64; N];
        let n = N as i32;
        unsafe {
            self.queue
                .enqueue_write_buffer(&mut x_buf, CL_TRUE, 0, &inputs, &[])?;
            let kernel = self.kernel_exp_probe.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&x_buf)
                .set_arg(&y_buf)
                .set_arg(&n)
                .set_global_work_size(N)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&y_buf, CL_TRUE, 0, &mut actual, &[])?;
        }
        if let Some((index, (&x, &y))) = inputs
            .iter()
            .zip(actual.iter())
            .enumerate()
            .find(|(_, (x, y))| !bits_match(**y, libm::exp(**x)))
        {
            report.fail(
                GpuKernel::Exp,
                format!(
                    "exp({x:e}) at index {index}: device {y:e} ({:#018x}), libm {:e} ({:#018x})",
                    y.to_bits(),
                    libm::exp(x),
                    libm::exp(x).to_bits()
                ),
            );
        }
        report.ran(GpuKernel::Exp);
        Ok(())
    }

    /// A device buffer holding `data`.
    fn gate_upload<T: Copy + crate::gpu_api::GpuData + crate::gpu_api::CudaData>(
        &self,
        data: &[T],
    ) -> anyhow::Result<Buffer<T>> {
        let mut buffer = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                data.len().max(1) * size_of::<T>(),
                ptr::null_mut(),
            )
        }?;
        if !data.is_empty() {
            unsafe {
                self.queue
                    .enqueue_write_buffer(&mut buffer, CL_TRUE, 0, data, &[])?;
            }
        }
        Ok(buffer)
    }

    /// Every accumulation kernel against the sequential CPU sum of the same
    /// terms in the same order: a random dense matrix and random CSR rows
    /// (delays inside and outside the history, release masks, STP release
    /// factors with exact zeros; one weight in 16 an IEEE edge case). The
    /// sparse kernels add into a non-zero accumulator.
    fn verify_accumulation_kernels(&self, report: &mut GateReport) -> anyhow::Result<()> {
        const N_PRE: usize = 64;
        const N_POST: usize = 256;
        const HIST_LEN: usize = 4;
        let mut rng = GateRng(0x5eed_acc0_0000_0004);
        // Frame 0 of the history is the current spike vector.
        let spikes: Vec<i8> = (0..N_PRE * HIST_LEN)
            .map(|_| i8::from(rng.next_u64().is_multiple_of(3)))
            .collect();
        let rel: Vec<f64> = (0..N_PRE)
            .map(|i| if i % 5 == 0 { 0.0 } else { rng.value(0.0, 1.0) })
            .collect();
        let dense_w = rng.vector(N_PRE * N_POST, &[], -2.0, 2.0);
        let mut row_ptr = vec![0i32];
        let mut cols = Vec::new();
        let mut delays = Vec::new();
        for _ in 0..N_POST {
            for _ in 0..rng.next_u64() % 24 {
                cols.push((rng.next_u64() % N_PRE as u64) as i32);
                delays.push((rng.next_u64() % (HIST_LEN as u64 + 2)) as i32 - 1);
            }
            row_ptr.push(cols.len() as i32);
        }
        let nnz = cols.len();
        let sparse_w = rng.vector(nnz, &[], -2.0, 2.0);
        let mask: Vec<i8> = (0..nnz)
            .map(|_| i8::from(!rng.next_u64().is_multiple_of(4)))
            .collect();
        let initial = rng.vector(N_POST, &[], -1.0, 1.0);

        let dense_reference = |stp: bool| -> Vec<f64> {
            (0..N_POST)
                .map(|j| {
                    let mut acc = 0.0f64;
                    for i in 0..N_PRE {
                        let w = dense_w[j * N_PRE + i];
                        if stp {
                            if rel[i] != 0.0 {
                                acc += w * rel[i];
                            }
                        } else if spikes[i] != 0 {
                            acc += w;
                        }
                    }
                    acc
                })
                .collect()
        };
        let sparse_reference = |delayed: bool, release: bool, stp: bool| -> Vec<f64> {
            (0..N_POST)
                .map(|j| {
                    let mut acc = 0.0f64;
                    for k in row_ptr[j] as usize..row_ptr[j + 1] as usize {
                        let pre = cols[k] as usize;
                        let frame = if delayed { delays[k] } else { 0 };
                        if (release && mask[k] == 0)
                            || !(0..HIST_LEN as i32).contains(&frame)
                            || spikes[frame as usize * N_PRE + pre] == 0
                        {
                            continue;
                        }
                        acc += if stp {
                            sparse_w[k] * rel[pre]
                        } else {
                            sparse_w[k]
                        };
                    }
                    initial[j] + acc
                })
                .collect()
        };

        let spikes_buf = self.gate_upload(&spikes)?;
        let rel_buf = self.gate_upload(&rel)?;
        let dense_w_buf = self.gate_upload(&dense_w)?;
        let row_buf = self.gate_upload(&row_ptr)?;
        let col_buf = self.gate_upload(&cols)?;
        let delay_buf = self.gate_upload(&delays)?;
        let sparse_w_buf = self.gate_upload(&sparse_w)?;
        let mask_buf = self.gate_upload(&mask)?;
        let (n_pre, n_post, hist_len) = (N_PRE as i32, N_POST as i32, HIST_LEN as i32);
        let accumulate = 1i32;
        let variants: [(&str, Vec<f64>); 8] = [
            ("syn_acc_dense", dense_reference(false)),
            ("syn_acc_dense_stp", dense_reference(true)),
            ("syn_acc_sparse", sparse_reference(false, false, false)),
            ("syn_acc_sparse_stp", sparse_reference(false, false, true)),
            ("syn_acc_sparse_delay", sparse_reference(true, false, false)),
            (
                "syn_acc_sparse_delay_stp",
                sparse_reference(true, false, true),
            ),
            (
                "syn_acc_sparse_delay_release",
                sparse_reference(true, true, false),
            ),
            (
                "syn_acc_sparse_delay_release_stp",
                sparse_reference(true, true, true),
            ),
        ];
        for (name, expected) in variants {
            let acc_buf = self.gate_upload(&initial)?;
            unsafe {
                match name {
                    "syn_acc_dense" | "syn_acc_dense_stp" => {
                        let kernel = if name == "syn_acc_dense" {
                            self.kernel_syn_acc.lock().unwrap()
                        } else {
                            self.kernel_syn_acc_stp.lock().unwrap()
                        };
                        let launch = ExecuteKernel::new(&kernel).set_arg(&acc_buf);
                        let launch = if name == "syn_acc_dense" {
                            launch.set_arg(&spikes_buf)
                        } else {
                            launch.set_arg(&rel_buf)
                        };
                        launch
                            .set_arg(&dense_w_buf)
                            .set_arg(&n_pre)
                            .set_arg(&n_post)
                            .set_global_work_size(N_POST)
                            .enqueue_nd_range(&self.queue)?;
                    }
                    "syn_acc_sparse" | "syn_acc_sparse_stp" => {
                        let stp = name == "syn_acc_sparse_stp";
                        let kernel = if stp {
                            self.kernel_syn_acc_sparse_stp.lock().unwrap()
                        } else {
                            self.kernel_syn_acc_sparse.lock().unwrap()
                        };
                        let mut launch = ExecuteKernel::new(&kernel)
                            .set_arg(&acc_buf)
                            .set_arg(&spikes_buf);
                        if stp {
                            launch = launch.set_arg(&rel_buf);
                        }
                        launch
                            .set_arg(&row_buf)
                            .set_arg(&col_buf)
                            .set_arg(&sparse_w_buf)
                            .set_arg(&n_post)
                            .set_arg(&accumulate)
                            .set_global_work_size(N_POST)
                            .enqueue_nd_range(&self.queue)?;
                    }
                    _ => {
                        let stp = name.ends_with("_stp");
                        let release = name.contains("release");
                        let kernel = match (release, stp) {
                            (false, false) => self.kernel_syn_acc_sparse_delay.lock().unwrap(),
                            (false, true) => self.kernel_syn_acc_sparse_delay_stp.lock().unwrap(),
                            (true, false) => {
                                self.kernel_syn_acc_sparse_delay_release.lock().unwrap()
                            }
                            (true, true) => {
                                self.kernel_syn_acc_sparse_delay_release_stp.lock().unwrap()
                            }
                        };
                        let mut launch = ExecuteKernel::new(&kernel)
                            .set_arg(&acc_buf)
                            .set_arg(&spikes_buf);
                        if stp {
                            launch = launch.set_arg(&rel_buf);
                        }
                        if release {
                            launch = launch.set_arg(&mask_buf);
                        }
                        launch
                            .set_arg(&row_buf)
                            .set_arg(&col_buf)
                            .set_arg(&delay_buf)
                            .set_arg(&sparse_w_buf)
                            .set_arg(&n_post)
                            .set_arg(&hist_len)
                            .set_arg(&n_pre)
                            .set_arg(&accumulate)
                            .set_global_work_size(N_POST)
                            .enqueue_nd_range(&self.queue)?;
                    }
                }
            }
            let mut actual = vec![0.0f64; N_POST];
            unsafe {
                self.queue
                    .enqueue_read_buffer(&acc_buf, CL_TRUE, 0, &mut actual, &[])?;
            }
            if let Some((j, (&a, &e))) = actual
                .iter()
                .zip(expected.iter())
                .enumerate()
                .find(|(_, (a, e))| !bits_match(**a, **e))
            {
                report.fail(
                    GpuKernel::SynAccumulate,
                    format!("{name} post {j}: device {a:e}, cpu {e:e}"),
                );
                break;
            }
        }
        report.ran(GpuKernel::SynAccumulate);
        Ok(())
    }

    pub fn execution_target(&self) -> OpenCLExecutionTarget {
        self.execution_target
    }

    pub fn is_cuda_backend(&self) -> bool {
        self.is_cuda_backend
    }

    /// Execute bounded reference vectors on the selected device before it is
    /// allowed to service biological state.  A device that cannot reproduce
    /// the shared CPU transition is rejected and the caller falls back to the
    /// deterministic software path.  This is a certification gate, not a
    /// biological-validation claim.
    fn verify_reference_equivalence(&self, report: &mut GateReport) -> anyhow::Result<()> {
        // The hand-picked cases first, then deterministic random values with
        // one IEEE edge case in sixteen (GateRng).
        const N: usize = 1024;
        let mut rng = GateRng(0x5eed_a44e_0000_0002);
        let lif_v: [f64; N] = gate_array(rng.vector(N, &[0.0, 0.5, 1.5, -3.0], -5.0, 5.0));
        let lif_refr: [i32; N] = std::array::from_fn(|i| {
            if i < 4 {
                [0, 2, 0, 1][i]
            } else {
                (rng.next_u64() % 4) as i32
            }
        });
        let lif_current: [f64; N] = gate_array(rng.vector(N, &[2.0, 2.0, -0.25, 9.0], -20.0, 20.0));
        let mut v_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut refr_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<i32>(),
                ptr::null_mut(),
            )
        }?;
        let mut current_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                N * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let spk_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        'lif: for (decay, lif_params) in lif_gate_cases() {
            let mut actual_v = [0.0; N];
            let mut actual_refr = [0; N];
            let mut actual_spk = [0; N];
            unsafe {
                self.queue
                    .enqueue_write_buffer(&mut v_buf, CL_TRUE, 0, &lif_v, &[])?;
                self.queue
                    .enqueue_write_buffer(&mut refr_buf, CL_TRUE, 0, &lif_refr, &[])?;
                self.queue
                    .enqueue_write_buffer(&mut current_buf, CL_TRUE, 0, &lif_current, &[])?;
                let kernel = self.kernel_lif_step.lock().unwrap();
                ExecuteKernel::new(&kernel)
                    .set_arg(&v_buf)
                    .set_arg(&refr_buf)
                    .set_arg(&current_buf)
                    .set_arg(&decay)
                    .set_arg(&lif_params.v_th)
                    .set_arg(&lif_params.v_reset)
                    .set_arg(&(lif_params.refractory as i32))
                    .set_arg(&spk_buf)
                    .set_global_work_size(N)
                    .enqueue_nd_range(&self.queue)?;
                drop(kernel);
                self.queue
                    .enqueue_read_buffer(&v_buf, CL_TRUE, 0, &mut actual_v, &[])?;
                self.queue
                    .enqueue_read_buffer(&refr_buf, CL_TRUE, 0, &mut actual_refr, &[])?;
                self.queue
                    .enqueue_read_buffer(&spk_buf, CL_TRUE, 0, &mut actual_spk, &[])?;
            }
            for i in 0..N {
                let expected =
                    lif_transition(lif_v[i], lif_refr[i], lif_current[i], decay, lif_params);
                if !bits_match(actual_v[i], expected.voltage)
                    || actual_refr[i] != expected.refractory
                    || actual_spk[i] != expected.fired as i8
                {
                    report.fail(
                        GpuKernel::Lif,
                        format!(
                            "decay={decay:e} v_th={:e} v_reset={:e} refractory={} index {i}: v={:e} refr={} i={:e}: device v={:e}, cpu v={:e}",
                            lif_params.v_th,
                            lif_params.v_reset,
                            lif_params.refractory,
                            lif_v[i],
                            lif_refr[i],
                            lif_current[i],
                            actual_v[i],
                            expected.voltage
                        ),
                    );
                    break 'lif;
                }
            }
        }

        report.ran(GpuKernel::Lif);

        // Every preset at several time steps (the kernel takes a, b, c, d
        // and dt as arguments, so each combination is its own arithmetic).
        'izh: for preset in ["RS", "IB", "CH", "FS", "LTS", "RZ", "TC", "P"] {
            for dt in [1.0, 0.5, 0.1, 0.025, 2.0] {
                let izh_params = IzhikevichParams::from_preset(preset, dt);
                let izh_v: [f64; N] =
                    gate_array(rng.vector(N, &[f64::NAN, -65.0, 30.0, -80.0], -90.0, 40.0));
                let izh_u: [f64; N] =
                    gate_array(rng.vector(N, &[f64::INFINITY, -13.0, -12.0, -20.0], -30.0, 10.0));
                let izh_current: [f64; N] =
                    gate_array(rng.vector(N, &[0.0, 1_000.0, 0.0, -2.0], -50.0, 200.0));
                let mut izh_v_buf = unsafe {
                    Buffer::create(
                        &self.context,
                        CL_MEM_READ_WRITE,
                        N * size_of::<f64>(),
                        ptr::null_mut(),
                    )
                }?;
                let mut izh_u_buf = unsafe {
                    Buffer::create(
                        &self.context,
                        CL_MEM_READ_WRITE,
                        N * size_of::<f64>(),
                        ptr::null_mut(),
                    )
                }?;
                let mut izh_current_buf = unsafe {
                    Buffer::create(
                        &self.context,
                        CL_MEM_READ_ONLY,
                        N * size_of::<f64>(),
                        ptr::null_mut(),
                    )
                }?;
                let izh_spk_buf = unsafe {
                    Buffer::create(
                        &self.context,
                        CL_MEM_READ_WRITE,
                        N * size_of::<i8>(),
                        ptr::null_mut(),
                    )
                }?;
                unsafe {
                    self.queue
                        .enqueue_write_buffer(&mut izh_v_buf, CL_TRUE, 0, &izh_v, &[])?;
                    self.queue
                        .enqueue_write_buffer(&mut izh_u_buf, CL_TRUE, 0, &izh_u, &[])?;
                    self.queue.enqueue_write_buffer(
                        &mut izh_current_buf,
                        CL_TRUE,
                        0,
                        &izh_current,
                        &[],
                    )?;
                    let kernel = self.kernel_izh_step.lock().unwrap();
                    ExecuteKernel::new(&kernel)
                        .set_arg(&izh_v_buf)
                        .set_arg(&izh_u_buf)
                        .set_arg(&izh_current_buf)
                        .set_arg(&izh_params.dt)
                        .set_arg(&izh_params.recovery_time_constant_a)
                        .set_arg(&izh_params.recovery_sensitivity_b)
                        .set_arg(&izh_params.membrane_reset_potential_c)
                        .set_arg(&izh_params.recovery_increment_d)
                        .set_arg(&izh_params.v_th)
                        .set_arg(&izh_spk_buf)
                        .set_global_work_size(N)
                        .enqueue_nd_range(&self.queue)?;
                }
                let mut actual_izh_v = [0.0; N];
                let mut actual_izh_u = [0.0; N];
                let mut actual_izh_spk = [0; N];
                unsafe {
                    self.queue.enqueue_read_buffer(
                        &izh_v_buf,
                        CL_TRUE,
                        0,
                        &mut actual_izh_v,
                        &[],
                    )?;
                    self.queue.enqueue_read_buffer(
                        &izh_u_buf,
                        CL_TRUE,
                        0,
                        &mut actual_izh_u,
                        &[],
                    )?;
                    self.queue.enqueue_read_buffer(
                        &izh_spk_buf,
                        CL_TRUE,
                        0,
                        &mut actual_izh_spk,
                        &[],
                    )?;
                }
                for i in 0..N {
                    let expected = izh_transition(
                        izh_v[i],
                        izh_u[i],
                        izh_current[i],
                        izh_params,
                        0.0,
                        false,
                        0.0,
                        0.0,
                        0.0,
                        None,
                        0,
                    );
                    if !bits_match(actual_izh_v[i], expected.voltage)
                        || !bits_match(actual_izh_u[i], expected.recovery)
                        || actual_izh_spk[i] != expected.fired as i8
                    {
                        report.fail(
                            GpuKernel::Izhikevich,
                            format!(
                                "{preset} dt={dt} index {i}: device v={:e} u={:e}, cpu v={:e} u={:e}",
                                actual_izh_v[i], actual_izh_u[i], expected.voltage, expected.recovery
                            ),
                        );
                        break 'izh;
                    }
                }
            }
        }
        report.ran(GpuKernel::Izhikevich);

        // AARNN uses a separate transition kernel because adaptive threshold
        // and optional refractory state are biological state, not a cosmetic
        // Izhikevich label. aarnn_gate_cases runs every adaptive × refractory
        // branch combination; each compares the state the runner reads back
        // for that combination against the canonical CPU transition.
        let aarnn_v: [f64; N] =
            gate_array(rng.vector(N, &[-65.0, -62.0, f64::NAN, -80.0], -90.0, 40.0));
        let aarnn_u: [f64; N] =
            gate_array(rng.vector(N, &[-13.0, -12.0, f64::INFINITY, -20.0], -30.0, 10.0));
        let aarnn_current: [f64; N] =
            gate_array(rng.vector(N, &[1_000.0, 0.0, 0.0, -2.0], -50.0, 200.0));
        let aarnn_threshold: [f64; N] = gate_array(rng.vector(N, &[0.0, 3.0, 1.0, 0.0], 0.0, 5.0));
        let aarnn_refr: [i32; N] = std::array::from_fn(|i| {
            if i < 4 {
                [0, 2, 0, 1][i]
            } else {
                (rng.next_u64() % 4) as i32
            }
        });
        let mut aarnn_v_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut aarnn_u_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut aarnn_i_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                N * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut aarnn_threshold_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut aarnn_refr_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )
        }?;
        let aarnn_spk_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        'aarnn: for case in aarnn_gate_cases() {
            let p = case.params;
            let (adaptive, refractory) = (i32::from(case.adaptive), i32::from(case.refractory));
            let mut actual_aarnn_v = [0.0; N];
            let mut actual_aarnn_u = [0.0; N];
            let mut actual_aarnn_threshold = [0.0; N];
            let mut actual_aarnn_refr = [0i32; N];
            let mut actual_aarnn_spk = [0i8; N];
            unsafe {
                self.queue
                    .enqueue_write_buffer(&mut aarnn_v_buf, CL_TRUE, 0, &aarnn_v, &[])?;
                self.queue
                    .enqueue_write_buffer(&mut aarnn_u_buf, CL_TRUE, 0, &aarnn_u, &[])?;
                self.queue.enqueue_write_buffer(
                    &mut aarnn_i_buf,
                    CL_TRUE,
                    0,
                    &aarnn_current,
                    &[],
                )?;
                self.queue.enqueue_write_buffer(
                    &mut aarnn_threshold_buf,
                    CL_TRUE,
                    0,
                    &aarnn_threshold,
                    &[],
                )?;
                self.queue.enqueue_write_buffer(
                    &mut aarnn_refr_buf,
                    CL_TRUE,
                    0,
                    &aarnn_refr,
                    &[],
                )?;
                let kernel = self.kernel_aarnn_step.lock().unwrap();
                ExecuteKernel::new(&kernel)
                    .set_arg(&aarnn_v_buf)
                    .set_arg(&aarnn_u_buf)
                    .set_arg(&aarnn_i_buf)
                    .set_arg(&aarnn_threshold_buf)
                    .set_arg(&aarnn_refr_buf)
                    .set_arg(&p.dt)
                    .set_arg(&p.recovery_time_constant_a)
                    .set_arg(&p.recovery_sensitivity_b)
                    .set_arg(&p.membrane_reset_potential_c)
                    .set_arg(&p.recovery_increment_d)
                    .set_arg(&p.v_th)
                    .set_arg(&case.increment)
                    .set_arg(&case.min)
                    .set_arg(&case.max)
                    .set_arg(&adaptive)
                    .set_arg(&refractory)
                    .set_arg(&case.refractory_steps)
                    .set_arg(&aarnn_spk_buf)
                    .set_global_work_size(N)
                    .enqueue_nd_range(&self.queue)?;
                drop(kernel);
                self.queue.enqueue_read_buffer(
                    &aarnn_v_buf,
                    CL_TRUE,
                    0,
                    &mut actual_aarnn_v,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &aarnn_u_buf,
                    CL_TRUE,
                    0,
                    &mut actual_aarnn_u,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &aarnn_threshold_buf,
                    CL_TRUE,
                    0,
                    &mut actual_aarnn_threshold,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &aarnn_refr_buf,
                    CL_TRUE,
                    0,
                    &mut actual_aarnn_refr,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &aarnn_spk_buf,
                    CL_TRUE,
                    0,
                    &mut actual_aarnn_spk,
                    &[],
                )?;
            }
            for i in 0..N {
                // The runner passes no refractory state when the refractory
                // period is off. It writes the threshold and refractory
                // outputs back only while their branch is on, and the host
                // copies the device's back unconditionally: so a branch that
                // is off must leave its state exactly as it was.
                let expected = izh_transition(
                    aarnn_v[i],
                    aarnn_u[i],
                    aarnn_current[i],
                    p,
                    aarnn_threshold[i],
                    case.adaptive,
                    case.increment,
                    case.min,
                    case.max,
                    case.refractory.then_some(aarnn_refr[i]),
                    case.refractory_steps,
                );
                if !bits_match(actual_aarnn_v[i], expected.voltage)
                    || !bits_match(actual_aarnn_u[i], expected.recovery)
                    || !bits_match(
                        actual_aarnn_threshold[i],
                        if case.adaptive {
                            expected.threshold_offset
                        } else {
                            aarnn_threshold[i]
                        },
                    )
                    || actual_aarnn_refr[i]
                        != if case.refractory {
                            expected.refractory
                        } else {
                            aarnn_refr[i]
                        }
                    || actual_aarnn_spk[i] != expected.fired as i8
                {
                    report.fail(
                        GpuKernel::AarnnStep,
                        format!(
                            "{case:?} index {i}: device v={:e} u={:e} thr={:e}, cpu v={:e} u={:e} thr={:e}",
                            actual_aarnn_v[i],
                            actual_aarnn_u[i],
                            actual_aarnn_threshold[i],
                            expected.voltage,
                            expected.recovery,
                            expected.threshold_offset
                        ),
                    );
                    break 'aarnn;
                }
            }
        }
        report.ran(GpuKernel::AarnnStep);

        let pre: [i8; N] = std::array::from_fn(|i| {
            if i < 4 {
                [0, 1, 0, 1][i]
            } else {
                (rng.next_u64() % 2) as i8
            }
        });
        let mut pre_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                N * size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        let mut stp_u_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut stp_x_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let release_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                N * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let initial_u: [f64; N] = gate_array(rng.vector(N, &[0.2, 0.4, 0.1, 0.8], 0.0, 1.0));
        let initial_x: [f64; N] = gate_array(rng.vector(N, &[1.0, 0.7, 0.3, 0.9], 0.0, 1.0));
        'stp: for params in stp_gate_cases() {
            unsafe {
                self.queue
                    .enqueue_write_buffer(&mut pre_buf, CL_TRUE, 0, &pre, &[])?;
                self.queue
                    .enqueue_write_buffer(&mut stp_u_buf, CL_TRUE, 0, &initial_u, &[])?;
                self.queue
                    .enqueue_write_buffer(&mut stp_x_buf, CL_TRUE, 0, &initial_x, &[])?;
                let kernel = self.kernel_stp_update.lock().unwrap();
                ExecuteKernel::new(&kernel)
                    .set_arg(&stp_u_buf)
                    .set_arg(&stp_x_buf)
                    .set_arg(&pre_buf)
                    .set_arg(&release_buf)
                    .set_arg(&params.baseline_utilization)
                    .set_arg(&params.recovery_decay)
                    .set_arg(&params.facilitation_decay)
                    .set_global_work_size(N)
                    .enqueue_nd_range(&self.queue)?;
            }
            let mut actual_release = [0.0; N];
            let mut actual_pre = [0_i8; N];
            let mut actual_u = [0.0; N];
            let mut actual_x = [0.0; N];
            unsafe {
                self.queue.enqueue_read_buffer(
                    &release_buf,
                    CL_TRUE,
                    0,
                    &mut actual_release,
                    &[],
                )?;
                self.queue
                    .enqueue_read_buffer(&pre_buf, CL_TRUE, 0, &mut actual_pre, &[])?;
                self.queue
                    .enqueue_read_buffer(&stp_u_buf, CL_TRUE, 0, &mut actual_u, &[])?;
                self.queue
                    .enqueue_read_buffer(&stp_x_buf, CL_TRUE, 0, &mut actual_x, &[])?;
            }
            for i in 0..N {
                let mut expected_state = ShortTermPlasticityState {
                    utilization: initial_u[i],
                    available_resources: initial_x[i],
                };
                let expected = stp_step(&mut expected_state, pre[i] != 0, params);
                if !bits_match(actual_release[i], expected)
                    || !bits_match(actual_u[i], expected_state.utilization)
                    || !bits_match(actual_x[i], expected_state.available_resources)
                {
                    report.fail(
                    GpuKernel::StpUpdate,
                    format!(
                        "{params:?} index {}: pre={} device release={:.17e} u={:.17e} x={:.17e}, cpu release={:.17e} u={:.17e} x={:.17e}",
                        i,
                        actual_pre[i],
                        actual_release[i],
                        actual_u[i],
                        actual_x[i],
                        expected,
                        expected_state.utilization,
                        expected_state.available_resources
                    ),
                );
                    break 'stp;
                }
            }
        }
        report.ran(GpuKernel::StpUpdate);
        self.verify_auxiliary_kernel_equivalence(report)?;
        self.verify_full_aarnn_kernel_equivalence(report)?;
        Ok(())
    }

    fn verify_full_aarnn_kernel_equivalence(&self, report: &mut GateReport) -> anyhow::Result<()> {
        // Several probabilities, spreads (NaN included: the reference keeps
        // the base only when heterogeneity <= 0) and times, 4096 synapses each.
        'release: for (base, heterogeneity, time_step) in release_gate_cases() {
            let actual_release = self.release_decisions(base, heterogeneity, time_step, 4096)?;
            for (index, actual) in actual_release.iter().copied().enumerate() {
                let expected = release_draw(index, time_step)
                    <= release_probability(base, heterogeneity, Some(index), time_step);
                if actual != expected as i8 {
                    report.fail(
                        GpuKernel::ReleaseDecision,
                        format!(
                            "base={base} heterogeneity={heterogeneity} t={time_step} index {index}: device {actual}, cpu {}",
                            expected as i8
                        ),
                    );
                    break 'release;
                }
            }
        }

        report.ran(GpuKernel::ReleaseDecision);

        // Homeostasis against the runner's own CPU functions, 4096 cells per
        // case, the values drawn with IEEE edge cases mixed in.
        const CELLS: usize = 4096;
        let mut rng = GateRng(0x5eed_4011_0000_0006);
        'homeostasis: for (threshold_decay, rate_decay, target, gain) in [
            (0.91, 0.83, 0.7, 0.22),
            (1.0, 1.0, 0.0, 0.0),
            (0.0, 0.0, -1.0, 1.0e300),
            (0.999_9, 0.5, 1.0e-300, -0.5),
            (f64::MAX, 5.0e-324, f64::INFINITY, f64::MIN_POSITIVE),
            (-0.5, f64::NAN, 0.3, 2.0),
        ] {
            for (update_threshold, update_rate) in
                [(true, true), (true, false), (false, true), (false, false)]
            {
                let threshold = rng.vector(CELLS, &[0.5, -0.25, 1.25, 0.0], -3.0, 3.0);
                let rates = rng.vector(CELLS, &[0.1, 0.4, 1.0, 2.0], 0.0, 2.0);
                let spikes: Vec<i8> = (0..CELLS)
                    .map(|_| [0i8, 1, 0, -3, 0, 7][(rng.next_u64() % 6) as usize])
                    .collect();

                let (mut device_threshold, mut device_rates) = (threshold.clone(), rates.clone());
                self.homeostasis_decay(
                    &mut device_threshold,
                    &mut device_rates,
                    threshold_decay,
                    rate_decay,
                    update_threshold,
                    update_rate,
                )?;
                self.homeostasis_spikes(
                    &mut device_threshold,
                    &mut device_rates,
                    &spikes,
                    rate_decay,
                    target,
                    gain,
                    update_rate,
                )?;
                let (mut cpu_threshold, mut cpu_rates) = (threshold, rates);
                homeostasis_decay_reference(
                    &mut cpu_threshold,
                    &mut cpu_rates,
                    threshold_decay,
                    rate_decay,
                    update_threshold,
                    update_rate,
                );
                homeostasis_spikes_reference(
                    &mut cpu_threshold,
                    &mut cpu_rates,
                    &spikes,
                    rate_decay,
                    target,
                    gain,
                    update_rate,
                );
                for index in 0..CELLS {
                    if !bits_match(device_threshold[index], cpu_threshold[index])
                        || !bits_match(device_rates[index], cpu_rates[index])
                    {
                        report.fail(
                            GpuKernel::Homeostasis,
                            format!(
                                "decays=({threshold_decay:e},{rate_decay:e}) target={target:e} gain={gain:e} update=({update_threshold},{update_rate}) index {index}: device thr={:e} rate={:e}, cpu thr={:e} rate={:e}",
                                device_threshold[index],
                                device_rates[index],
                                cpu_threshold[index],
                                cpu_rates[index]
                            ),
                        );
                        break 'homeostasis;
                    }
                }
            }
        }
        report.ran(GpuKernel::Homeostasis);

        let mut state = [0.8f64, 1.2, 0.4, 0.1];
        let targets = [1.4, 0.7, 1.1];
        let decay = 0.13;
        let resonance_decay = 0.27;
        let resonance_target = 0.65;
        let mut expected_state = state;
        for index in 0..3 {
            expected_state[index] = expected_state[index] * (1.0 - decay) + targets[index] * decay;
        }
        expected_state[3] =
            expected_state[3] * (1.0 - resonance_decay) + resonance_target * resonance_decay;
        self.neuromodulation_step(
            &mut state,
            targets,
            decay,
            resonance_decay,
            resonance_target,
        )?;
        for index in 0..4 {
            if !bits_match(state[index], expected_state[index]) {
                // Informational: neuromodulation stays on the CPU.
                report.fail(
                    GpuKernel::Neuromodulation,
                    format!(
                        "index {index}: device {:e}, cpu {:e}",
                        state[index], expected_state[index]
                    ),
                );
                break;
            }
        }

        // Growth eligibility, against its CPU rule, with edge cases (a NaN
        // rate or time is never eligible).
        'growth: for (saturation, cooldown) in [
            (0.75, 3.0),
            (0.0, 0.0),
            (-0.0, f64::INFINITY),
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (5.0e-324, -1.0),
        ] {
            let firing_rate = rng.vector(CELLS, &[0.1, 0.8, 0.9, 0.2, 0.75], -1.0, 2.0);
            let since_growth = rng.vector(CELLS, &[4.0, 1.0, 6.0, 9.0, 3.0], -2.0, 10.0);
            let candidates =
                self.growth_candidates(&firing_rate, &since_growth, saturation, cooldown)?;
            for index in 0..CELLS {
                let expected = growth_candidate_reference(
                    firing_rate[index],
                    since_growth[index],
                    saturation,
                    cooldown,
                );
                if candidates.get(index).copied() != Some(expected) {
                    report.fail(
                        GpuKernel::GrowthCandidates,
                        format!(
                            "saturation={saturation:e} cooldown={cooldown:e} index {index}: rate={:e} since={:e} device {:?}, cpu {expected}",
                            firing_rate[index],
                            since_growth[index],
                            candidates.get(index)
                        ),
                    );
                    break 'growth;
                }
            }
        }
        report.ran(GpuKernel::GrowthCandidates);
        Ok(())
    }

    /// The plasticity kernel against [`apply_matrix_plasticity`], the
    /// runner's own CPU path, bit for bit: every rule, signed, non-negative
    /// (the structural rule), inverted and unbounded clamps, tiny, huge and
    /// negative learning rates, and weights and traces drawn with IEEE edge
    /// cases (NaN, infinities, signed zeros, subnormals, extremes) mixed in.
    fn verify_plasticity_kernel(&self, report: &mut GateReport) -> anyhow::Result<()> {
        const N_PRE: usize = 23;
        const N_POST: usize = 19;
        let mut rng = GateRng(0x5eed_91a5_0000_0005);
        let weight_cases = [
            0.0,
            -0.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            5.0e-324,
            -5.0e-324,
            f64::MAX,
            -f64::MAX,
            1.0e-7,
            -0.3,
            0.9,
            0.2,
            -0.3,
            0.4,
            0.5,
        ];
        for rule in [
            PlasticityRule::Stdp,
            PlasticityRule::Hebb,
            PlasticityRule::Oja,
        ] {
            for (w_min, w_max) in [
                (0.0, 0.5),
                (0.0, 1.0),
                (-1.0, 1.0),
                (-0.25, 0.75),
                (0.2, 0.1),
                (0.0, f64::MAX),
            ] {
                for eta in [0.1, 0.01, 1.0e300, -0.2, 5.0e-324] {
                    let weights = rng.vector(N_PRE * N_POST, &weight_cases, -1.5, 1.5);
                    let x_pre = rng.vector(
                        N_PRE,
                        &[0.4, 0.2, f64::NAN, f64::INFINITY, -0.0, 5.0e-324],
                        -2.0,
                        2.0,
                    );
                    let x_post = rng.vector(
                        N_POST,
                        &[0.1, 0.3, f64::NEG_INFINITY, 0.0, f64::MAX],
                        -2.0,
                        2.0,
                    );
                    // Any nonzero byte is a spike.
                    let mut spikes = |n: usize| -> Vec<i8> {
                        (0..n)
                            .map(|_| [0i8, 1, 0, -3, 1, 7][(rng.next_u64() % 6) as usize])
                            .collect()
                    };
                    let pre = spikes(N_PRE);
                    let post = spikes(N_POST);
                    let actual = self.plasticity_update(
                        &weights, N_PRE, N_POST, &pre, &post, &x_pre, &x_post, eta, w_min, w_max,
                        rule,
                    )?;
                    let mut expected = ndarray::Array2::from_shape_vec((N_POST, N_PRE), weights)?;
                    let flags = |s: &[i8]| -> Vec<f64> {
                        s.iter().map(|&v| if v != 0 { 1.0 } else { 0.0 }).collect()
                    };
                    let terms = PlasticityTerms {
                        pre: flags(&pre),
                        pre_trace: x_pre,
                        post: flags(&post),
                        post_trace: x_post,
                        row_learns: None,
                        col_learns: None,
                    };
                    apply_matrix_plasticity(&mut expected, &terms, rule, eta, w_min, w_max, false);
                    if let Some((index, (a, e))) = actual
                        .iter()
                        .zip(expected.iter())
                        .enumerate()
                        .find(|(_, (a, e))| !bits_match(**a, **e))
                    {
                        report.fail(
                            GpuKernel::Plasticity,
                            format!(
                                "{rule:?} w=[{w_min:e},{w_max:e}] eta={eta:e} index {index}: device {a:.17e}, cpu {e:.17e}"
                            ),
                        );
                        report.ran(GpuKernel::Plasticity);
                        return Ok(());
                    }
                }
            }
        }
        report.ran(GpuKernel::Plasticity);
        Ok(())
    }

    /// One launch of the plasticity kernel on a copy of `weights`
    /// (`n_post` rows of `n_pre`).
    #[allow(clippy::too_many_arguments)]
    fn plasticity_update(
        &self,
        weights: &[f64],
        n_pre: usize,
        n_post: usize,
        pre: &[i8],
        post: &[i8],
        x_pre: &[f64],
        x_post: &[f64],
        eta: f64,
        w_min: f64,
        w_max: f64,
        rule: PlasticityRule,
    ) -> anyhow::Result<Vec<f64>> {
        anyhow::ensure!(
            n_pre > 0
                && n_post > 0
                && weights.len() == n_pre * n_post
                && pre.len() == n_pre
                && x_pre.len() == n_pre
                && post.len() == n_post
                && x_post.len() == n_post,
            "plasticity_update: shapes do not match"
        );
        let mut w_buf = unsafe {
            Buffer::<f64>::create(
                &self.context,
                CL_MEM_READ_WRITE,
                std::mem::size_of_val(weights),
                ptr::null_mut(),
            )
        }?;
        let mut pre_buf = unsafe {
            Buffer::<i8>::create(&self.context, CL_MEM_READ_ONLY, n_pre, ptr::null_mut())
        }?;
        let mut post_buf = unsafe {
            Buffer::<i8>::create(&self.context, CL_MEM_READ_ONLY, n_post, ptr::null_mut())
        }?;
        let mut x_pre_buf = unsafe {
            Buffer::<f64>::create(
                &self.context,
                CL_MEM_READ_ONLY,
                n_pre * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut x_post_buf = unsafe {
            Buffer::<f64>::create(
                &self.context,
                CL_MEM_READ_ONLY,
                n_post * size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let rule_id: i32 = match rule {
            PlasticityRule::Stdp => 0,
            PlasticityRule::Hebb => 1,
            PlasticityRule::Oja => 2,
        };
        let mut actual = weights.to_vec();
        unsafe {
            self.queue
                .enqueue_write_buffer(&mut w_buf, CL_TRUE, 0, weights, &[])?;
            self.queue
                .enqueue_write_buffer(&mut pre_buf, CL_TRUE, 0, pre, &[])?;
            self.queue
                .enqueue_write_buffer(&mut post_buf, CL_TRUE, 0, post, &[])?;
            self.queue
                .enqueue_write_buffer(&mut x_pre_buf, CL_TRUE, 0, x_pre, &[])?;
            self.queue
                .enqueue_write_buffer(&mut x_post_buf, CL_TRUE, 0, x_post, &[])?;
            let kernel = self.kernel_plasticity_update.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&w_buf)
                .set_arg(&pre_buf)
                .set_arg(&post_buf)
                .set_arg(&x_pre_buf)
                .set_arg(&x_post_buf)
                .set_arg(&eta)
                .set_arg(&w_min)
                .set_arg(&w_max)
                .set_arg(&(n_pre as i32))
                .set_arg(&(n_post as i32))
                .set_arg(&rule_id)
                .set_global_work_sizes(&[n_post, n_pre])
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&w_buf, CL_TRUE, 0, &mut actual, &[])?;
        }
        Ok(actual)
    }

    /// Verify the device stages that surround the AARNN membrane transition.
    ///
    /// These checks deliberately use the same small, ordered vectors as the
    /// reference implementation.  Device kernels cover delayed accumulation,
    /// filtering, STP, plasticity, morphology energy, release decisions,
    /// adaptive/homeostatic state, neuromodulation and growth eligibility.
    /// Structural topology publication and event ordering remain CPU commit
    /// boundaries by design.  A failed check rejects the device at construction
    /// time, so a production run cannot silently mix an unverified kernel into
    /// an AARNN transition.
    fn verify_auxiliary_kernel_equivalence(&self, report: &mut GateReport) -> anyhow::Result<()> {
        const N_POST: usize = 2;
        const N_PRE: usize = 3;
        const HIST_LEN: usize = 3;

        let history: [i8; HIST_LEN * N_PRE] = [1, 0, 1, 0, 1, 0, 1, 1, 0];
        let row_ptr = [0i32, 2, 3];
        let col_indices = [0i32, 1, 2];
        let delays = [0i32, 1, 2];
        let weights = [0.5f64, -0.25, 0.75];
        let mut acc = [0.0f64; N_POST];
        let mut history_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                history.len() * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        let mut row_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                row_ptr.len() * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )
        }?;
        let mut col_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                col_indices.len() * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )
        }?;
        let mut delay_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                delays.len() * std::mem::size_of::<i32>(),
                ptr::null_mut(),
            )
        }?;
        let mut weight_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                weights.len() * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut acc_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                acc.len() * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        unsafe {
            self.queue
                .enqueue_write_buffer(&mut history_buf, CL_TRUE, 0, &history, &[])?;
            self.queue
                .enqueue_write_buffer(&mut row_buf, CL_TRUE, 0, &row_ptr, &[])?;
            self.queue
                .enqueue_write_buffer(&mut col_buf, CL_TRUE, 0, &col_indices, &[])?;
            self.queue
                .enqueue_write_buffer(&mut delay_buf, CL_TRUE, 0, &delays, &[])?;
            self.queue
                .enqueue_write_buffer(&mut weight_buf, CL_TRUE, 0, &weights, &[])?;
            let kernel = self.kernel_syn_acc_sparse_delay.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&acc_buf)
                .set_arg(&history_buf)
                .set_arg(&row_buf)
                .set_arg(&col_buf)
                .set_arg(&delay_buf)
                .set_arg(&weight_buf)
                .set_arg(&(N_POST as i32))
                .set_arg(&(HIST_LEN as i32))
                .set_arg(&(N_PRE as i32))
                .set_arg(&0i32)
                .set_global_work_size(N_POST)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&acc_buf, CL_TRUE, 0, &mut acc, &[])?;
        }
        let expected_delay = [0.25, 0.0];
        for (index, (&actual, &expected)) in acc.iter().zip(expected_delay.iter()).enumerate() {
            if !bits_match(actual, expected) {
                report.fail(
                    GpuKernel::SynAccumulate,
                    format!(
                        "delayed accumulation index {index}: device {actual:e}, cpu {expected:e}"
                    ),
                );
                break;
            }
        }

        // Synaptic filter under both NMDA gate forms, against the CPU
        // reference: the legacy input sigmoid and the Mg2+ block (the
        // default), at rest, depolarised and above the NMDA reversal.
        // 4096 neurons: the hand-picked cases first, then random states and
        // inputs with IEEE edge cases (GateRng), for every case in
        // syn_filter_gate_cases (gains other than 1 exercise the order of
        // the two gain multiplications).
        const FILTER_N: usize = 4096;
        let mut rng = GateRng(0x5eed_f117_0000_0003);
        let filter_i0 = rng.vector(FILTER_N, &[2.0, -1.0, 1.5], -5.0, 5.0);
        let filter_ampa0 = rng.vector(FILTER_N, &[0.1, 0.2, 0.15], 0.0, 2.0);
        let filter_nmda0 = rng.vector(FILTER_N, &[0.3, 0.4, 0.5], 0.0, 2.0);
        let filter_gaba0 = rng.vector(FILTER_N, &[0.5, 0.6, 0.05], 0.0, 2.0);
        let filter_vmem = rng.vector(FILTER_N, &[-60.0, -20.0, 12.0], -100.0, 50.0);
        let filter_len = filter_i0.len();
        let filter_bytes = filter_len * std::mem::size_of::<f64>();
        'filter: for (gate, filter_params) in syn_filter_gate_cases() {
            let gate_args = gate.device_args();
            let mut filter_i = filter_i0.clone();
            let mut filter_ampa = filter_ampa0.clone();
            let mut filter_nmda = filter_nmda0.clone();
            let mut filter_gaba = filter_gaba0.clone();
            let mut filter_i_buf = unsafe {
                Buffer::create(
                    &self.context,
                    CL_MEM_READ_WRITE,
                    filter_bytes,
                    ptr::null_mut(),
                )
            }?;
            let mut filter_ampa_buf = unsafe {
                Buffer::create(
                    &self.context,
                    CL_MEM_READ_WRITE,
                    filter_bytes,
                    ptr::null_mut(),
                )
            }?;
            let mut filter_nmda_buf = unsafe {
                Buffer::create(
                    &self.context,
                    CL_MEM_READ_WRITE,
                    filter_bytes,
                    ptr::null_mut(),
                )
            }?;
            let mut filter_gaba_buf = unsafe {
                Buffer::create(
                    &self.context,
                    CL_MEM_READ_WRITE,
                    filter_bytes,
                    ptr::null_mut(),
                )
            }?;
            let mut filter_vmem_buf = unsafe {
                Buffer::create(
                    &self.context,
                    CL_MEM_READ_ONLY,
                    filter_bytes,
                    ptr::null_mut(),
                )
            }?;
            unsafe {
                self.queue
                    .enqueue_write_buffer(&mut filter_i_buf, CL_TRUE, 0, &filter_i, &[])?;
                self.queue.enqueue_write_buffer(
                    &mut filter_ampa_buf,
                    CL_TRUE,
                    0,
                    &filter_ampa,
                    &[],
                )?;
                self.queue.enqueue_write_buffer(
                    &mut filter_nmda_buf,
                    CL_TRUE,
                    0,
                    &filter_nmda,
                    &[],
                )?;
                self.queue.enqueue_write_buffer(
                    &mut filter_gaba_buf,
                    CL_TRUE,
                    0,
                    &filter_gaba,
                    &[],
                )?;
                self.queue.enqueue_write_buffer(
                    &mut filter_vmem_buf,
                    CL_TRUE,
                    0,
                    &filter_vmem,
                    &[],
                )?;
                let kernel = self.kernel_syn_filter.lock().unwrap();
                ExecuteKernel::new(&kernel)
                    .set_arg(&filter_i_buf)
                    .set_arg(&filter_ampa_buf)
                    .set_arg(&filter_nmda_buf)
                    .set_arg(&filter_gaba_buf)
                    .set_arg(&filter_vmem_buf)
                    .set_nmda_gate_args(&gate_args)
                    .set_arg(&filter_params.decay_ampa)
                    .set_arg(&filter_params.decay_nmda)
                    .set_arg(&filter_params.decay_gaba)
                    .set_arg(&filter_params.nmda_ratio)
                    .set_arg(&filter_params.synaptic_gain)
                    .set_arg(&filter_params.neuromod_excitability_gain)
                    .set_global_work_size(filter_len)
                    .enqueue_nd_range(&self.queue)?;
                self.queue
                    .enqueue_read_buffer(&filter_i_buf, CL_TRUE, 0, &mut filter_i, &[])?;
                self.queue.enqueue_read_buffer(
                    &filter_ampa_buf,
                    CL_TRUE,
                    0,
                    &mut filter_ampa,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &filter_nmda_buf,
                    CL_TRUE,
                    0,
                    &mut filter_nmda,
                    &[],
                )?;
                self.queue.enqueue_read_buffer(
                    &filter_gaba_buf,
                    CL_TRUE,
                    0,
                    &mut filter_gaba,
                    &[],
                )?;
            }
            let mut ref_ampa = Array1::from(filter_ampa0.clone());
            let mut ref_nmda = Array1::from(filter_nmda0.clone());
            let mut ref_gaba = Array1::from(filter_gaba0.clone());
            let ref_i = apply_synaptic_filter(
                &Array1::from(filter_i0.clone()),
                &mut ref_ampa,
                &mut ref_nmda,
                &mut ref_gaba,
                Some(&Array1::from(filter_vmem.clone())),
                gate,
                |_| filter_params,
            );
            for index in 0..filter_len {
                let actual = [
                    filter_ampa[index],
                    filter_nmda[index],
                    filter_gaba[index],
                    filter_i[index],
                ];
                let expected = [
                    ref_ampa[index],
                    ref_nmda[index],
                    ref_gaba[index],
                    ref_i[index],
                ];
                if actual
                    .iter()
                    .zip(expected.iter())
                    .any(|(a, e)| !bits_match(*a, *e))
                {
                    report.fail(
                        GpuKernel::SynFilter,
                        format!(
                            "({gate:?}, {filter_params:?}) index {index}: i={:e} vmem={:e}: device={actual:.17?} cpu={expected:.17?}",
                            filter_i0[index], filter_vmem[index]
                        ),
                    );
                    break 'filter;
                }
            }
        }
        report.ran(GpuKernel::SynFilter);

        self.verify_plasticity_kernel(report)?;

        let points = [[0.0f32, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]];
        let syn_sites = [[0.1f32, 0.0, 0.0, 0.0], [0.0, 0.5, 0.0, 0.0]];
        let syn_stimuli = [2.0f32, -1.0];
        let radius_sq = 1.0f32;
        let kernel_k = 0.5f32;
        let mut energies = [0.0f32; 2];
        let mut points_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                points.len() * std::mem::size_of::<[f32; 4]>(),
                ptr::null_mut(),
            )
        }?;
        let mut syn_sites_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                syn_sites.len() * std::mem::size_of::<[f32; 4]>(),
                ptr::null_mut(),
            )
        }?;
        let mut syn_stimuli_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                syn_stimuli.len() * std::mem::size_of::<f32>(),
                ptr::null_mut(),
            )
        }?;
        let mut energies_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                energies.len() * std::mem::size_of::<f32>(),
                ptr::null_mut(),
            )
        }?;
        unsafe {
            self.queue
                .enqueue_write_buffer(&mut points_buf, CL_TRUE, 0, &points, &[])?;
            self.queue
                .enqueue_write_buffer(&mut syn_sites_buf, CL_TRUE, 0, &syn_sites, &[])?;
            self.queue
                .enqueue_write_buffer(&mut syn_stimuli_buf, CL_TRUE, 0, &syn_stimuli, &[])?;
            let kernel = self.kernel_morpho_energy.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&points_buf)
                .set_arg(&syn_sites_buf)
                .set_arg(&syn_stimuli_buf)
                .set_arg(&energies_buf)
                .set_arg(&2i32)
                .set_arg(&radius_sq)
                .set_arg(&kernel_k)
                .set_global_work_size(points.len())
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&energies_buf, CL_TRUE, 0, &mut energies, &[])?;
        }
        let expected_energy = [
            2.0 / (1.0 + 0.5 * 0.1 * 0.1) - 1.0 / (1.0 + 0.5 * 0.5 * 0.5),
            2.0 / (1.0 + 0.5 * 0.9 * 0.9),
        ];
        for (index, (&actual, &expected)) in energies.iter().zip(expected_energy.iter()).enumerate()
        {
            if (actual as f64 - expected).abs() > 2.0e-6 {
                // Informational: morphology energy stays on the CPU.
                report.fail(
                    GpuKernel::MorphoEnergy,
                    format!("index {index}: device {actual:e}, reference {expected:e}"),
                );
                break;
            }
        }
        Ok(())
    }

    /// Run deterministic per-synapse release decisions on the certified device.
    /// The returned byte vector is safe to use as an event-admission mask; no
    /// topology or event ordering state is mutated by this method.
    /// Run one complete matrix plasticity transaction and return staged device
    /// weights.  The caller publishes the returned vector only after the read
    /// succeeds, so a launch or transfer error leaves the authoritative host
    /// matrix unchanged and can be replayed by the CPU reference path.
    pub fn plasticity_update_matrix(
        &self,
        weights: &mut Buffer<f64>,
        pre_spikes: &mut Buffer<i8>,
        post_spikes: &mut Buffer<i8>,
        pre_trace: &mut Buffer<f64>,
        post_trace: &mut Buffer<f64>,
        pre_spikes_host: &[i8],
        post_spikes_host: &[i8],
        pre_trace_host: &[f64],
        post_trace_host: &[f64],
        eta: f64,
        w_min: f64,
        w_max: f64,
        n_pre: usize,
        n_post: usize,
        rule: i32,
    ) -> anyhow::Result<Vec<f64>> {
        if pre_spikes_host.len() != n_pre
            || post_spikes_host.len() != n_post
            || pre_trace_host.len() != n_pre
            || post_trace_host.len() != n_post
        {
            anyhow::bail!(
                "plasticity buffer shape mismatch: pre={}/{} post={}/{} pre_trace={}/{} post_trace={}/{}",
                pre_spikes_host.len(),
                n_pre,
                post_spikes_host.len(),
                n_post,
                pre_trace_host.len(),
                n_pre,
                post_trace_host.len(),
                n_post
            );
        }
        let weight_count = n_pre.saturating_mul(n_post);
        let mut staged_weights = vec![0.0; weight_count];
        unsafe {
            self.queue
                .enqueue_write_buffer(pre_spikes, CL_TRUE, 0, pre_spikes_host, &[])?;
            self.queue
                .enqueue_write_buffer(post_spikes, CL_TRUE, 0, post_spikes_host, &[])?;
            self.queue
                .enqueue_write_buffer(pre_trace, CL_TRUE, 0, pre_trace_host, &[])?;
            self.queue
                .enqueue_write_buffer(post_trace, CL_TRUE, 0, post_trace_host, &[])?;
            let kernel = self.kernel_plasticity_update.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&mut *weights)
                .set_arg(pre_spikes)
                .set_arg(post_spikes)
                .set_arg(pre_trace)
                .set_arg(post_trace)
                .set_arg(&eta)
                .set_arg(&w_min)
                .set_arg(&w_max)
                .set_arg(&(n_pre as i32))
                .set_arg(&(n_post as i32))
                .set_arg(&rule)
                .set_global_work_sizes(&[n_post, n_pre])
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(weights, CL_TRUE, 0, &mut staged_weights, &[])?;
        }
        Ok(staged_weights)
    }

    pub fn release_decisions(
        &self,
        base_probability: f32,
        heterogeneity: f32,
        time_step: u64,
        synapse_count: usize,
    ) -> anyhow::Result<Vec<i8>> {
        if synapse_count == 0 {
            return Ok(Vec::new());
        }
        let mut decisions = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                synapse_count * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        unsafe {
            let kernel = self.kernel_release_decision.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&mut decisions)
                .set_arg(&base_probability)
                .set_arg(&heterogeneity)
                .set_arg(&(time_step as u32 as i32))
                .set_arg(&((time_step >> 32) as u32 as i32))
                .set_arg(&(synapse_count as i32))
                .set_global_work_size(synapse_count)
                .enqueue_nd_range(&self.queue)?;
        }
        let mut out = vec![0i8; synapse_count];
        unsafe {
            self.queue
                .enqueue_read_buffer(&decisions, CL_TRUE, 0, &mut out, &[])?;
        }
        Ok(out)
    }

    /// Apply the pre-neuron adaptive-threshold/homeostatic decay phase on the
    /// device.  The slices are read back before returning, making the call a
    /// transactional stage with a straightforward CPU fallback.
    pub fn homeostasis_decay(
        &self,
        threshold_offset: &mut [f64],
        rate_ema: &mut [f64],
        threshold_decay: f64,
        homeostasis_decay: f64,
        update_threshold: bool,
        update_rate: bool,
    ) -> anyhow::Result<()> {
        let count = threshold_offset.len().min(rate_ema.len());
        if count == 0 {
            return Ok(());
        }
        let mut threshold_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut rate_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut next_threshold = vec![0.0; count];
        let mut next_rate = vec![0.0; count];
        unsafe {
            self.queue.enqueue_write_buffer(
                &mut threshold_buf,
                CL_TRUE,
                0,
                &threshold_offset[..count],
                &[],
            )?;
            self.queue
                .enqueue_write_buffer(&mut rate_buf, CL_TRUE, 0, &rate_ema[..count], &[])?;
            let kernel = self.kernel_homeostasis_decay.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&mut threshold_buf)
                .set_arg(&mut rate_buf)
                .set_arg(&threshold_decay)
                .set_arg(&homeostasis_decay)
                .set_arg(&(update_threshold as i32))
                .set_arg(&(update_rate as i32))
                .set_arg(&(count as i32))
                .set_global_work_size(count)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&threshold_buf, CL_TRUE, 0, &mut next_threshold, &[])?;
            self.queue
                .enqueue_read_buffer(&rate_buf, CL_TRUE, 0, &mut next_rate, &[])?;
        }
        threshold_offset[..count].copy_from_slice(&next_threshold);
        rate_ema[..count].copy_from_slice(&next_rate);
        Ok(())
    }

    /// Apply the post-neuron spike/rate homeostatic phase on the device.
    pub fn homeostasis_spikes(
        &self,
        threshold_offset: &mut [f64],
        rate_ema: &mut [f64],
        spikes: &[i8],
        homeostasis_decay: f64,
        target_rate: f64,
        gain: f64,
        update_rate: bool,
    ) -> anyhow::Result<()> {
        let count = threshold_offset.len().min(rate_ema.len()).min(spikes.len());
        if count == 0 {
            return Ok(());
        }
        let mut threshold_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut rate_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut spike_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                count * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        let mut next_threshold = vec![0.0; count];
        let mut next_rate = vec![0.0; count];
        unsafe {
            self.queue.enqueue_write_buffer(
                &mut threshold_buf,
                CL_TRUE,
                0,
                &threshold_offset[..count],
                &[],
            )?;
            self.queue
                .enqueue_write_buffer(&mut rate_buf, CL_TRUE, 0, &rate_ema[..count], &[])?;
            self.queue
                .enqueue_write_buffer(&mut spike_buf, CL_TRUE, 0, &spikes[..count], &[])?;
            let kernel = self.kernel_homeostasis_spikes.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&mut threshold_buf)
                .set_arg(&mut rate_buf)
                .set_arg(&spike_buf)
                .set_arg(&homeostasis_decay)
                .set_arg(&target_rate)
                .set_arg(&gain)
                .set_arg(&(update_rate as i32))
                .set_arg(&(count as i32))
                .set_global_work_size(count)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&threshold_buf, CL_TRUE, 0, &mut next_threshold, &[])?;
            self.queue
                .enqueue_read_buffer(&rate_buf, CL_TRUE, 0, &mut next_rate, &[])?;
        }
        threshold_offset[..count].copy_from_slice(&next_threshold);
        rate_ema[..count].copy_from_slice(&next_rate);
        Ok(())
    }

    /// Apply one deterministic neuromodulator/resonance EMA transition.
    pub fn neuromodulation_step(
        &self,
        state: &mut [f64; 4],
        targets: [f64; 3],
        decay: f64,
        resonance_decay: f64,
        resonance_target: f64,
    ) -> anyhow::Result<()> {
        let mut state_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                state.len() * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut targets_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                targets.len() * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut next_state = [0.0; 4];
        unsafe {
            self.queue
                .enqueue_write_buffer(&mut state_buf, CL_TRUE, 0, state, &[])?;
            self.queue
                .enqueue_write_buffer(&mut targets_buf, CL_TRUE, 0, &targets, &[])?;
            let kernel = self.kernel_neuromodulation.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&mut state_buf)
                .set_arg(&targets_buf)
                .set_arg(&decay)
                .set_arg(&resonance_decay)
                .set_arg(&resonance_target)
                .set_global_work_size(1)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&state_buf, CL_TRUE, 0, &mut next_state, &[])?;
        }
        *state = next_state;
        Ok(())
    }

    /// Evaluate growth eligibility in parallel.  The CPU remains responsible
    /// for selecting the canonical first candidate and publishing topology
    /// generations, so this cannot reorder or partially apply growth.
    pub fn growth_candidates(
        &self,
        firing_rate: &[f64],
        since_growth: &[f64],
        saturation_threshold: f64,
        cooldown: f64,
    ) -> anyhow::Result<Vec<i8>> {
        let count = firing_rate.len().min(since_growth.len());
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut rate_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut since_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_ONLY,
                count * std::mem::size_of::<f64>(),
                ptr::null_mut(),
            )
        }?;
        let mut candidates_buf = unsafe {
            Buffer::create(
                &self.context,
                CL_MEM_READ_WRITE,
                count * std::mem::size_of::<i8>(),
                ptr::null_mut(),
            )
        }?;
        unsafe {
            self.queue.enqueue_write_buffer(
                &mut rate_buf,
                CL_TRUE,
                0,
                &firing_rate[..count],
                &[],
            )?;
            self.queue.enqueue_write_buffer(
                &mut since_buf,
                CL_TRUE,
                0,
                &since_growth[..count],
                &[],
            )?;
            let kernel = self.kernel_growth_candidates.lock().unwrap();
            ExecuteKernel::new(&kernel)
                .set_arg(&rate_buf)
                .set_arg(&since_buf)
                .set_arg(&mut candidates_buf)
                .set_arg(&saturation_threshold)
                .set_arg(&cooldown)
                .set_arg(&(count as i32))
                .set_global_work_size(count)
                .enqueue_nd_range(&self.queue)?;
        }
        let mut candidates = vec![0i8; count];
        unsafe {
            self.queue
                .enqueue_read_buffer(&candidates_buf, CL_TRUE, 0, &mut candidates, &[])?;
        }
        Ok(candidates)
    }
}

#[cfg(test)]
mod tests {
    use super::OpenCLManager;

    /// Hardware CI opts in explicitly; ordinary tests remain deterministic on
    /// hosts without an OpenCL platform.  The production constructor always
    /// runs this gate, so this test exercises the same path when a device is
    /// available.
    #[test]
    fn hardware_reference_gate_is_opt_in() {
        if std::env::var("NM_ENABLE_OPENCL_IN_TESTS").ok().as_deref() != Some("1") {
            return;
        }
        OpenCLManager::new_with_preferred_device_index(0)
            .expect("selected accelerator must pass reference equivalence");
    }

    /// G: the gate's parameter sets reach every branch the runner can take,
    /// not one fixed set.
    #[test]
    fn gate_cases_cover_the_branches_the_runner_takes() {
        use super::{
            SYN_FILTER_GATE_GAINS, aarnn_gate_cases, lif_gate_cases, release_gate_cases,
            stp_gate_cases, syn_filter_gate_cases,
        };
        use crate::aarnn::dynamics::NmdaGate;

        let lif = lif_gate_cases();
        assert!(lif.iter().any(|(_, p)| p.refractory == 0));
        assert!(lif.iter().any(|(_, p)| p.refractory > 1));
        assert!(lif.iter().any(|(_, p)| p.v_reset > p.v_th));
        assert!(lif.iter().any(|(_, p)| p.v_th < 0.0));
        assert!(lif.iter().any(|(d, _)| *d == 0.0));
        assert!(lif.iter().any(|(d, _)| *d == 1.0));
        assert!(
            lif.iter()
                .filter(|(d, _)| *d > 0.0 && *d < 1.0)
                .map(|(d, _)| d.to_bits())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                >= 4
        );

        let aarnn = aarnn_gate_cases();
        for adaptive in [false, true] {
            for refractory in [false, true] {
                assert!(
                    aarnn
                        .iter()
                        .any(|c| c.adaptive == adaptive && c.refractory == refractory),
                    "adaptive={adaptive} refractory={refractory} missing"
                );
            }
        }
        assert!(aarnn.iter().any(|c| c.refractory && c.refractory_steps > 0));
        assert!(aarnn.iter().any(|c| c.adaptive && c.min < 0.0));
        let presets: std::collections::BTreeSet<u64> = aarnn
            .iter()
            .map(|c| c.params.recovery_increment_d.to_bits())
            .collect();
        assert!(presets.len() >= 3, "several presets");
        assert!(aarnn.iter().any(|c| c.params.dt != 1.0));

        let stp = stp_gate_cases();
        assert!(stp.len() >= 6);
        assert!(stp.iter().any(|p| p.baseline_utilization == 0.0));
        assert!(stp.iter().any(|p| p.baseline_utilization == 1.0));
        assert!(stp.iter().any(|p| p.recovery_decay == 0.0));
        assert!(stp.iter().any(|p| p.facilitation_decay == 1.0));

        let filter = syn_filter_gate_cases();
        for gain in SYN_FILTER_GATE_GAINS {
            for gate in [NmdaGate::legacy(0.05), NmdaGate::default()] {
                assert!(
                    filter.iter().any(|(g, p)| *g == gate
                        && p.neuromod_excitability_gain.to_bits() == gain.to_bits()),
                    "gain {gain} under {gate:?} missing"
                );
            }
        }
        assert!(SYN_FILTER_GATE_GAINS.contains(&0.0));
        assert!(SYN_FILTER_GATE_GAINS.contains(&1.0));
        assert!(SYN_FILTER_GATE_GAINS.iter().any(|g| *g > 1.0));
        assert!(SYN_FILTER_GATE_GAINS.iter().any(|g| *g > 0.0 && *g < 1.0));

        let release = release_gate_cases();
        let bases: std::collections::BTreeSet<u32> =
            release.iter().map(|(b, _, _)| b.to_bits()).collect();
        assert!(bases.len() >= 15, "{} release bases", bases.len());
        assert!(release.iter().any(|(_, h, _)| *h == 0.0));
        assert!(release.iter().any(|(_, h, _)| h.is_nan()));
        assert!(release.iter().any(|(_, _, t)| *t > u64::from(u32::MAX)));
    }

    #[test]
    fn the_gate_certifies_only_kernels_whose_check_ran_and_passed() {
        use super::{GateReport, GpuKernel};
        let mut report = GateReport::default();
        assert!(
            report.certified().is_empty(),
            "nothing ran: nothing certified"
        );
        report.ran(GpuKernel::Lif);
        report.ran(GpuKernel::Plasticity);
        report.fail(GpuKernel::Plasticity, "mismatch");
        report.ran(GpuKernel::MorphoEnergy);
        let certified = report.certified();
        assert!(certified.contains(GpuKernel::Lif));
        assert!(!certified.contains(GpuKernel::Plasticity), "failed");
        assert!(!certified.contains(GpuKernel::MorphoEnergy), "CPU-only");
        assert!(
            !certified.contains(GpuKernel::Izhikevich),
            "its check did not run"
        );
        for kernel in GpuKernel::ALL {
            report.ran(kernel);
        }
        let all = report.certified();
        for kernel in GpuKernel::ALL {
            assert_eq!(
                all.contains(kernel),
                !kernel.cpu_only() && kernel != GpuKernel::Plasticity,
                "{kernel:?}"
            );
        }
    }

    #[test]
    fn growth_eligibility_reference_never_takes_a_nan() {
        use super::growth_candidate_reference as eligible;
        assert_eq!(eligible(0.9, 4.0, 0.75, 3.0), 1);
        assert_eq!(eligible(0.75, 3.0, 0.75, 3.0), 1);
        assert_eq!(eligible(0.7, 4.0, 0.75, 3.0), 0);
        assert_eq!(eligible(0.9, 2.0, 0.75, 3.0), 0);
        assert_eq!(eligible(f64::NAN, 4.0, 0.75, 3.0), 0);
        assert_eq!(eligible(0.9, 4.0, f64::NAN, 3.0), 0);
        assert_eq!(eligible(0.9, f64::INFINITY, 0.75, f64::INFINITY), 1);
    }

    #[test]
    fn a_last_manager_reference_is_torn_down_off_the_calling_thread() {
        struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        use super::retire;
        use std::sync::Arc;
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Probe(tx));
        let other = Arc::clone(&shared);
        retire(Some(shared));
        assert!(rx.try_recv().is_err(), "another holder keeps it");
        retire(Some(other));
        let dropped_on = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the last reference is dropped");
        assert_ne!(dropped_on, std::thread::current().id());
        retire::<Probe>(None);
    }

    /// The first step that asks for the accelerator starts it on a
    /// background thread and steps on the CPU: the probe, the kernel gate
    /// and the nm-gpu lease (up to a minute) never hold a step, nor another
    /// network asking at the same time. The start runs once.
    #[test]
    fn a_step_never_waits_for_the_accelerator_to_start() {
        use super::{GlobalManager, generation_or_background_start};
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::{Arc, OnceLock};
        use std::time::{Duration, Instant};
        static GLOBAL: OnceLock<GlobalManager> = OnceLock::new();
        static REQUESTED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        static STARTS: AtomicU64 = AtomicU64::new(0);
        fn slow_start() -> Option<Arc<OpenCLManager>> {
            STARTS.fetch_add(1, Ordering::SeqCst);
            while !RELEASE.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            None
        }
        // A safety valve, so a start that blocks its caller fails the
        // timing check below instead of hanging the test.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(30));
            RELEASE.store(true, Ordering::Release);
        });
        let begun = Instant::now();
        let poll = || generation_or_background_start(&GLOBAL, &REQUESTED, slow_start);
        for _ in 0..50 {
            assert_eq!(poll(), None, "on the CPU until the start finishes");
        }
        while STARTS.load(Ordering::SeqCst) == 0 {
            assert!(begun.elapsed() < Duration::from_secs(20), "never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..50 {
            assert_eq!(poll(), None);
        }
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "a step waited for the start"
        );
        RELEASE.store(true, Ordering::Release);
        let generation = loop {
            if let Some(generation) = poll() {
                break generation;
            }
            assert!(begun.elapsed() < Duration::from_secs(60), "never finished");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(generation, 0);
        assert_eq!(STARTS.load(Ordering::SeqCst), 1, "started once");
    }

    #[test]
    fn a_device_without_the_core_pipeline_is_not_worth_a_lease() {
        use super::{CORE_PIPELINE, GpuKernel, KernelSet, worth_keeping_kernels};
        let mut core = KernelSet::default();
        for kernel in CORE_PIPELINE {
            core.insert(kernel);
        }
        assert!(worth_keeping_kernels(core, true, true));
        assert!(
            !worth_keeping_kernels(core, false, true),
            "a CPU device on a leased GPU"
        );
        let mut partial = core;
        partial.remove(GpuKernel::Plasticity);
        partial.insert(GpuKernel::ReleaseDecision);
        assert!(!worth_keeping_kernels(partial, true, true));
        let mut exp_only = KernelSet::default();
        exp_only.insert(GpuKernel::Exp);
        assert!(!worth_keeping_kernels(exp_only, true, true));
        assert!(!worth_keeping_kernels(exp_only, true, false));
        let mut release = exp_only;
        release.insert(GpuKernel::ReleaseDecision);
        assert!(worth_keeping_kernels(release, true, false));
    }

    /// Without libcuda/libcudart the CUDA candidate is an error, never a
    /// cudarc panic (seen 7 Dec 2026 in every GPU-less node's start-up log).
    /// Only meaningful on a host without the libraries; elsewhere it returns.
    #[cfg(feature = "cuda")]
    #[test]
    fn a_host_without_cuda_libraries_gets_an_error_not_a_panic() {
        if crate::gpu_api::cuda_libraries_present() {
            return;
        }
        let attempt = std::panic::catch_unwind(|| {
            let _ = OpenCLManager::new_with_preferred_device_index(0);
        });
        assert!(attempt.is_ok(), "the CUDA probe panicked without CUDA");
    }

    /// `Ok` when the device certified every kernel it may serve (all but the
    /// CPU-only ones), else the kernels that are not bit-exact.
    fn fully_certified(manager: &OpenCLManager) -> Result<(), String> {
        let missing: Vec<&str> = super::GpuKernel::ALL
            .iter()
            .filter(|kernel| !kernel.cpu_only() && !manager.certifies(&[**kernel]))
            .map(|kernel| kernel.label())
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("not bit-exact: {}", missing.join(", ")))
        }
    }

    /// The preferred constructor stops at the first backend that passes, so a
    /// stale kernel in another backend (CUDA's Izhikevich kernels lagged the
    /// CPU sub-stepping change and disabled every production GPU) is only
    /// caught when each available backend is certified on its own.
    #[test]
    fn every_available_backend_passes_reference_gate() {
        if std::env::var("NM_ENABLE_OPENCL_IN_TESTS").ok().as_deref() != Some("1") {
            return;
        }
        let mut certified = Vec::new();
        let mut failures = Vec::new();
        if let Ok(gpus) = super::gpu_device_ids() {
            for (index, device_id) in gpus.into_iter().enumerate() {
                match OpenCLManager::new_with_device_id(device_id) {
                    Ok(manager) => match fully_certified(&manager) {
                        Ok(()) => certified.push(format!("opencl-gpu:{index}")),
                        Err(error) => failures.push(format!("opencl-gpu:{index}: {error}")),
                    },
                    Err(error) => failures.push(format!("opencl-gpu:{index}: {error}")),
                }
            }
        }
        if let Ok(cpus) = super::cpu_device_ids() {
            for (index, device_id) in cpus.into_iter().enumerate() {
                match OpenCLManager::new_with_device_id(device_id) {
                    Ok(manager) => match fully_certified(&manager) {
                        Ok(()) => certified.push(format!("opencl-cpu:{index}")),
                        Err(error) => failures.push(format!("opencl-cpu:{index}: {error}")),
                    },
                    Err(error) => failures.push(format!("opencl-cpu:{index}: {error}")),
                }
            }
        }
        #[cfg(feature = "cuda")]
        for index in 0..super::nvidia_cuda_gpu_count() {
            match OpenCLManager::new_with_cuda_device_index(index) {
                Ok(manager) => match fully_certified(&manager) {
                    Ok(()) => certified.push(format!("cuda:{index}")),
                    Err(error) => failures.push(format!("cuda:{index}: {error}")),
                },
                Err(error) => failures.push(format!("cuda:{index}: {error}")),
            }
        }
        eprintln!("[test] reference gate certified backends: {certified:?}");
        assert!(
            failures.is_empty(),
            "backends failed the reference gate: {failures:?}"
        );
    }
}
