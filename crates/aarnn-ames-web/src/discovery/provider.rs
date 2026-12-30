// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Where discovery jobs run. A provider answers whether there is room for a
//! job now, submits it, polls it and cancels it. Every call is blocking and
//! bounded (commands are killed after `CMD_TIMEOUT`); the loop calls them on
//! blocking workers, never on the request path.
//!
//! - [`SlurmProvider`]: the `swarmhpc` cluster, partition `compute`. A job
//!   asks for its memory (`--mem`; the cluster sets no default, so a job
//!   without it would claim the whole node), a few CPUs, a time limit and a
//!   large `--nice`; it runs only on nodes the owner allowed
//!   (`AMES_DISCOVERY_SLURM_NODES`, none by default), only on an idle one,
//!   and never while another user's job is pending (Gail training and the
//!   shared brain come first).
//! - [`LocalProvider`]: a child process on this host under `nice -n 19` and
//!   an address-space limit, one at a time. For development.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const CMD_TIMEOUT: Duration = Duration::from_secs(15);
/// Job name prefix: jobs with it are ours.
pub const JOB_PREFIX: &str = "ames-disc-";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub task_id: String,
    /// The `ames` arguments (after the binary).
    pub args: Vec<String>,
    /// The job's directory: the harness writes `out/digest.json` there.
    pub dir: PathBuf,
    pub cpus: u32,
    pub mem_mb: u64,
    pub time_limit_s: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum JobState {
    Pending,
    Running,
    Done,
    Failed(String),
    /// The provider no longer knows it (a restart, or accounting gone): the
    /// loop decides from the job's output.
    Gone,
}

/// Whether a job may start now, and why not.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Room {
    pub ok: bool,
    pub reason: String,
    /// Nodes it may run on (Slurm), best first.
    pub nodes: Vec<String>,
    /// Other users' jobs waiting in the partition.
    pub foreign_pending: u32,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    /// Room for a job of `mem_mb`, avoiding hosts in `exclude` (capacity
    /// signals).
    fn room(&self, mem_mb: u64, exclude: &BTreeSet<String>) -> Room;
    fn submit(&self, spec: &JobSpec, nodes: &[String]) -> Result<String, String>;
    fn poll(&self, handle: &str) -> JobState;
    fn cancel(&self, handle: &str) -> Result<(), String>;
}

/// Runs a command with a timeout; stdout capped at 256 KiB.
///
/// A spawn that fails with "text file busy" is retried briefly: a process
/// forked while the executable was still open for writing (an install of a
/// new harness, or another thread writing a script) holds it until that
/// process execs, which takes milliseconds.
pub fn run_cmd(program: &Path, args: &[String]) -> Result<String, String> {
    let mut attempt = 0u32;
    let mut child = loop {
        match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => break child,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 20 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("{}: {e}", program.display())),
        }
    };
    let deadline = Instant::now() + CMD_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(o) = child.stdout.as_mut() {
                    let _ = o.take(256 * 1024).read_to_string(&mut out);
                }
                if status.success() {
                    return Ok(out);
                }
                let mut err = String::new();
                if let Some(e) = child.stderr.as_mut() {
                    let _ = e.take(4096).read_to_string(&mut err);
                }
                return Err(format!(
                    "{} exited {status}: {}",
                    program.display(),
                    err.trim().chars().take(400).collect::<String>()
                ));
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} timed out", program.display()));
            }
            Err(e) => return Err(format!("{}: {e}", program.display())),
        }
    }
}

/// Single-quoted for `sh`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---------------------------------------------------------------- Slurm

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlurmConfig {
    pub partition: String,
    /// Nodes discovery may use; empty means none (the owner chooses).
    pub nodes: Vec<String>,
    /// `--nice` (lower priority than every other job).
    pub nice: u32,
    /// Idle allowed nodes required before submitting.
    pub min_idle: u32,
    /// Directory of `sbatch`, `squeue`, `sinfo`, `scontrol`, `scancel`
    /// (default: found on PATH).
    pub bin_dir: Option<PathBuf>,
    /// The `ames` binary on the compute nodes.
    pub ames_bin: String,
}

impl Default for SlurmConfig {
    fn default() -> Self {
        Self {
            partition: "compute".into(),
            nodes: Vec::new(),
            nice: 5000,
            min_idle: 1,
            bin_dir: None,
            ames_bin: "ames".into(),
        }
    }
}

pub struct SlurmProvider {
    pub cfg: SlurmConfig,
}

impl SlurmProvider {
    fn bin(&self, name: &str) -> PathBuf {
        match &self.cfg.bin_dir {
            Some(d) => d.join(name),
            None => PathBuf::from(name),
        }
    }

    /// `ames` command line for `--wrap`, every argument quoted. Nice 19, as
    /// for the local provider: discovery runs on hosts that also serve Gail's
    /// models, and must take only CPU time nobody else wants.
    pub fn wrap(&self, spec: &JobSpec) -> String {
        std::iter::once("exec nice -n 19".to_string())
            .chain(std::iter::once(sh_quote(&self.cfg.ames_bin)))
            .chain(spec.args.iter().map(|a| sh_quote(a)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn sbatch_args(&self, spec: &JobSpec, node: &str) -> Vec<String> {
        let t = spec.time_limit_s.clamp(60, 86_400);
        vec![
            "--parsable".into(),
            format!("--partition={}", self.cfg.partition),
            format!("--job-name={JOB_PREFIX}{}", spec.task_id),
            format!("--nice={}", self.cfg.nice),
            "--nodes=1".into(),
            "--ntasks=1".into(),
            format!("--nodelist={node}"),
            format!("--cpus-per-task={}", spec.cpus.max(1)),
            format!("--mem={}M", spec.mem_mb.max(256)),
            format!("--time={}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60),
            format!("--chdir={}", spec.dir.display()),
            format!("--output={}", spec.dir.join("slurm-%j.out").display()),
            "--export=NONE".into(),
            format!("--wrap={}", self.wrap(spec)),
        ]
    }
}

impl Provider for SlurmProvider {
    fn name(&self) -> &'static str {
        "slurm"
    }

    fn room(&self, mem_mb: u64, exclude: &BTreeSet<String>) -> Room {
        if self.cfg.nodes.is_empty() {
            return Room {
                reason: "no Slurm nodes are allowed (AMES_DISCOVERY_SLURM_NODES is empty)".into(),
                ..Room::default()
            };
        }
        let p = format!("--partition={}", self.cfg.partition);
        let pending = match run_cmd(
            &self.bin("squeue"),
            &[
                "-h".into(),
                p.clone(),
                "-t".into(),
                "PENDING".into(),
                "-o".into(),
                "%i|%j".into(),
            ],
        ) {
            Ok(out) => out
                .lines()
                .filter(|l| {
                    l.split('|')
                        .nth(1)
                        .is_some_and(|name| !name.trim().starts_with(JOB_PREFIX))
                })
                .count() as u32,
            Err(e) => {
                return Room {
                    reason: format!("squeue: {e}"),
                    ..Room::default()
                };
            }
        };
        if pending > 0 {
            return Room {
                reason: format!(
                    "{pending} other job(s) pending in {}: Gail training and the shared brain go first",
                    self.cfg.partition
                ),
                foreign_pending: pending,
                ..Room::default()
            };
        }
        let nodes = match run_cmd(
            &self.bin("sinfo"),
            &["-h".into(), "-N".into(), p, "-o".into(), "%N|%T|%m".into()],
        ) {
            Ok(out) => out,
            Err(e) => {
                return Room {
                    reason: format!("sinfo: {e}"),
                    ..Room::default()
                };
            }
        };
        let mut idle: Vec<String> = nodes
            .lines()
            .filter_map(|l| {
                let mut f = l.split('|');
                let (n, state, mem) = (f.next()?.trim(), f.next()?.trim(), f.next()?.trim());
                let mem: u64 = mem.trim_end_matches('+').parse().ok()?;
                (state.eq_ignore_ascii_case("idle")
                    && mem >= mem_mb
                    && self.cfg.nodes.iter().any(|a| a == n)
                    && !exclude.contains(n))
                .then(|| n.to_string())
            })
            .collect();
        idle.sort();
        idle.dedup();
        if (idle.len() as u32) < self.cfg.min_idle.max(1) {
            return Room {
                reason: format!(
                    "{} idle allowed node(s) with {mem_mb} MB free, {} needed",
                    idle.len(),
                    self.cfg.min_idle.max(1)
                ),
                nodes: idle,
                ..Room::default()
            };
        }
        Room {
            ok: true,
            reason: format!("idle: {}", idle.join(", ")),
            nodes: idle,
            foreign_pending: 0,
        }
    }

    fn submit(&self, spec: &JobSpec, nodes: &[String]) -> Result<String, String> {
        let node = nodes.first().ok_or("no node to run on")?;
        std::fs::create_dir_all(&spec.dir).map_err(|e| format!("{}: {e}", spec.dir.display()))?;
        let out = run_cmd(&self.bin("sbatch"), &self.sbatch_args(spec, node))?;
        let id = out
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("sbatch answered {:?}", out.trim()));
        }
        Ok(id)
    }

    fn poll(&self, handle: &str) -> JobState {
        if !handle.bytes().all(|b| b.is_ascii_digit()) || handle.is_empty() {
            return JobState::Gone;
        }
        match run_cmd(
            &self.bin("squeue"),
            &[
                "-h".into(),
                "-j".into(),
                handle.into(),
                "-o".into(),
                "%T".into(),
            ],
        ) {
            Ok(out) if !out.trim().is_empty() => {
                return match out.trim().to_ascii_uppercase().as_str() {
                    "PENDING" | "CONFIGURING" => JobState::Pending,
                    "RUNNING" | "COMPLETING" => JobState::Running,
                    "COMPLETED" => JobState::Done,
                    s => JobState::Failed(s.to_ascii_lowercase()),
                };
            }
            _ => {}
        }
        // No accounting database: scontrol remembers finished jobs for a
        // while (MinJobAge).
        match run_cmd(
            &self.bin("scontrol"),
            &["show".into(), "job".into(), handle.into()],
        ) {
            Ok(out) => {
                let state = out
                    .split_whitespace()
                    .find_map(|w| w.strip_prefix("JobState="))
                    .unwrap_or("")
                    .to_ascii_uppercase();
                match state.as_str() {
                    "" => JobState::Gone,
                    "COMPLETED" => JobState::Done,
                    "PENDING" => JobState::Pending,
                    "RUNNING" | "COMPLETING" => JobState::Running,
                    s => JobState::Failed(s.to_ascii_lowercase()),
                }
            }
            Err(_) => JobState::Gone,
        }
    }

    fn cancel(&self, handle: &str) -> Result<(), String> {
        if !handle.bytes().all(|b| b.is_ascii_digit()) || handle.is_empty() {
            return Err("not a Slurm job id".into());
        }
        run_cmd(&self.bin("scancel"), &[handle.to_string()]).map(|_| ())
    }
}

// ---------------------------------------------------------------- local

pub struct LocalProvider {
    pub ames_bin: String,
    /// Address-space limit for the child (KiB).
    pub limit_kib: u64,
    children: Mutex<HashMap<String, Child>>,
}

impl LocalProvider {
    pub fn new(ames_bin: impl Into<String>, mem_mb: u64) -> Self {
        Self {
            ames_bin: ames_bin.into(),
            // Address space, not resident memory: allow for thread stacks
            // and allocator arenas.
            limit_kib: mem_mb.saturating_mul(1024).saturating_mul(2),
            children: Mutex::new(HashMap::new()),
        }
    }

    fn running(&self) -> usize {
        let mut c = self.children.lock().unwrap_or_else(|p| p.into_inner());
        c.values_mut()
            .filter_map(|ch| ch.try_wait().ok())
            .filter(Option::is_none)
            .count()
    }
}

impl Provider for LocalProvider {
    fn name(&self) -> &'static str {
        "local"
    }

    fn room(&self, _mem_mb: u64, exclude: &BTreeSet<String>) -> Room {
        let host = aarnn_fpaa_orchestrator::gateway::local_hostname();
        if exclude.contains(&host) {
            return Room {
                reason: format!("{host} is under memory pressure"),
                ..Room::default()
            };
        }
        if self.running() > 0 {
            return Room {
                reason: "a local job is running (one at a time)".into(),
                ..Room::default()
            };
        }
        Room {
            ok: true,
            reason: format!("local on {host}"),
            nodes: vec![host],
            foreign_pending: 0,
        }
    }

    fn submit(&self, spec: &JobSpec, _nodes: &[String]) -> Result<String, String> {
        std::fs::create_dir_all(&spec.dir).map_err(|e| format!("{}: {e}", spec.dir.display()))?;
        let log =
            std::fs::File::create(spec.dir.join("job.log")).map_err(|e| format!("job log: {e}"))?;
        let err = log.try_clone().map_err(|e| format!("job log: {e}"))?;
        let child = Command::new("sh")
            .arg("-c")
            .arg("ulimit -v \"$1\" 2>/dev/null; shift; exec nice -n 19 \"$@\"")
            .arg("sh")
            .arg(self.limit_kib.to_string())
            .arg(&self.ames_bin)
            .args(&spec.args)
            .current_dir(&spec.dir)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("spawn: {e}"))?;
        let handle = format!("local-{}", spec.task_id);
        self.children
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(handle.clone(), child);
        Ok(handle)
    }

    fn poll(&self, handle: &str) -> JobState {
        let mut c = self.children.lock().unwrap_or_else(|p| p.into_inner());
        let Some(ch) = c.get_mut(handle) else {
            return JobState::Gone;
        };
        match ch.try_wait() {
            Ok(None) => JobState::Running,
            Ok(Some(s)) => {
                c.remove(handle);
                if s.success() {
                    JobState::Done
                } else {
                    JobState::Failed(format!("exit {s}"))
                }
            }
            Err(e) => JobState::Failed(e.to_string()),
        }
    }

    fn cancel(&self, handle: &str) -> Result<(), String> {
        let mut c = self.children.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut ch) = c.remove(handle) {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tempdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ames-provider-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// These tests write executable scripts and spawn children. A fork in one test while
    /// another still has its new script open for writing leaks that write descriptor into
    /// the child until it execs, and an exec of the script in that window fails with
    /// ETXTBSY (exit 126 through `sh`/`nice`). Run them one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn script(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn spec(dir: &Path) -> JobSpec {
        JobSpec {
            task_id: "t-1".into(),
            args: vec![
                "kernel".into(),
                "stp".into(),
                "--out".into(),
                "o u't".into(),
            ],
            dir: dir.join("job"),
            cpus: 4,
            mem_mb: 4096,
            time_limit_s: 1800,
        }
    }

    #[test]
    fn slurm_asks_little_runs_only_where_allowed_and_yields() {
        let _serial = serial();
        let bin = tempdir("slurm");
        let log = bin.join("calls.log");
        script(
            &bin,
            "sinfo",
            "echo 'cpu-c|idle|62000'; echo 'cpu-e|mixed|32000'; echo 'gpu-b|idle|74000'; echo 'cpu-d|idle|62000'",
        );
        script(
            &bin,
            "squeue",
            &format!(
                "echo \"$@\" >> {log}\nif [ -f {flag} ]; then echo '77|gail-train-1'; fi\necho '78|{JOB_PREFIX}t-0'",
                log = log.display(),
                flag = bin.join("gail-pending").display()
            ),
        );
        script(
            &bin,
            "sbatch",
            &format!(
                "printf '%s\\n' \"$@\" > {}\necho 4242",
                bin.join("sbatch.args").display()
            ),
        );
        let mut cfg = SlurmConfig {
            bin_dir: Some(bin.clone()),
            ..SlurmConfig::default()
        };
        let p = SlurmProvider { cfg: cfg.clone() };
        let r = p.room(4096, &BTreeSet::new());
        assert!(!r.ok && r.reason.contains("no Slurm nodes"), "{r:?}");
        cfg.nodes = vec!["cpu-c".into(), "cpu-e".into(), "gpu-b".into()];
        let p = SlurmProvider { cfg };
        let r = p.room(4096, &BTreeSet::from(["gpu-b".to_string()]));
        assert!(r.ok, "{r:?}");
        assert_eq!(r.nodes, vec!["cpu-c"], "idle, allowed, not under pressure");
        let id = p.submit(&spec(&bin), &r.nodes).unwrap();
        assert_eq!(id, "4242");
        let args = std::fs::read_to_string(bin.join("sbatch.args")).unwrap();
        for want in [
            "--partition=compute",
            "--nice=5000",
            "--mem=4096M",
            "--cpus-per-task=4",
            "--time=0:30:00",
            "--nodelist=cpu-c",
            "--job-name=ames-disc-t-1",
            "--export=NONE",
        ] {
            assert!(args.lines().any(|l| l == want), "{want} in {args}");
        }
        assert!(args.contains("'o u'\\''t'"), "quoted: {args}");
        assert!(
            args.contains("--wrap=exec nice -n 19 "),
            "jobs run at the lowest CPU priority: {args}"
        );
        // Another user's pending job: no room.
        std::fs::write(bin.join("gail-pending"), "").unwrap();
        let r = p.room(4096, &BTreeSet::new());
        assert!(!r.ok && r.foreign_pending == 1, "{r:?}");
        let _ = std::fs::remove_dir_all(&bin);
    }

    #[test]
    fn slurm_poll_reads_squeue_then_scontrol() {
        let _serial = serial();
        let bin = tempdir("poll");
        script(&bin, "squeue", "if [ \"$3\" = 1 ]; then echo RUNNING; fi");
        script(
            &bin,
            "scontrol",
            "if [ \"$3\" = 2 ]; then echo 'JobId=2 JobState=COMPLETED Reason=None'; elif [ \"$3\" = 3 ]; then echo 'JobId=3 JobState=OUT_OF_MEMORY'; else exit 1; fi",
        );
        let p = SlurmProvider {
            cfg: SlurmConfig {
                bin_dir: Some(bin.clone()),
                ..SlurmConfig::default()
            },
        };
        assert_eq!(p.poll("1"), JobState::Running);
        assert_eq!(p.poll("2"), JobState::Done);
        assert_eq!(p.poll("3"), JobState::Failed("out_of_memory".into()));
        assert_eq!(p.poll("4"), JobState::Gone);
        assert_eq!(p.poll("1;rm -rf"), JobState::Gone);
        let _ = std::fs::remove_dir_all(&bin);
    }

    #[test]
    fn local_runs_one_child_at_a_time() {
        let _serial = serial();
        let dir = tempdir("local");
        script(&dir, "fake-ames", "sleep 0.3; echo \"$@\"");
        let p = LocalProvider::new(dir.join("fake-ames").display().to_string(), 512);
        let s = spec(&dir);
        // A fork elsewhere in this test binary (an ngspice probe, say) can still hold the
        // freshly written script open for writing when `nice` execs it, which fails with
        // ETXTBSY and exit 126. Resubmit on that exit only, a few times.
        let mut resubmits = 0;
        let (h, st) = loop {
            let h = p.submit(&s, &[]).unwrap();
            assert!(!p.room(512, &BTreeSet::new()).ok);
            let end = Instant::now() + Duration::from_secs(10);
            let mut st = p.poll(&h);
            while st == JobState::Running && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
                st = p.poll(&h);
            }
            let text_busy = matches!(&st, JobState::Failed(m) if m.ends_with("status: 126"));
            if text_busy && resubmits < 3 {
                resubmits += 1;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            break (h, st);
        };
        assert_eq!(st, JobState::Done);
        assert!(
            std::fs::read_to_string(s.dir.join("job.log"))
                .unwrap()
                .contains("o u't")
        );
        assert!(p.room(512, &BTreeSet::new()).ok);
        assert_eq!(p.poll(&h), JobState::Gone);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
