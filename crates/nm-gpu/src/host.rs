// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Where nm-gpu looks: the proc tree, the `nvidia-smi` program, the lease
//! directory and the configuration file. Every path can be redirected by an
//! environment variable so tests (and containers with an unusual layout) can
//! point nm-gpu at fake trees.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default lease and request directory (created by the package's tmpfiles.d
/// entry with mode 1777).
pub const DEFAULT_RUN_DIR: &str = "/run/nm-gpu";
/// Default configuration file.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/neuralmimicry/nm-gpu.toml";
/// Default bound on one `nvidia-smi` call.
pub const DEFAULT_SMI_TIMEOUT: Duration = Duration::from_secs(5);

/// The host nm-gpu inspects.
#[derive(Clone, Debug)]
pub struct Host {
    /// Root of the proc tree (`/proc`; `NM_GPU_PROC_ROOT`).
    pub proc_root: PathBuf,
    /// The `nvidia-smi` program (`NM_GPU_NVIDIA_SMI`; found on `PATH` by default).
    pub nvidia_smi: OsString,
    /// Lease and release-request directory (`NM_GPU_RUN_DIR`).
    pub run_dir: PathBuf,
    /// Configuration file (`NM_GPU_CONFIG`).
    pub config_path: PathBuf,
    /// Upper bound on one `nvidia-smi` call (`NM_GPU_SMI_TIMEOUT_MS`).
    pub smi_timeout: Duration,
    /// `true` when nm-gpu runs in a pid namespace other than the host's (a
    /// container): `nvidia-smi` reports host pids, which cannot be matched
    /// with the pids nm-gpu sees, so Gail's servers and the leases' holders
    /// cannot be identified. Detected only on the real `/proc`;
    /// `NM_GPU_CONTAINER=0|1` overrides it (`0` for a `--pid=host` container).
    pub foreign_pid_namespace: bool,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            nvidia_smi: OsString::from("nvidia-smi"),
            run_dir: PathBuf::from(DEFAULT_RUN_DIR),
            config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
            smi_timeout: DEFAULT_SMI_TIMEOUT,
            foreign_pid_namespace: false,
        }
    }
}

/// Why an `nvidia-smi` call produced no usable output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmiError {
    /// The program is not installed (or not on `PATH`).
    NotInstalled,
    /// The call did not finish within the timeout and was killed.
    Timeout(Duration),
    /// The call exited unsuccessfully; carries the first line it printed
    /// (for example "Failed to initialize NVML: Driver/library version mismatch").
    Failed { code: Option<i32>, message: String },
    /// Spawning or reading failed for another reason.
    Io(String),
}

impl std::fmt::Display for SmiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "nvidia-smi is not installed"),
            Self::Timeout(t) => write!(f, "nvidia-smi did not answer within {} ms", t.as_millis()),
            Self::Failed { code, message } => match code {
                Some(code) => write!(f, "nvidia-smi exited with status {code}: {message}"),
                None => write!(f, "nvidia-smi was terminated by a signal: {message}"),
            },
            Self::Io(message) => write!(f, "nvidia-smi could not be run: {message}"),
        }
    }
}

impl std::error::Error for SmiError {}

/// Environment hooks that replace one of nm-gpu's policy inputs: test
/// fixtures, and `NM_GPU_CONTAINER` for a `--pid=host` container.
pub const ENV_HOOKS: [&str; 5] = [
    "NM_GPU_PROC_ROOT",
    "NM_GPU_NVIDIA_SMI",
    "NM_GPU_RUN_DIR",
    "NM_GPU_CONFIG",
    "NM_GPU_CONTAINER",
];

/// The [`ENV_HOOKS`] that are set, as `NAME="value"`, so a stray value a
/// service inherited is visible instead of silently changing the policy.
pub fn env_overrides(env: impl Fn(&str) -> Option<OsString>) -> Vec<String> {
    ENV_HOOKS
        .iter()
        .filter_map(|name| {
            env(name)
                .filter(|value| !value.is_empty())
                .map(|value| format!("{name}={:?}", value.to_string_lossy()))
        })
        .collect()
}

impl Host {
    /// The host as configured by the environment (see the field docs).
    pub fn from_env() -> Self {
        let mut host = Self::default();
        if let Some(value) = env_path("NM_GPU_PROC_ROOT") {
            host.proc_root = value;
        }
        if let Some(value) = std::env::var_os("NM_GPU_NVIDIA_SMI").filter(|v| !v.is_empty()) {
            host.nvidia_smi = value;
        }
        if let Some(value) = env_path("NM_GPU_RUN_DIR") {
            host.run_dir = value;
        }
        if let Some(value) = env_path("NM_GPU_CONFIG") {
            host.config_path = value;
        }
        if let Some(ms) = std::env::var("NM_GPU_SMI_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
        {
            host.smi_timeout = Duration::from_millis(ms);
        }
        host.foreign_pid_namespace = match std::env::var("NM_GPU_CONTAINER").ok().as_deref() {
            Some("1" | "true" | "yes") => true,
            Some("0" | "false" | "no") => false,
            _ => host.is_real_proc() && in_container(Path::new("/"), |name| std::env::var_os(name)),
        };
        host
    }

    /// `true` when the host is the real one (signals may be sent to its pids).
    pub fn is_real_proc(&self) -> bool {
        self.proc_root == Path::new("/proc")
    }

    /// Run `nvidia-smi` with `args`, bounded by [`Host::smi_timeout`]. The
    /// child is killed when it overruns; nothing long-lived is kept open.
    pub fn run_smi(&self, args: &[&str]) -> Result<String, SmiError> {
        run_bounded(&self.nvidia_smi, args, self.smi_timeout)
    }

    /// `true` while `pid` exists in the proc tree.
    pub fn pid_alive(&self, pid: u32) -> bool {
        pid != 0 && self.proc_root.join(pid.to_string()).is_dir()
    }

    /// The uid owning `pid`'s proc entry, or `None` when it is gone.
    pub fn pid_owner(&self, pid: u32) -> Option<u32> {
        if pid == 0 {
            return None;
        }
        let meta = std::fs::metadata(self.proc_root.join(pid.to_string())).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(meta.uid())
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            Some(0)
        }
    }

    /// When `pid` started (clock ticks after boot: field 22 of
    /// `/proc/<pid>/stat`), or `None` when it cannot be read. Together with
    /// the pid it names one process; a reused pid has another start time.
    pub fn pid_start_time(&self, pid: u32) -> Option<u64> {
        if pid == 0 {
            return None;
        }
        let stat =
            std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat")).ok()?;
        // The command name (field 2) is in parentheses and may contain
        // spaces or parentheses itself: count from the last ')'.
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(19)?.parse().ok()
    }

    /// The process name the kernel reports (`/proc/<pid>/comm`).
    pub fn comm(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("comm"))
            .ok()
            .map(|name| name.trim_end_matches('\n').to_string())
    }

    /// The argument vector of `pid`, or `None` when it cannot be read.
    /// llama.cpp's `LLAMA_ARG_*` settings that decide whether a server
    /// fits itself to free VRAM, read from the process environment as the
    /// equivalent arguments. Empty when the environment is unreadable
    /// (another user's process, unless we are root).
    pub fn llama_env_args(&self, pid: u32) -> Vec<String> {
        let Ok(bytes) = std::fs::read(self.proc_root.join(pid.to_string()).join("environ")) else {
            return Vec::new();
        };
        let mut args = Vec::new();
        for entry in bytes.split(|b| *b == 0) {
            let entry = String::from_utf8_lossy(entry);
            let Some((key, value)) = entry.split_once('=') else {
                continue;
            };
            let flag = match key {
                "LLAMA_ARG_FIT" => "--fit",
                "LLAMA_ARG_FIT_TARGET" => "--fit-target",
                "LLAMA_ARG_FIT_CTX" => "--fit-ctx",
                "LLAMA_ARG_N_GPU_LAYERS" => "-ngl",
                "LLAMA_ARG_CTX_SIZE" => "-c",
                _ => continue,
            };
            args.push(format!("{flag}={value}"));
        }
        args
    }

    /// The process's arguments for the fit check: argv with the
    /// environment's `LLAMA_ARG_*` settings inserted after argv[0], so an
    /// argument on the command line still wins (as in llama.cpp).
    pub fn effective_cmdline(&self, pid: u32) -> Option<Vec<String>> {
        let mut args = self.cmdline(pid)?;
        let env = self.llama_env_args(pid);
        if !env.is_empty() {
            args.splice(1.min(args.len())..1.min(args.len()), env);
        }
        Some(args)
    }

    /// `true` when the caller may act for `pid`: root, or the pid's owner.
    pub fn may_act_for(&self, pid: u32) -> bool {
        let uid = current_uid();
        uid == 0 || self.pid_owner(pid) == Some(uid)
    }

    pub fn cmdline(&self, pid: u32) -> Option<Vec<String>> {
        let bytes = std::fs::read(self.proc_root.join(pid.to_string()).join("cmdline")).ok()?;
        if bytes.is_empty() {
            return None;
        }
        Some(
            bytes
                .split(|b| *b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect(),
        )
    }

    /// Directory holding one entry per NVIDIA GPU the kernel driver knows.
    pub fn nvidia_gpus_dir(&self) -> PathBuf {
        self.proc_root.join("driver/nvidia/gpus")
    }

    /// Kernel driver version file.
    pub fn nvidia_version_file(&self) -> PathBuf {
        self.proc_root.join("driver/nvidia/version")
    }
}

/// `true` inside a container (`root` is `/` outside tests): podman and
/// docker marker files, the `container` variable podman, systemd-nspawn and
/// LXC set, systemd's `/run/systemd/container`, a Kubernetes pod's service
/// variables, a nested pid namespace (`NSpid:` with more than one pid) or a
/// container runtime's cgroup (k3s/containerd, docker, podman, LXC), or an
/// overlay root filesystem (container images; a runc container with a
/// private cgroup namespace shows only `0::/`). A container on another root
/// filesystem with a private cgroup namespace and no marker is not
/// recognised: the unaccounted-VRAM check then covers it only while Gail's
/// servers are resident.
pub fn in_container(root: &Path, env: impl Fn(&str) -> Option<OsString>) -> bool {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    if root.join("run/.containerenv").exists()
        || root.join(".dockerenv").exists()
        || root.join("run/systemd/container").exists()
        || set("container")
        || set("KUBERNETES_SERVICE_HOST")
    {
        return true;
    }
    let nested_pid_ns = std::fs::read_to_string(root.join("proc/self/status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("NSpid:"))
                .map(|pids| pids.split_whitespace().count() > 1)
        })
        .unwrap_or(false);
    let runtime_cgroup = std::fs::read_to_string(root.join("proc/self/cgroup"))
        .ok()
        .is_some_and(|cgroup| {
            cgroup.lines().any(|line| {
                let path = line.splitn(3, ':').nth(2).unwrap_or("");
                // Container scopes, not host units such as docker.service.
                [
                    "kubepods",
                    "cri-containerd-",
                    "crio-",
                    "/docker/",
                    "docker-",
                    "libpod-",
                    "/lxc/",
                    "lxc.payload",
                ]
                .iter()
                .any(|marker| path.contains(marker))
            })
        });
    let overlay_root = std::fs::read_to_string(root.join("proc/self/mountinfo"))
        .ok()
        .is_some_and(|mounts| {
            mounts.lines().any(|line| {
                let mut halves = line.splitn(2, " - ");
                let left = halves.next().unwrap_or("");
                let right = halves.next().unwrap_or("");
                left.split_whitespace().nth(4) == Some("/")
                    && right.split_whitespace().next() == Some("overlay")
            })
        });
    nested_pid_ns || runtime_cgroup || overlay_root
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Run `program args`, return its standard output, kill it after `timeout`.
pub fn run_bounded(
    program: &OsString,
    args: &[&str],
    timeout: Duration,
) -> Result<String, SmiError> {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SmiError::NotInstalled);
        }
        Err(error) => return Err(SmiError::Io(error.to_string())),
    };
    // Drain both pipes on their own threads so a chatty child cannot block
    // on a full pipe while we wait for it.
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                abandon(child);
                return Err(SmiError::Timeout(timeout));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                abandon(child);
                return Err(SmiError::Io(error.to_string()));
            }
        }
    };
    let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    if status.success() {
        Ok(out)
    } else {
        let message = out
            .lines()
            .chain(err.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("no output")
            .to_string();
        Err(SmiError::Failed {
            code: status.code(),
            message,
        })
    }
}

/// How long a killed child gets to exit before it is left to a reaper thread.
const KILL_GRACE: Duration = Duration::from_millis(500);

/// Kill `child` and reap it, without waiting longer than [`KILL_GRACE`]: an
/// `nvidia-smi` stuck in the kernel (uninterruptible sleep, as in a GPU hang)
/// ignores SIGKILL, and a blocking wait would hang every caller with it. Such
/// a child is reaped by a detached thread whenever it finally exits.
fn abandon(mut child: std::process::Child) {
    let _ = child.kill();
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

fn drain<R: Read + Send + 'static>(mut reader: R) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Milliseconds since the Unix epoch.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The calling user's id (0 on platforms without one).
pub fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

#[cfg(test)]
mod llama_env_tests {
    use super::*;

    #[test]
    fn llama_env_settings_count_but_the_command_line_wins() {
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-environ-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let dir = root.join("4242");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cmdline"),
            b"llama-server\0-ngl\0999\0-c\08192\0".as_slice(),
        )
        .unwrap();
        std::fs::write(
            dir.join("environ"),
            b"HOME=/x\0LLAMA_ARG_FIT=on\0".as_slice(),
        )
        .unwrap();
        let host = Host {
            proc_root: root.clone(),
            ..Host::default()
        };
        let args = host.effective_cmdline(4242).unwrap();
        assert_eq!(args[1], "--fit=on");
        assert!(crate::policy::uses_fit(&args));
        std::fs::write(
            dir.join("cmdline"),
            b"llama-server\0-ngl\0999\0-c\08192\0--fit\0off\0".as_slice(),
        )
        .unwrap();
        let args = host.effective_cmdline(4242).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(!crate::policy::uses_fit(&args));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_not_installed() {
        let result = run_bounded(
            &OsString::from("/nonexistent/nm-gpu-test/nvidia-smi"),
            &[],
            Duration::from_secs(1),
        );
        assert_eq!(result, Err(SmiError::NotInstalled));
    }

    #[cfg(unix)]
    #[test]
    fn an_overrunning_program_is_killed_at_the_timeout() {
        let start = Instant::now();
        let result = run_bounded(
            &OsString::from("sleep"),
            &["10"],
            Duration::from_millis(200),
        );
        assert!(matches!(result, Err(SmiError::Timeout(_))), "{result:?}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_program_reports_its_first_line() {
        let result = run_bounded(
            &OsString::from("sh"),
            &[
                "-c",
                "echo 'Failed to initialize NVML: Driver/library version mismatch'; exit 18",
            ],
            Duration::from_secs(5),
        );
        assert_eq!(
            result,
            Err(SmiError::Failed {
                code: Some(18),
                message: "Failed to initialize NVML: Driver/library version mismatch".into()
            })
        );
    }

    // Review finding 6: k3s/containerd and LXC were not recognised.
    #[test]
    fn environment_hooks_are_reported() {
        let none = env_overrides(|_| None);
        assert!(none.is_empty());
        let set = env_overrides(|name| match name {
            "NM_GPU_CONFIG" => Some(OsString::from("/tmp/x.toml")),
            "NM_GPU_RUN_DIR" => Some(OsString::new()),
            "NM_GPU_CONTAINER" => Some(OsString::from("0")),
            "NM_GPU_SMI_TIMEOUT_MS" => Some(OsString::from("2000")),
            _ => None,
        });
        // Empty values are unset; the timeout is an ordinary setting.
        assert_eq!(
            set,
            vec![
                "NM_GPU_CONFIG=\"/tmp/x.toml\"".to_string(),
                "NM_GPU_CONTAINER=\"0\"".to_string()
            ]
        );
    }

    #[test]
    fn containers_are_recognised_beyond_podman_and_docker() {
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-container-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(root.join("proc/self")).unwrap();
        let none = |_: &str| None;
        let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        // A host process (even in docker.service) is not in a container.
        write("proc/self/status", "Name:\tnm-gpu\nNSpid:\t4242\n");
        write("proc/self/cgroup", "0::/system.slice/docker.service\n");
        assert!(!in_container(&root, none));
        // A k3s pod: containerd's scope under kubepods.
        write(
            "proc/self/cgroup",
            "0::/kubepods.slice/kubepods-besteffort.slice/cri-containerd-0123.scope\n",
        );
        assert!(in_container(&root, none));
        // LXC (cgroup v1 path).
        write("proc/self/cgroup", "12:pids:/lxc/web01\n");
        assert!(in_container(&root, none));
        // A nested pid namespace seen from a host /proc.
        write("proc/self/cgroup", "0::/\n");
        write("proc/self/status", "Name:\tnm-gpu\nNSpid:\t4242\t7\n");
        assert!(in_container(&root, none));
        write("proc/self/status", "Name:\tnm-gpu\nNSpid:\t7\n");
        assert!(!in_container(&root, none));
        // A pod's service variables, or systemd's container marker.
        assert!(in_container(&root, |name: &str| {
            (name == "KUBERNETES_SERVICE_HOST").then(|| OsString::from("10.43.0.1"))
        }));
        // A runc container with a private cgroup namespace: only its
        // overlay root gives it away (round 2, item 5).
        write(
            "proc/self/mountinfo",
            "1220 1100 0:120 / / rw,relatime - overlay overlay rw,lowerdir=/l,upperdir=/u\n",
        );
        assert!(in_container(&root, none));
        write(
            "proc/self/mountinfo",
            "29 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n",
        );
        assert!(!in_container(&root, none));
        std::fs::create_dir_all(root.join("run/systemd")).unwrap();
        write("run/systemd/container", "lxc\n");
        assert!(in_container(&root, none));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_start_time_is_field_22_even_with_odd_command_names() {
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-stat-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(root.join("7")).unwrap();
        std::fs::write(
            root.join("7/stat"),
            "7 (x) (y z) S 1 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 98765 1000 100\n",
        )
        .unwrap();
        let host = Host {
            proc_root: root.clone(),
            ..Host::default()
        };
        assert_eq!(host.pid_start_time(7), Some(98765));
        assert_eq!(host.pid_start_time(8), None);
        // The real proc tree: our own process has a start time.
        assert!(Host::default().pid_start_time(std::process::id()).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}
