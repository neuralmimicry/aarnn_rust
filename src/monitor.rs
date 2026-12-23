// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use serde::{Deserialize, Serialize};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(feature = "sysinfo")]
use sysinfo::{Components, ProcessRefreshKind, ProcessesToUpdate, System};

// use crate::obs;

#[cfg(feature = "sysinfo")]
fn sys_mb_from_raw(raw: u64) -> u64 {
    if raw > 1_000_000_000 {
        raw / 1024 / 1024
    } else {
        raw / 1024
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MonitorHeuristics {
    pub temp_warn_c: f32,
    pub temp_hot_c: f32,
    pub mem_free_min_mb: u64,
    pub mem_rss_warn_mb: u64,
    pub mem_rss_abort_mb: u64,
    pub mem_rss_growth_warn_mb: u64,
    pub mem_rss_growth_abort_mb: u64,
    pub gpu_util_warn_pct: f32,
    pub gpu_util_hot_pct: f32,
    pub gpu_vram_free_min_mb: u64,
}

impl Default for MonitorHeuristics {
    fn default() -> Self {
        Self {
            temp_warn_c: 80.0,
            temp_hot_c: 90.0,
            mem_free_min_mb: 1024,
            mem_rss_warn_mb: 16384,
            mem_rss_abort_mb: 24576,
            mem_rss_growth_warn_mb: 4096,
            mem_rss_growth_abort_mb: 8192,
            gpu_util_warn_pct: 90.0,
            gpu_util_hot_pct: 98.0,
            gpu_vram_free_min_mb: 512,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SafetySnapshot {
    pub cpu_usage_pct: Option<f32>,
    pub mem_free_mb: Option<u64>,
    pub proc_rss_mb: Option<u64>,
    pub proc_rss_growth_mb: Option<u64>,
    pub total_mem_mb: Option<u64>,
    pub temp_c: Option<f32>,
    pub gpu_util_pct: Option<f32>,
    pub gpu_vram_free_mb: Option<u64>,
    pub ui_frame_ms: Option<f32>,
}

struct TempCache {
    last_update: Instant,
    max_c: Option<f32>,
}

struct SysCache {
    last_update: Instant,
    cpu_usage_pct: Option<f32>,
    mem_free_mb: Option<u64>,
    proc_rss_mb: Option<u64>,
    total_mem_mb: Option<u64>,
}

struct GpuCache {
    last_update: Instant,
    gpu_util_pct: Option<f32>,
    gpu_vram_free_mb: Option<u64>,
}

static TEMP_CACHE: OnceLock<Mutex<TempCache>> = OnceLock::new();
static SYS_CACHE: OnceLock<Mutex<SysCache>> = OnceLock::new();
static GPU_CACHE: OnceLock<Mutex<GpuCache>> = OnceLock::new();
static GPU_UPDATE_INFLIGHT: AtomicBool = AtomicBool::new(false);

pub fn update_temp_cache() -> Option<f32> {
    #[cfg(feature = "sysinfo")]
    {
        let cache = TEMP_CACHE.get_or_init(|| {
            Mutex::new(TempCache {
                last_update: Instant::now() - Duration::from_secs(10),
                max_c: None,
            })
        });

        {
            let guard = cache.lock().expect("Temperature cache poisoned");
            if guard.last_update.elapsed() < Duration::from_secs(2) {
                return guard.max_c;
            }
        }

        let mut components = Components::new_with_refreshed_list();
        components.refresh(false);
        let mut max_c = None;
        for component in &components {
            if let Some(temp) = component.temperature() {
                if temp.is_finite() {
                    max_c = Some(max_c.map_or(temp, |prev: f32| prev.max(temp)));
                }
            }
        }

        let mut guard = cache.lock().expect("Temperature cache poisoned");
        guard.last_update = Instant::now();
        guard.max_c = max_c;
        max_c
    }
    #[cfg(not(feature = "sysinfo"))]
    {
        None
    }
}

pub fn update_sys_cache() -> (Option<f32>, Option<u64>, Option<u64>, Option<u64>) {
    #[cfg(feature = "sysinfo")]
    {
        let cache = SYS_CACHE.get_or_init(|| {
            Mutex::new(SysCache {
                last_update: Instant::now() - Duration::from_secs(10),
                cpu_usage_pct: None,
                mem_free_mb: None,
                proc_rss_mb: None,
                total_mem_mb: None,
            })
        });
        {
            let guard = cache.lock().expect("System cache poisoned");
            if guard.last_update.elapsed() < Duration::from_secs(1) {
                return (
                    guard.cpu_usage_pct,
                    guard.mem_free_mb,
                    guard.proc_rss_mb,
                    guard.total_mem_mb,
                );
            }
        }
        // One long-lived System: sysinfo derives CPU usage from the change
        // between two refreshes of the same object, so a fresh System per
        // call always reported 0 % (every CPU-based back-off was inert).
        static SYSTEM: OnceLock<Mutex<System>> = OnceLock::new();
        let mut sys = SYSTEM
            .get_or_init(|| {
                let mut s = System::new();
                s.refresh_cpu_usage();
                Mutex::new(s)
            })
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let cpu = sys.global_cpu_usage();
        let total_raw = sys.total_memory() as u64;
        let scale_is_bytes = total_raw > 1_000_000_000;
        let total_mb = sys_mb_from_raw(total_raw);
        let free_raw = sys.available_memory() as u64;
        let free_mb = sys_mb_from_raw(free_raw);
        let rss_mb = sysinfo::get_current_pid().ok().and_then(|pid| {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing().with_memory(),
            );
            sys.process(pid).map(|p| {
                let raw = p.memory() as u64;
                if scale_is_bytes {
                    raw / 1024 / 1024
                } else {
                    raw / 1024
                }
            })
        });
        let mut guard = cache.lock().expect("System cache poisoned");
        guard.last_update = Instant::now();
        guard.cpu_usage_pct = Some(cpu);
        guard.mem_free_mb = Some(free_mb);
        guard.proc_rss_mb = rss_mb;
        guard.total_mem_mb = Some(total_mb);
        (
            guard.cpu_usage_pct,
            guard.mem_free_mb,
            guard.proc_rss_mb,
            guard.total_mem_mb,
        )
    }
    #[cfg(not(feature = "sysinfo"))]
    {
        (None, None, None, None)
    }
}

pub fn update_gpu_cache() -> (Option<f32>, Option<u64>) {
    let cache = GPU_CACHE.get_or_init(|| {
        Mutex::new(GpuCache {
            last_update: Instant::now() - Duration::from_secs(10),
            gpu_util_pct: None,
            gpu_vram_free_mb: None,
        })
    });
    {
        let guard = cache.lock().expect("GPU cache poisoned");
        if guard.last_update.elapsed() < Duration::from_secs(2) {
            return (guard.gpu_util_pct, guard.gpu_vram_free_mb);
        }
    }
    if GPU_UPDATE_INFLIGHT.swap(true, Ordering::SeqCst) {
        let guard = cache.lock().expect("GPU cache poisoned");
        return (guard.gpu_util_pct, guard.gpu_vram_free_mb);
    }

    std::thread::spawn(|| {
        let output = Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu,memory.free",
                "--format=csv,noheader,nounits",
            ])
            .output();
        let mut util = None;
        let mut free_mb = None;
        if let Ok(out) = output {
            if out.status.success() {
                if let Ok(text) = String::from_utf8(out.stdout) {
                    let parts: Vec<&str> = text.split(',').map(|s| s.trim()).collect();
                    if parts.len() >= 2 {
                        util = parts[0].parse::<f32>().ok();
                        free_mb = parts[1].parse::<u64>().ok();
                    }
                }
            }
        }
        let cache = GPU_CACHE.get_or_init(|| {
            Mutex::new(GpuCache {
                last_update: Instant::now() - Duration::from_secs(10),
                gpu_util_pct: None,
                gpu_vram_free_mb: None,
            })
        });
        let mut guard = cache.lock().expect("GPU cache poisoned");
        guard.last_update = Instant::now();
        guard.gpu_util_pct = util;
        guard.gpu_vram_free_mb = free_mb;
        GPU_UPDATE_INFLIGHT.store(false, Ordering::SeqCst);
    });

    let guard = cache.lock().expect("GPU cache poisoned");
    (guard.gpu_util_pct, guard.gpu_vram_free_mb)
}

pub fn get_safety_snapshot(ui_frame_ms: Option<f32>) -> SafetySnapshot {
    let (cpu, free, rss, total) = update_sys_cache();
    let temp = update_temp_cache();
    let (gpu_util, gpu_vram) = update_gpu_cache();

    SafetySnapshot {
        cpu_usage_pct: cpu,
        mem_free_mb: free,
        proc_rss_mb: rss,
        proc_rss_growth_mb: None, // This needs to be tracked externally if needed
        total_mem_mb: total,
        temp_c: temp,
        gpu_util_pct: gpu_util,
        gpu_vram_free_mb: gpu_vram,
        ui_frame_ms,
    }
}

pub async fn thermal_wait_if_hot(
    kind: &str,
    h: &MonitorHeuristics,
    abort_flag: &AtomicBool,
) -> Duration {
    let Some(mut temp) = update_temp_cache() else {
        return Duration::ZERO;
    };
    if temp < h.temp_hot_c {
        return Duration::ZERO;
    }
    let wait_start = Instant::now();
    crate::nm_log!(
        "[info] {} queued; temperature {:.1}C >= {:.1}C. Waiting to cool.",
        kind,
        temp,
        h.temp_hot_c
    );
    let mut cool_start: Option<Instant> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if abort_flag.load(Ordering::SeqCst) {
            break;
        }
        if let Some(latest) = update_temp_cache() {
            temp = latest;
            if temp <= h.temp_warn_c {
                let start = cool_start.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_secs(5) {
                    break;
                }
            } else {
                cool_start = None;
            }
        } else {
            break;
        }
    }
    wait_start.elapsed()
}

pub fn thermal_wait_blocking(
    kind: &str,
    h: &MonitorHeuristics,
    abort_flag: &AtomicBool,
) -> Duration {
    let Some(mut temp) = update_temp_cache() else {
        return Duration::ZERO;
    };
    if temp < h.temp_hot_c {
        return Duration::ZERO;
    }
    let wait_start = Instant::now();
    crate::nm_log!(
        "[info] {} throttled; temperature {:.1}C >= {:.1}C. Waiting to cool.",
        kind,
        temp,
        h.temp_hot_c
    );
    let mut cool_start: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(2));
        if abort_flag.load(Ordering::SeqCst) {
            break;
        }
        if let Some(latest) = update_temp_cache() {
            temp = latest;
            if temp <= h.temp_warn_c {
                let start = cool_start.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_secs(5) {
                    break;
                }
            } else {
                cool_start = None;
            }
        } else {
            break;
        }
    }
    wait_start.elapsed()
}

// ---------------------------------------------------------------------------
// Resource sample and pressure level (Linux /proc and cgroup v2/v1).
//
// One sample serves the orchestrator, every node and the UIs. It reads the
// process's own cgroup (from /proc/self/cgroup, walking up to the tightest
// ancestor limit, e.g. a `systemd-run -p MemoryMax=` scope), so a process
// that the host or an operator capped paces itself against that cap and not
// against the host's free memory alone.
// ---------------------------------------------------------------------------

/// Memory pressure as seen by this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum PressureLevel {
    #[default]
    Normal,
    /// Headroom below the warning band: shed optional work, slow down.
    Warn,
    /// Headroom below the reserve: stop growing, checkpoint, refuse work.
    Critical,
}

impl PressureLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            PressureLevel::Normal => "normal",
            PressureLevel::Warn => "warn",
            PressureLevel::Critical => "critical",
        }
    }
    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResourceSample {
    /// Resident set of this process (VmRSS) and its peak (VmHWM).
    pub rss_bytes: Option<u64>,
    pub rss_peak_bytes: Option<u64>,
    /// Host memory (MemTotal / MemAvailable).
    pub host_total_bytes: Option<u64>,
    pub host_available_bytes: Option<u64>,
    /// Tightest cgroup memory limit on this process's path and its usage.
    pub cgroup_limit_bytes: Option<u64>,
    pub cgroup_current_bytes: Option<u64>,
    /// Bytes this process may still allocate before the tighter of the
    /// cgroup limit and host memory runs out.
    pub headroom_bytes: Option<u64>,
    /// Effective limit: min(cgroup limit, host total).
    pub limit_bytes: Option<u64>,
    /// Kernel pressure stall information, memory "some" avg10 (%).
    pub psi_memory_some_avg10: Option<f32>,
    pub load1: Option<f32>,
    pub threads: Option<u32>,
    pub cpu_count: Option<u32>,
    pub level: PressureLevel,
}

impl ResourceSample {
    pub fn headroom_mb(&self) -> Option<u64> {
        self.headroom_bytes.map(|b| b / (1024 * 1024))
    }
    pub fn summary(&self) -> String {
        let mb = |b: Option<u64>| {
            b.map(|v| format!("{} MB", v / (1024 * 1024)))
                .unwrap_or("?".into())
        };
        format!(
            "{} (rss {}, headroom {}, limit {}, psi {:?}, load {:?})",
            self.level.as_str(),
            mb(self.rss_bytes),
            mb(self.headroom_bytes),
            mb(self.limit_bytes),
            self.psi_memory_some_avg10,
            self.load1
        )
    }
}

/// Default minimum wall time between two rate-limited heap trims
/// ([`release_free_heap`]); `NM_MALLOC_TRIM_INTERVAL_MS` overrides it and
/// `0` turns the rate-limited trims off.
pub const MALLOC_TRIM_INTERVAL_MS_DEFAULT: u64 = 10_000;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn malloc_trim_interval() -> Option<Duration> {
    static VALUE: OnceLock<Option<Duration>> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let ms = std::env::var("NM_MALLOC_TRIM_INTERVAL_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(MALLOC_TRIM_INTERVAL_MS_DEFAULT);
        (ms > 0).then(|| Duration::from_millis(ms))
    })
}

/// Hand the free pages the allocator keeps in its arenas back to the kernel
/// after a large transient (a snapshot import or export, a structural
/// change). glibc keeps freed memory in per-thread arenas: after loading
/// the shared brain's 2.6 GB snapshot (10 Dec 2026) the resident set stayed
/// 0.1-0.5 GiB above what the runner held until `malloc_trim(0)` returned
/// the free pages.
///
/// `rate_limited` calls (the stepping path) run at most once per
/// [`MALLOC_TRIM_INTERVAL_MS_DEFAULT`] ms (`NM_MALLOC_TRIM_INTERVAL_MS`; `0`
/// disables them), on a short-lived helper thread so the step never waits
/// for the trim; they return whether a trim was started. The others run
/// inline and return whether memory was released. Only glibc Linux has
/// `malloc_trim`; elsewhere this does nothing. It never changes what the
/// simulation computes.
pub fn release_free_heap(rate_limited: bool) -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        fn trim() -> bool {
            unsafe extern "C" {
                fn malloc_trim(pad: usize) -> std::os::raw::c_int;
            }
            // SAFETY: malloc_trim only returns free arena pages to the
            // kernel; it takes the allocator's own locks and touches no live
            // memory.
            unsafe { malloc_trim(0) != 0 }
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let now = Instant::now();
        {
            let Ok(mut last) = LAST.lock() else {
                return false;
            };
            if rate_limited {
                let Some(interval) = malloc_trim_interval() else {
                    return false;
                };
                if last.is_some_and(|t| now.duration_since(t) < interval) {
                    return false;
                }
            }
            *last = Some(now);
        }
        if rate_limited {
            return std::thread::Builder::new()
                .name("malloc-trim".to_owned())
                .spawn(|| {
                    trim();
                })
                .is_ok();
        }
        trim()
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        let _ = rate_limited;
        false
    }
}

/// Reserve (MB) kept free for the host and the other processes; below it the
/// level is critical, below twice it (or 10 % of the limit) it is a warning.
/// `NM_MEM_RESERVE_MB` (default 1024).
pub fn memory_reserve_bytes() -> u64 {
    std::env::var("NM_MEM_RESERVE_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1024)
        .saturating_mul(1024 * 1024)
}

fn read_kv_kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.trim_start_matches(':').trim();
        let value = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        Some(value.saturating_mul(1024))
    })
}

fn read_u64_file(path: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    let t = text.trim();
    if t == "max" {
        return None;
    }
    t.parse::<u64>().ok()
}

/// (limit, current) of the tightest memory limit on this process's cgroup
/// path (cgroup v2 unified hierarchy, or the v1 memory controller).
fn cgroup_memory() -> (Option<u64>, Option<u64>) {
    let Ok(table) = std::fs::read_to_string("/proc/self/cgroup") else {
        return (None, None);
    };
    let root = std::path::Path::new("/sys/fs/cgroup");
    // v2: "0::/user.slice/.../run-xyz.scope"
    if let Some(rel) = table.lines().find_map(|l| l.strip_prefix("0::")) {
        let mut dir = root.join(rel.trim_start_matches('/'));
        let current = read_u64_file(&dir.join("memory.current"));
        let mut limit: Option<u64> = None;
        loop {
            for file in ["memory.max", "memory.high"] {
                if let Some(v) = read_u64_file(&dir.join(file)) {
                    limit = Some(limit.map_or(v, |l| l.min(v)));
                }
            }
            if dir == root || !dir.pop() || !dir.starts_with(root) {
                break;
            }
        }
        return (limit, current);
    }
    // v1: "N:memory:/path"
    if let Some(rel) = table
        .lines()
        .find_map(|l| l.split_once(":memory:").map(|(_, p)| p.to_string()))
    {
        let dir = root.join("memory").join(rel.trim_start_matches('/'));
        let limit = read_u64_file(&dir.join("memory.limit_in_bytes")).filter(|v| *v < (1u64 << 60));
        let current = read_u64_file(&dir.join("memory.usage_in_bytes"));
        return (limit, current);
    }
    (None, None)
}

/// Headroom below which the pacer is in Warn (shedding optional work and
/// delaying steps): twice the reserve, or a tenth of the effective limit.
pub fn memory_warn_band_bytes(limit: Option<u64>) -> u64 {
    memory_reserve_bytes()
        .saturating_mul(2)
        .max(limit.map(|l| l / 10).unwrap_or(0))
}

/// Classify headroom against the reserve and the effective limit.
pub fn classify_pressure(
    headroom: Option<u64>,
    limit: Option<u64>,
    psi_avg10: Option<f32>,
) -> PressureLevel {
    let reserve = memory_reserve_bytes();
    let Some(h) = headroom else {
        return PressureLevel::Normal;
    };
    let warn_band = memory_warn_band_bytes(limit);
    if h < reserve {
        PressureLevel::Critical
    } else if h < warn_band || psi_avg10.is_some_and(|p| p >= 10.0) {
        PressureLevel::Warn
    } else {
        PressureLevel::Normal
    }
}

fn sample_now() -> ResourceSample {
    let mut out = ResourceSample::default();
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        out.rss_bytes = read_kv_kb(&status, "VmRSS");
        out.rss_peak_bytes = read_kv_kb(&status, "VmHWM");
        out.threads = status.lines().find_map(|l| {
            l.strip_prefix("Threads:")
                .and_then(|v| v.trim().parse::<u32>().ok())
        });
    }
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        out.host_total_bytes = read_kv_kb(&meminfo, "MemTotal");
        out.host_available_bytes = read_kv_kb(&meminfo, "MemAvailable");
    }
    let (cg_limit, cg_current) = cgroup_memory();
    out.cgroup_limit_bytes = cg_limit;
    out.cgroup_current_bytes = cg_current;
    out.limit_bytes = match (cg_limit, out.host_total_bytes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let cg_headroom = match (cg_limit, cg_current.or(out.rss_bytes)) {
        (Some(l), Some(c)) => Some(l.saturating_sub(c)),
        _ => None,
    };
    out.headroom_bytes = match (cg_headroom, out.host_available_bytes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    out.psi_memory_some_avg10 = std::fs::read_to_string("/proc/pressure/memory")
        .ok()
        .and_then(|t| {
            let line = t.lines().find(|l| l.starts_with("some"))?;
            line.split_whitespace()
                .find_map(|f| f.strip_prefix("avg10="))
                .and_then(|v| v.parse::<f32>().ok())
        });
    out.load1 = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|t| t.split_whitespace().next()?.parse::<f32>().ok());
    out.cpu_count = Some(crate::affinity::process_parallelism() as u32);
    out.level = classify_pressure(
        out.headroom_bytes,
        out.limit_bytes,
        out.psi_memory_some_avg10,
    );
    out
}

/// Current resource sample, cached for 500 ms (cheap /proc reads).
pub fn resource_sample() -> ResourceSample {
    static CACHE: OnceLock<Mutex<(Instant, ResourceSample)>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        Mutex::new((
            Instant::now() - Duration::from_secs(10),
            ResourceSample::default(),
        ))
    });
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.0.elapsed() >= Duration::from_millis(500) {
        *guard = (Instant::now(), sample_now());
    }
    guard.1.clone()
}

/// Free bytes on the filesystem holding `path` (or its nearest existing
/// ancestor, for a file about to be created).
pub fn disk_free_bytes(path: &std::path::Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    loop {
        if probe.exists() {
            return fs2::available_space(&probe).ok();
        }
        if !probe.pop() {
            return fs2::available_space(std::path::Path::new(".")).ok();
        }
    }
}

/// Refuse a write of about `bytes` to `path` that would leave less than
/// `NM_DISK_RESERVE_MB` (default 2048) free.
pub fn check_disk_for_write(path: &std::path::Path, bytes: u64) -> Result<(), String> {
    let reserve = std::env::var("NM_DISK_RESERVE_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(2048)
        .saturating_mul(1024 * 1024);
    match disk_free_bytes(path) {
        Some(free) if free < bytes.saturating_add(reserve) => Err(format!(
            "refusing to write ~{} MB to {}: {} MB free, {} MB reserve (NM_DISK_RESERVE_MB)",
            bytes / (1024 * 1024),
            path.display(),
            free / (1024 * 1024),
            reserve / (1024 * 1024)
        )),
        _ => Ok(()),
    }
}

/// Admission check before allocating about `bytes`: the allocation must fit
/// in the current headroom while keeping the reserve.
pub fn admit_allocation(what: &str, bytes: u64) -> Result<ResourceSample, String> {
    let sample = resource_sample();
    if std::env::var("NM_ADMISSION_CONTROL")
        .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"))
    {
        return Ok(sample);
    }
    if let Some(headroom) = sample.headroom_bytes {
        let reserve = memory_reserve_bytes();
        if bytes.saturating_add(reserve) > headroom {
            return Err(format!(
                "{what}: needs ~{} MB but only {} MB of memory headroom remain (reserve {} MB; limit {}). \
                 Free memory, use a lighter configuration, shard across more nodes, or set NM_ADMISSION_CONTROL=0.",
                bytes / (1024 * 1024),
                headroom / (1024 * 1024),
                reserve / (1024 * 1024),
                sample
                    .limit_bytes
                    .map(|l| format!("{} MB", l / (1024 * 1024)))
                    .unwrap_or("unknown".into())
            ));
        }
    }
    Ok(sample)
}

/// Bytes by which `steady + transient` (plus the reserve) exceed `headroom`,
/// or `None` when the peak fits or the headroom is unknown. `headroom` is
/// already `min(cgroup cap - usage, MemAvailable)` (`ResourceSample`), so a
/// scope cap larger than the memory actually available does not hide a
/// shortfall.
pub fn peak_shortfall_bytes(headroom: Option<u64>, steady: u64, transient: u64) -> Option<u64> {
    let need = steady
        .saturating_add(transient)
        .saturating_add(memory_reserve_bytes());
    headroom
        .filter(|headroom| need > *headroom)
        .map(|headroom| need - headroom)
}

#[cfg(test)]
mod resource_tests {
    use super::*;

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn rate_limited_heap_trims_wait_for_the_interval() {
        // An inline trim restarts the interval, so a rate-limited one right
        // after it is skipped (and with the interval off, always skipped).
        release_free_heap(false);
        assert!(!release_free_heap(true));
    }

    #[test]
    fn peak_check_flags_an_admitted_load_without_room_for_a_second_copy() {
        let mb = 1024 * 1024u64;
        // 29 Nov 2026 FAFB worker: ~20097 MB estimated for a 2.7 GB payload
        // with 31591 MB headroom (MemAvailable, below the 49490 MB scope
        // cap). One transient (~10.4 GB) still fitted, by ~80 MB; the stacked
        // snapshot exports that followed did not. 2 GB less headroom warns.
        let steady = 20_097 * mb;
        let transient = 2_723_094_964 * 4;
        assert!(peak_shortfall_bytes(Some(29_591 * mb), steady, transient).is_some());
        // Plenty of room: no warning; unknown headroom: no claim either way.
        assert_eq!(
            peak_shortfall_bytes(Some(64 * 1024 * mb), steady, transient),
            None
        );
        assert_eq!(peak_shortfall_bytes(None, steady, transient), None);
    }

    #[test]
    fn pressure_levels_follow_headroom_against_the_reserve() {
        let gb = 1024 * 1024 * 1024u64;
        // Default reserve 1 GB; warning band max(2 GB, 10 % of the limit).
        assert_eq!(
            classify_pressure(Some(20 * gb), Some(60 * gb), None),
            PressureLevel::Normal
        );
        assert_eq!(
            classify_pressure(Some(5 * gb), Some(60 * gb), None),
            PressureLevel::Warn
        );
        assert_eq!(
            classify_pressure(Some(gb / 2), Some(60 * gb), None),
            PressureLevel::Critical
        );
        assert_eq!(
            classify_pressure(Some(20 * gb), Some(60 * gb), Some(25.0)),
            PressureLevel::Warn
        );
        assert_eq!(classify_pressure(None, None, None), PressureLevel::Normal);
    }

    #[test]
    fn a_live_sample_reads_this_process() {
        let s = resource_sample();
        eprintln!(
            "resource sample: {} cgroup limit {:?}",
            s.summary(),
            s.cgroup_limit_bytes
        );
        if cfg!(target_os = "linux") {
            assert!(s.rss_bytes.unwrap_or(0) > 0);
            assert!(s.host_total_bytes.unwrap_or(0) > 0);
            assert!(s.headroom_bytes.is_some());
        }
    }
}

// ---------------------------------------------------------------------------
// Auto-pacing: a step loop (a whole network or one node's shard) asks its
// Pacer before each step. Under memory pressure it sheds optional structural
// work (growth), slows down, holds, and as a last resort pauses the network
// (state kept in memory) instead of being OOM-killed or taking the host down
// with it. Once memory has stayed below critical for a settling period it
// resumes the network it paused. `NM_RESOURCE_PACING=0` disables it.
// ---------------------------------------------------------------------------

static SHED_OPTIONAL: AtomicBool = AtomicBool::new(false);

/// True while memory pressure asks step loops to skip optional structural
/// work (growth spawns), which is what grows a network's memory.
pub fn shed_optional_work() -> bool {
    SHED_OPTIONAL.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaceAction {
    /// Step now.
    Continue,
    /// Sleep this long, then step (warning band: slower stepping).
    Delay(Duration),
    /// Sleep this long and do not step (critical: wait for headroom).
    Hold(Duration),
    /// Critical for longer than the grace period: pause the network.
    Pause(String),
    /// Memory has stayed below critical for the settling period since a
    /// pause: resume the network if the pause is still the pacer's own. Step
    /// now.
    Resume(String),
}

pub struct Pacer {
    label: String,
    enabled: bool,
    last_check: Instant,
    level: PressureLevel,
    delay: Duration,
    max_delay: Duration,
    grace: Duration,
    critical_since: Option<Instant>,
    /// How long memory must stay below critical before a pause is undone.
    resume_after: Duration,
    /// The settling period after a first pause.
    base_resume_after: Duration,
    /// Ceiling of the settling period while the network keeps relapsing.
    max_resume_after: Duration,
    /// A pause this soon after a resume doubles the settling period.
    relapse_window: Duration,
    /// When this pacer last resumed the network.
    last_resume: Option<Instant>,
    /// This pacer paused the network and has not resumed it yet.
    paused: bool,
    /// Since when memory has been below critical while paused.
    calm_since: Option<Instant>,
    /// Where the shed decision goes: the process-wide flag every runner's
    /// growth reads ([`shed_optional_work`]). None in unit tests, which run
    /// many networks in one process: a test's pacer, driven by hand or by the
    /// host's real memory, must not decide whether another test's network
    /// grows.
    shed_flag: Option<&'static AtomicBool>,
}

impl Pacer {
    pub fn new(label: impl Into<String>) -> Self {
        let env_ms = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(default)
        };
        Self {
            label: label.into(),
            enabled: !std::env::var("NM_RESOURCE_PACING")
                .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")),
            last_check: Instant::now() - Duration::from_secs(10),
            level: PressureLevel::Normal,
            delay: Duration::ZERO,
            max_delay: Duration::from_millis(env_ms("NM_PACE_MAX_DELAY_MS", 50)),
            grace: Duration::from_secs(env_ms("NM_PRESSURE_CRITICAL_GRACE_S", 30)),
            critical_since: None,
            resume_after: Duration::from_secs(env_ms("NM_PRESSURE_RESUME_AFTER_S", 30)),
            base_resume_after: Duration::from_secs(env_ms("NM_PRESSURE_RESUME_AFTER_S", 30)),
            max_resume_after: Duration::from_secs(env_ms("NM_PRESSURE_RESUME_MAX_S", 1800)),
            relapse_window: Duration::from_secs(600),
            last_resume: None,
            paused: false,
            calm_since: None,
            shed_flag: (!cfg!(test)).then_some(&SHED_OPTIONAL),
        }
    }

    fn publish_shed(&self, shed: bool) {
        if let Some(flag) = self.shed_flag {
            flag.store(shed, Ordering::Relaxed);
        }
    }

    pub fn level(&self) -> PressureLevel {
        self.level
    }

    /// Decide the next step from the current resource sample (re-read at most
    /// every 250 ms; between reads the last decision's pacing holds).
    pub fn tick(&mut self) -> PaceAction {
        if !self.enabled {
            return PaceAction::Continue;
        }
        if self.last_check.elapsed() >= Duration::from_millis(250) {
            self.last_check = Instant::now();
            let sample = resource_sample();
            self.apply(sample.level, &sample.summary());
        }
        self.action()
    }

    /// State transition for a measured level (separate for tests).
    pub fn apply(&mut self, level: PressureLevel, summary: &str) {
        if level != self.level {
            match level {
                PressureLevel::Normal => crate::nm_log!(
                    "[info] {}: memory pressure cleared, full speed and growth resumed: {}",
                    self.label,
                    summary
                ),
                PressureLevel::Warn => crate::nm_log!(
                    "[warn] {}: memory pressure, slowing steps and pausing structural growth: {}",
                    self.label,
                    summary
                ),
                PressureLevel::Critical => crate::nm_err!(
                    "[warn] {}: critical memory pressure, holding steps until headroom returns: {}",
                    self.label,
                    summary
                ),
            }
        }
        self.level = level;
        match level {
            PressureLevel::Normal => {
                self.delay = Duration::ZERO;
                self.critical_since = None;
                self.publish_shed(false);
            }
            PressureLevel::Warn => {
                self.critical_since = None;
                self.delay = (self.delay * 2)
                    .max(Duration::from_millis(1))
                    .min(self.max_delay);
                self.publish_shed(true);
            }
            PressureLevel::Critical => {
                self.critical_since.get_or_insert_with(Instant::now);
                self.delay = self.max_delay;
                self.publish_shed(true);
            }
        }
    }

    fn action(&mut self) -> PaceAction {
        if self.level == PressureLevel::Critical {
            self.calm_since = None;
            let since = self.critical_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= self.grace {
                self.critical_since = None;
                self.paused = true;
                // A network that runs out of memory again soon after a
                // resume waits twice as long next time, so a node that is
                // simply too small does not flap between running and paused.
                let relapsed = self
                    .last_resume
                    .is_some_and(|at| at.elapsed() < self.relapse_window);
                self.resume_after = if relapsed {
                    (self.resume_after * 2)
                        .max(self.base_resume_after)
                        .min(self.max_resume_after)
                } else {
                    self.base_resume_after
                };
                return PaceAction::Pause(format!(
                    "{}: memory critical for {} s; paused (state kept, resumes after {} s below critical)",
                    self.label,
                    self.grace.as_secs(),
                    self.resume_after.as_secs()
                ));
            }
            return PaceAction::Hold(Duration::from_millis(500));
        }
        if self.paused {
            // Below critical the paused network holds no more memory than it
            // did when it was paused, so waiting for the normal band could
            // wait for ever: its own retained state keeps headroom in the
            // warning band. Resume after a settling period instead; the
            // warning band still slows it and sheds growth.
            let calm = *self.calm_since.get_or_insert_with(Instant::now);
            if calm.elapsed() >= self.resume_after {
                self.paused = false;
                self.calm_since = None;
                self.last_resume = Some(Instant::now());
                return PaceAction::Resume(format!(
                    "{}: memory below critical for {} s; resumed ({})",
                    self.label,
                    self.resume_after.as_secs(),
                    self.level.as_str()
                ));
            }
        }
        match self.level {
            PressureLevel::Warn => PaceAction::Delay(self.delay),
            _ => PaceAction::Continue,
        }
    }
}

#[cfg(test)]
mod pacer_tests {
    use super::*;

    #[test]
    fn pacer_slows_holds_and_pauses_under_pressure_then_recovers() {
        // This test's own shed flag, not the process-wide one.
        static SHED: AtomicBool = AtomicBool::new(false);
        let mut p = Pacer::new("test");
        p.enabled = true;
        p.shed_flag = Some(&SHED);
        p.grace = Duration::ZERO;
        p.apply(PressureLevel::Normal, "");
        assert_eq!(p.action(), PaceAction::Continue);
        p.apply(PressureLevel::Warn, "");
        assert_eq!(p.action(), PaceAction::Delay(Duration::from_millis(1)));
        p.apply(PressureLevel::Warn, "");
        assert_eq!(p.action(), PaceAction::Delay(Duration::from_millis(2)));
        assert!(SHED.load(Ordering::Relaxed));
        p.apply(PressureLevel::Critical, "");
        assert!(matches!(p.action(), PaceAction::Pause(_)));
        assert!(SHED.load(Ordering::Relaxed));
        p.resume_after = Duration::ZERO;
        p.apply(PressureLevel::Normal, "");
        assert!(matches!(p.action(), PaceAction::Resume(_)));
        assert_eq!(p.action(), PaceAction::Continue);
        assert!(!SHED.load(Ordering::Relaxed));
    }

    #[test]
    fn a_unit_test_pacer_never_sheds_growth_process_wide() {
        // Every runner in this process reads the process-wide flag: under
        // pressure a test's pacer must leave it alone, or another test's
        // network stops growing.
        let mut p = Pacer::new("test");
        p.enabled = true;
        p.apply(PressureLevel::Warn, "");
        assert!(matches!(p.action(), PaceAction::Delay(_)));
        p.apply(PressureLevel::Critical, "");
        assert!(!shed_optional_work());
    }

    #[test]
    fn a_pause_is_undone_only_after_a_calm_period_below_critical() {
        let mut p = Pacer::new("test");
        p.enabled = true;
        p.grace = Duration::ZERO;
        p.base_resume_after = Duration::from_secs(3600);
        p.apply(PressureLevel::Critical, "");
        assert!(matches!(p.action(), PaceAction::Pause(_)));

        // Back in the warning band but not yet settled: keep the pause.
        p.apply(PressureLevel::Warn, "");
        assert!(matches!(p.action(), PaceAction::Delay(_)));
        assert!(p.calm_since.is_some());

        // A relapse restarts the settling period.
        p.apply(PressureLevel::Critical, "");
        assert!(matches!(p.action(), PaceAction::Pause(_)));
        assert!(p.calm_since.is_none());

        // Settled in the warning band: resume once, then pace as usual.
        p.resume_after = Duration::ZERO;
        p.apply(PressureLevel::Warn, "");
        match p.action() {
            PaceAction::Resume(reason) => assert!(reason.contains("resumed (warn)"), "{reason}"),
            other => panic!("expected a resume, got {other:?}"),
        }
        assert!(matches!(p.action(), PaceAction::Delay(_)));
    }

    #[test]
    fn repeated_relapses_back_off_the_resume_up_to_a_ceiling() {
        let mut p = Pacer::new("test");
        p.enabled = true;
        p.grace = Duration::ZERO;
        p.base_resume_after = Duration::from_secs(30);
        p.max_resume_after = Duration::from_secs(100);
        let pause = |p: &mut Pacer| {
            p.apply(PressureLevel::Critical, "");
            assert!(matches!(p.action(), PaceAction::Pause(_)));
            p.resume_after
        };

        assert_eq!(pause(&mut p), Duration::from_secs(30));
        // Each relapse soon after a resume doubles the wait, up to the cap.
        p.last_resume = Some(Instant::now());
        assert_eq!(pause(&mut p), Duration::from_secs(60));
        p.last_resume = Some(Instant::now());
        assert_eq!(pause(&mut p), Duration::from_secs(100));
        p.last_resume = Some(Instant::now());
        assert_eq!(pause(&mut p), Duration::from_secs(100));
        // A pause long after the last resume starts from the base again.
        p.relapse_window = Duration::ZERO;
        assert_eq!(pause(&mut p), Duration::from_secs(30));
    }

    #[test]
    fn a_pacer_that_never_paused_never_resumes() {
        let mut p = Pacer::new("test");
        p.enabled = true;
        p.resume_after = Duration::ZERO;
        p.apply(PressureLevel::Warn, "");
        assert!(matches!(p.action(), PaceAction::Delay(_)));
        p.apply(PressureLevel::Normal, "");
        assert_eq!(p.action(), PaceAction::Continue);
    }
}

/// This process's share of the whole host's CPU time, in percent (0-100, the
/// scale of a host-wide CPU usage figure), averaged since the previous sample
/// at least a second earlier. `None` off Linux and on the first call.
///
/// A node's capacity should reflect load from everything else on the host:
/// counting the node's own simulation (parallel passes, idle Rayon workers
/// spinning) against it pushes the layers it hosts onto slower hosts.
pub fn own_process_cpu_share_pct() -> Option<f32> {
    struct Sample {
        at: Instant,
        ticks: u64,
        share: Option<f32>,
    }
    static LAST: OnceLock<Mutex<Option<Sample>>> = OnceLock::new();
    let ticks = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| process_cpu_ticks(&stat))?;
    let host_cpus = std::fs::read_to_string("/proc/stat")
        .ok()
        .map(|stat| online_cpu_count(&stat))
        .filter(|cpus| *cpus > 0)?;
    let now = Instant::now();
    let mut last = LAST
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match last.as_mut() {
        None => {
            *last = Some(Sample {
                at: now,
                ticks,
                share: None,
            });
            None
        }
        Some(prev) if now.duration_since(prev.at) < Duration::from_secs(1) => prev.share,
        Some(prev) => {
            let share = cpu_share_pct(
                ticks.saturating_sub(prev.ticks),
                now.duration_since(prev.at).as_secs_f64(),
                host_cpus,
            );
            *prev = Sample {
                at: now,
                ticks,
                share: Some(share),
            };
            Some(share)
        }
    }
}

/// `utime + stime` of a `/proc/<pid>/stat` line, in clock ticks. The command
/// name may hold spaces or parentheses, so fields are counted after the last
/// `)`.
fn process_cpu_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the name: state is field 3, utime field 14, stime field 15.
    let mut fields = rest.split_whitespace().skip(11);
    let utime: u64 = fields.next()?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

/// Online CPUs listed in `/proc/stat` (`cpu0`, `cpu1`, …).
fn online_cpu_count(stat: &str) -> usize {
    stat.lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_ascii_digit())
        })
        .count()
}

/// Percent of `host_cpus` kept busy by `ticks` of CPU time (USER_HZ = 100)
/// over `wall_s` seconds.
fn cpu_share_pct(ticks: u64, wall_s: f64, host_cpus: usize) -> f32 {
    if wall_s <= 0.0 || host_cpus == 0 {
        return 0.0;
    }
    let busy_s = ticks as f64 / 100.0;
    ((busy_s / (wall_s * host_cpus as f64)) * 100.0).clamp(0.0, 100.0) as f32
}

#[cfg(test)]
mod own_cpu_tests {
    use super::*;

    #[test]
    fn stat_ticks_skip_a_name_with_spaces_and_parens() {
        let stat = "4242 (nm (tokio) x) S 1 4242 4242 0 -1 4194560 100 0 0 0 \
                    1234 567 0 0 20 0 50 0 100 0 0";
        assert_eq!(process_cpu_ticks(stat), Some(1234 + 567));
        assert_eq!(process_cpu_ticks("garbage"), None);
    }

    #[test]
    fn online_cpus_count_numbered_lines_only() {
        let stat = "cpu  1 2 3\ncpu0 1 2 3\ncpu1 1 2 3\ncpu12 1\nintr 5\nctxt 9\n";
        assert_eq!(online_cpu_count(stat), 3);
    }

    #[test]
    fn share_scales_to_the_whole_host() {
        // 32 cores busy for 2 s on a 46-CPU host: ~69.6 %.
        let share = cpu_share_pct(32 * 2 * 100, 2.0, 46);
        assert!((share - 69.565).abs() < 0.01, "{share}");
        assert_eq!(cpu_share_pct(10, 0.0, 4), 0.0);
        assert_eq!(cpu_share_pct(10_000, 1.0, 4), 100.0);
    }
}
