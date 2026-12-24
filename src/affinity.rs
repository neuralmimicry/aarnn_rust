// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#[cfg(feature = "core_affinity")]
use std::sync::OnceLock;
#[cfg(feature = "core_affinity")]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "core_affinity")]
fn parse_env_bool(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "y" | "on" => true,
            "0" | "false" | "no" | "n" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

#[cfg(feature = "core_affinity")]
fn parse_env_usize_list(name: &str) -> Option<Vec<usize>> {
    let raw = std::env::var(name).ok()?;
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(v) = trimmed.parse::<usize>() {
            out.push(v);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Pin runtime threads to rotating cores. Off unless `NM_CORE_AFFINITY_ROTATE`
/// asks for it: a pinned thread sees one CPU, and with more runtime threads
/// than cores two busy step threads end up sharing one core while the rest
/// idle.
#[cfg(feature = "core_affinity")]
#[allow(dead_code)]
pub fn affinity_rotation_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_env_bool("NM_CORE_AFFINITY_ROTATE", false))
}

#[cfg(not(feature = "core_affinity"))]
#[allow(dead_code)]
pub fn affinity_rotation_enabled() -> bool {
    false
}

#[cfg(feature = "core_affinity")]
fn configured_core_ids() -> &'static Vec<core_affinity::CoreId> {
    static CORE_IDS: OnceLock<Vec<core_affinity::CoreId>> = OnceLock::new();
    CORE_IDS.get_or_init(|| {
        let available = core_affinity::get_core_ids().unwrap_or_default();
        if available.is_empty() {
            return Vec::new();
        }
        let selected = parse_env_usize_list("NM_CORE_AFFINITY_LIST");
        if let Some(indices) = selected {
            let mut out = Vec::new();
            for wanted in indices {
                if let Some(core) = available.iter().find(|c| c.id == wanted).cloned() {
                    out.push(core);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        available
    })
}

#[cfg(feature = "core_affinity")]
fn set_next_core() -> Option<usize> {
    static NEXT_CORE: AtomicUsize = AtomicUsize::new(0);
    if !affinity_rotation_enabled() {
        return None;
    }
    let cores = configured_core_ids();
    if cores.is_empty() {
        return None;
    }
    let idx = NEXT_CORE.fetch_add(1, Ordering::Relaxed) % cores.len();
    let core = cores.get(idx).cloned()?;
    // Settle the process figure before this thread narrows its own mask.
    let _ = process_parallelism();
    let _ = core_affinity::set_for_current(core);
    Some(core.id)
}

pub fn apply_rotating_current_thread(_label: &str) -> Option<usize> {
    #[cfg(feature = "core_affinity")]
    {
        set_next_core()
    }
    #[cfg(not(feature = "core_affinity"))]
    {
        None
    }
}

pub fn configure_tokio_runtime_affinity(
    builder: &mut tokio::runtime::Builder,
    _pool_label: &'static str,
) {
    #[cfg(feature = "core_affinity")]
    {
        if affinity_rotation_enabled() {
            builder.on_thread_start(move || {
                let _ = set_next_core();
            });
        }
    }
    #[cfg(not(feature = "core_affinity"))]
    {
        let _ = builder;
    }
}

/// CPUs this process may use: the main thread's affinity mask, limited by any
/// cgroup v2 CPU quota. Unlike [`std::thread::available_parallelism`], the
/// answer does not depend on the calling thread, which may be pinned to one
/// core (that read made every Rayon pass in the runner serial).
pub fn process_parallelism() -> usize {
    static CPUS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CPUS.get_or_init(detect_process_parallelism)
}

/// Widens the calling thread's CPU mask to the process's, read now: a
/// cpuset changed while the process runs applies to the next thread that
/// calls this. A new thread inherits the mask of the thread that spawned it,
/// so a pool built from a pinned thread (`NM_CORE_AFFINITY_ROTATE`, a GA
/// worker) would otherwise run on that thread's one core.
///
/// The process's mask is the main thread's, which this crate never pins
/// (rotation pins runtime workers and step threads). With rotation on, the
/// mask is narrowed to the cores it rotates over (`NM_CORE_AFFINITY_LIST`)
/// when any of them are in it. A no-op off Linux.
#[allow(dead_code)]
pub fn widen_current_thread_to_process() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let size = std::mem::size_of::<libc::cpu_set_t>();
        // SAFETY: `cpu_set_t` is plain data and all zeroes is an empty set;
        // the kernel reads and writes at most `size` bytes of it, and 0 is
        // the calling thread.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(libc::getpid(), size, &mut set) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(feature = "core_affinity")]
            if affinity_rotation_enabled() {
                let mut listed: libc::cpu_set_t = std::mem::zeroed();
                for core in configured_core_ids() {
                    if core.id < libc::CPU_SETSIZE as usize && libc::CPU_ISSET(core.id, &set) {
                        libc::CPU_SET(core.id, &mut listed);
                    }
                }
                if libc::CPU_COUNT(&listed) > 0 {
                    set = listed;
                }
            }
            if libc::sched_setaffinity(0, size, &set) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

fn detect_process_parallelism() -> usize {
    let here = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1);
    #[cfg(target_os = "linux")]
    {
        if let Some(mask) = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
                    .and_then(|list| count_cpu_list(list.trim()))
            })
        {
            let quota = std::fs::read_to_string("/proc/self/cgroup")
                .ok()
                .and_then(|cgroups| {
                    cgroup_v2_cpu_limit(&cgroups, |path| std::fs::read_to_string(path).ok())
                });
            return quota.map_or(mask, |limit| mask.min(limit)).max(1);
        }
    }
    here
}

/// Number of CPUs in a kernel CPU list such as `0-3,8,10-11`.
fn count_cpu_list(list: &str) -> Option<usize> {
    let mut count = 0usize;
    for part in list.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((lo, hi)) => {
                let lo: usize = lo.trim().parse().ok()?;
                let hi: usize = hi.trim().parse().ok()?;
                count += hi.checked_sub(lo)? + 1;
            }
            None => {
                part.parse::<usize>().ok()?;
                count += 1;
            }
        }
    }
    (count > 0).then_some(count)
}

/// Tightest `cpu.max` quota (rounded up to whole CPUs) on the cgroup v2 path
/// of this process and its ancestors; `None` without a quota.
fn cgroup_v2_cpu_limit(
    proc_cgroup: &str,
    read: impl Fn(&std::path::Path) -> Option<String>,
) -> Option<usize> {
    let rel = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let mut dir = std::path::PathBuf::from("/sys/fs/cgroup");
    dir.push(rel.trim_start_matches('/'));
    let mut limit: Option<usize> = None;
    loop {
        if let Some(text) = read(&dir.join("cpu.max")) {
            let mut fields = text.split_whitespace();
            if let (Some(quota), Some(period)) = (fields.next(), fields.next())
                && let (Ok(quota), Ok(period)) = (quota.parse::<u64>(), period.parse::<u64>())
                && quota > 0
                && period > 0
            {
                let cpus = quota.div_ceil(period).max(1) as usize;
                limit = Some(limit.map_or(cpus, |l| l.min(cpus)));
            }
        }
        if dir.as_path() == std::path::Path::new("/sys/fs/cgroup") || !dir.pop() {
            break;
        }
    }
    limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_lists_count_ranges_and_singles() {
        assert_eq!(count_cpu_list("0-45"), Some(46));
        assert_eq!(count_cpu_list("0-3,8,10-11"), Some(7));
        assert_eq!(count_cpu_list("43"), Some(1));
        assert_eq!(count_cpu_list(""), None);
        assert_eq!(count_cpu_list("4-2"), None);
    }

    #[test]
    fn cgroup_quota_takes_the_tightest_ancestor() {
        let files = std::collections::HashMap::from([
            (
                "/sys/fs/cgroup/kubepods/pod1/cpu.max".to_string(),
                "max 100000\n".to_string(),
            ),
            (
                "/sys/fs/cgroup/kubepods/cpu.max".to_string(),
                "250000 100000\n".to_string(),
            ),
            (
                "/sys/fs/cgroup/cpu.max".to_string(),
                "800000 100000\n".to_string(),
            ),
        ]);
        let read = |p: &std::path::Path| files.get(p.to_str().unwrap()).cloned();
        assert_eq!(cgroup_v2_cpu_limit("0::/kubepods/pod1\n", read), Some(3));
        assert_eq!(
            cgroup_v2_cpu_limit("0::/\n", |_| Some("max 100000".into())),
            None
        );
        assert_eq!(cgroup_v2_cpu_limit("1:cpu:/x\n", |_| None), None);
    }

    /// The figure the runner sizes its Rayon work from must not shrink to one
    /// CPU on a pinned thread, where `available_parallelism` does.
    #[cfg(all(
        target_os = "linux",
        any(feature = "parallel", feature = "core_affinity")
    ))]
    #[test]
    fn pinned_thread_still_sees_the_process_cpus() {
        let unpinned = detect_process_parallelism();
        let Some(core) = core_affinity::get_core_ids()
            .unwrap_or_default()
            .into_iter()
            .next()
        else {
            return;
        };
        let (here, process) = std::thread::spawn(move || {
            assert!(core_affinity::set_for_current(core));
            (
                std::thread::available_parallelism().map_or(1, |n| n.get()),
                detect_process_parallelism(),
            )
        })
        .join()
        .unwrap();
        assert_eq!(here, 1, "a pinned thread sees its own one-core mask");
        assert_eq!(process, unpinned);
    }
}
