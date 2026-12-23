// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! End-to-end tests of the `nm-gpu` CLI contract against a fake proc tree and
//! a fake `nvidia-smi` that replays output captured on sm00.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const UUID: &str = "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e";
const GPUS: &str = "0, GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 00000000:81:00.0, 12288, 9168, 2742, 10, 610.43.02, NVIDIA GeForce RTX 3060\n";
const APPS: &str = "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3349448, 5452, /opt/llama.cpp/build-sm00/bin/llama-server\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 621043, 136, /usr/bin/aarnn_rust\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3155429, 3354, /opt/llama.cpp/build-sm00/bin/llama-server\n";
const INFO: &str = "Model: \t\t NVIDIA GeForce RTX 3060\nIRQ:   \t\t 66\nGPU UUID: \t GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e\nBus Location: \t 0000:81:00.0\nDevice Minor: \t 0\n";
const VERSION: &str = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  610.43.02  Release Build  (dvs-builder@U22)  Thu Nov 26 2026\n";
const QWEN: &str = "/opt/llama.cpp/build-sm00/bin/llama-server\0--model\0/m\0--port\x0018080\0--ctx-size\x0016384\0--n-gpu-layers\0999\0--split-mode\0none\0";

const FAKE_SMI: &str = r#"#!/bin/sh
d="$FAKE_SMI_DIR"
echo "$*" >> "$d/calls"
if [ -f "$d/sleep" ]; then sleep 10; fi
if [ -f "$d/fail" ]; then cat "$d/fail"; exit 18; fi
for a in "$@"; do
  case "$a" in
    --query-compute-apps=*) cat "$d/apps"; exit 0;;
    --query-gpu=uuid,utilization.gpu) cat "$d/util"; exit 0;;
    --query-gpu=*) cat "$d/gpus"; exit 0;;
    pmon) cat "$d/pmon" 2>/dev/null; exit 0;;
    -q) if [ -f "$d/xml" ]; then cat "$d/xml"; exit 0; fi; exit 6;;
  esac
done
exit 1
"#;

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str, with_gpu: bool) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("nm-gpu-cli-{name}-{}-{nanos}", std::process::id()));
        let f = Self { root };
        std::fs::create_dir_all(f.proc()).unwrap();
        std::fs::create_dir_all(f.smi_dir()).unwrap();
        let smi = f.smi_dir().join("nvidia-smi");
        std::fs::write(&smi, FAKE_SMI).unwrap();
        std::fs::set_permissions(&smi, std::fs::Permissions::from_mode(0o755)).unwrap();
        f.write_smi("gpus", GPUS);
        f.write_smi("apps", APPS);
        f.write_smi("util", &format!("{UUID}, 10\n"));
        // A configured host: the floor is required; sm00's is its Gail
        // servers' size (5452 + 3354 MiB).
        f.config("");
        if with_gpu {
            let gpu = f.proc().join("driver/nvidia/gpus/0000:81:00.0");
            std::fs::create_dir_all(&gpu).unwrap();
            std::fs::write(gpu.join("information"), INFO).unwrap();
            std::fs::write(f.proc().join("driver/nvidia/version"), VERSION).unwrap();
            f.process(3349448, QWEN);
            f.process(3155429, QWEN);
            f.process(621043, "/usr/bin/aarnn_rust\0--node\0");
        }
        f
    }

    fn proc(&self) -> PathBuf {
        self.root.join("proc")
    }

    fn smi_dir(&self) -> PathBuf {
        self.root.join("smi")
    }

    fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    /// Write the policy file: sm00's `gail_floor_mib = 8806` plus `extra`.
    fn config(&self, extra: &str) {
        std::fs::write(
            self.root.join("nm-gpu.toml"),
            format!("gail_floor_mib = 8806\n{extra}"),
        )
        .unwrap();
    }

    fn write_smi(&self, name: &str, text: &str) {
        std::fs::write(self.smi_dir().join(name), text).unwrap();
    }

    fn process(&self, pid: u32, cmdline: &str) {
        let dir = self.proc().join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cmdline"), cmdline).unwrap();
    }

    fn smi_calls(&self) -> String {
        std::fs::read_to_string(self.smi_dir().join("calls")).unwrap_or_default()
    }

    fn nm_gpu(&self, args: &[&str]) -> Output {
        self.nm_gpu_in(&self.run_dir(), args)
    }

    fn nm_gpu_in(&self, run_dir: &Path, args: &[&str]) -> Output {
        self.command(run_dir).args(args).output().unwrap()
    }

    fn command(&self, run_dir: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nm-gpu"));
        command
            .env("NM_GPU_PROC_ROOT", self.proc())
            .env("NM_GPU_NVIDIA_SMI", self.smi_dir().join("nvidia-smi"))
            .env("NM_GPU_RUN_DIR", run_dir)
            .env("NM_GPU_CONFIG", self.root.join("nm-gpu.toml"))
            .env("NM_GPU_SMI_TIMEOUT_MS", "2000")
            .env("FAKE_SMI_DIR", self.smi_dir())
            .env("NM_GPU_CONTAINER", "0");
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

#[test]
fn a_host_without_the_driver_is_no_gpu_quickly_and_runs_nothing() {
    let f = Fixture::new("nogpu", false);
    let start = Instant::now();
    let decide = f.nm_gpu(&["decide", "--purpose", "webots", "--need-mib", "512"]);
    assert_eq!(code(&decide), 4, "{decide:?}");
    assert_eq!(stdout(&decide), "reason=no GPU detected");
    // Nothing on stderr but the one warning about the fixture's hooks.
    let stderr = String::from_utf8_lossy(&decide.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.starts_with("nm-gpu: warning: NM_GPU_PROC_ROOT=")
            && stderr.contains(" NM_GPU_CONFIG=")
            && stderr.contains(" NM_GPU_CONTAINER=\"0\""),
        "{stderr}"
    );
    let status = f.nm_gpu(&["status"]);
    assert_eq!(code(&status), 0);
    assert!(stdout(&status).contains("no GPU detected"));
    assert!(stdout(&status).contains("overrides: NM_GPU_PROC_ROOT="));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(
        f.smi_calls().is_empty(),
        "nvidia-smi was run: {}",
        f.smi_calls()
    );
}

#[test]
fn decide_hands_out_spare_vram_and_refuses_more() {
    let f = Fixture::new("decide", true);
    let spare = f.nm_gpu(&["decide", "--purpose", "webots", "--need-mib", "1024"]);
    assert_eq!(code(&spare), 0, "{spare:?}");
    assert_eq!(
        stdout(&spare),
        format!("vendor=nvidia device=0 uuid={UUID}")
    );
    let refused = f.nm_gpu(&["decide", "--purpose", "webots", "--need-mib", "4000"]);
    assert_eq!(code(&refused), 3, "{refused:?}");
    assert!(
        stdout(&refused).starts_with("reason=needs 4000 MiB, spare 1718 MiB"),
        "{}",
        stdout(&refused)
    );
    let json = f.nm_gpu(&[
        "decide",
        "--purpose",
        "webots",
        "--need-mib",
        "1024",
        "--json",
    ]);
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["outcome"], "spare");
    assert_eq!(value["gpus"][0]["gail_resident_mib"], 5452 + 3354);
    // Three utilisation samples, no NVML handle: separate bounded calls only.
    assert!(f.smi_calls().contains("--query-compute-apps="));
}

#[test]
fn status_reports_gail_and_spare_vram() {
    let f = Fixture::new("status", true);
    let text = f.nm_gpu(&["status"]);
    assert_eq!(code(&text), 0);
    let text = stdout(&text);
    assert!(text.contains("driver=610.43.02"), "{text}");
    assert!(text.contains("gail resident=8806 MiB"), "{text}");
    assert!(text.contains("spare=1718 MiB"), "{text}");
    let json = f.nm_gpu(&["status", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["gpus"][0]["uuid"], UUID);
    assert_eq!(value["assessments"][0]["spare_mib"], 1718);
}

#[test]
fn a_driver_library_mismatch_is_not_spare() {
    let f = Fixture::new("mismatch", true);
    f.write_smi("fail", "Failed to initialize NVML: Driver/library version mismatch\nNVML library version: 595.112\n");
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("Driver/library version mismatch"),
        "{}",
        stdout(&decide)
    );
}

#[test]
fn a_hung_nvidia_smi_is_bounded() {
    let f = Fixture::new("hung", true);
    f.write_smi("sleep", "");
    let start = Instant::now();
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("did not answer within 2000 ms"),
        "{}",
        stdout(&decide)
    );
    assert!(start.elapsed() < Duration::from_secs(8));
}

#[test]
fn a_fit_server_makes_the_gpu_not_spare() {
    let f = Fixture::new("fit", true);
    f.process(
        3349448,
        "/opt/llama.cpp/bin/llama-server\0--model\0/m\0--fit\0--fit-target\x001536\0",
    );
    let decide = f.nm_gpu(&["decide", "--purpose", "webots", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3);
    assert!(
        stdout(&decide).contains("llama-server pid 3349448 may resize"),
        "{}",
        stdout(&decide)
    );
    f.config("allow_with_fit = true\n");
    let decide = f.nm_gpu(&["decide", "--purpose", "webots", "--need-mib", "64"]);
    assert_eq!(code(&decide), 0, "{decide:?}");
}

#[test]
fn leases_reserve_vram_until_released_or_their_holder_exits() {
    let f = Fixture::new("lease", true);
    f.process(5555, "webots-bin\0");
    let lease = f.nm_gpu(&[
        "lease",
        "--purpose",
        "webots",
        "--need-mib",
        "1000",
        "--pid",
        "5555",
    ]);
    assert_eq!(code(&lease), 0, "{lease:?}");
    assert_eq!(
        stdout(&lease),
        format!("vendor=nvidia device=0 uuid={UUID}")
    );
    let other = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "1000"]);
    assert_eq!(code(&other), 3, "{other:?}");
    assert!(stdout(&other).contains("leases 1000"), "{}", stdout(&other));
    // The holder itself may re-check against its own lease.
    let own = f.nm_gpu(&[
        "decide",
        "--purpose",
        "webots",
        "--need-mib",
        "1000",
        "--holder-pid",
        "5555",
    ]);
    assert_eq!(code(&own), 0, "{own:?}");
    let request = f.nm_gpu(&["release-request", "--purpose", "webots"]);
    assert_eq!(code(&request), 0);
    assert!(
        stdout(&request).contains("holders=1"),
        "{}",
        stdout(&request)
    );
    let unlease = f.nm_gpu(&["unlease", "--purpose", "webots"]);
    assert_eq!(stdout(&unlease), "removed=1");
    assert_eq!(
        code(&f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "1000"])),
        0
    );
    // A lease whose holder has exited is stale.
    assert_eq!(
        code(&f.nm_gpu(&[
            "lease",
            "--purpose",
            "webots",
            "--need-mib",
            "1000",
            "--pid",
            "5555"
        ])),
        0
    );
    std::fs::remove_dir_all(f.proc().join("5555")).unwrap();
    assert_eq!(
        code(&f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "1000"])),
        0
    );
}

#[test]
fn a_lease_that_is_not_spare_is_not_recorded() {
    let f = Fixture::new("nolease", true);
    f.process(5555, "webots-bin\0");
    let lease = f.nm_gpu(&[
        "lease",
        "--purpose",
        "webots",
        "--need-mib",
        "9000",
        "--pid",
        "5555",
    ]);
    assert_eq!(code(&lease), 3, "{lease:?}");
    let status = f.nm_gpu(&["status", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(value["leases"].as_array().map(Vec::len), Some(0));
}

#[test]
fn a_signal_holder_gets_sigusr2() {
    use std::os::unix::process::ExitStatusExt;
    let root = std::env::temp_dir().join(format!("nm-gpu-cli-signal-{}", std::process::id()));
    let host = nm_gpu::Host {
        run_dir: root.clone(),
        ..nm_gpu::Host::default()
    };
    let store = nm_gpu::LeaseStore::for_host(&host);
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    store
        .add(
            &host,
            nm_gpu::Lease {
                purpose: "test-holder".into(),
                pid: child.id(),
                mib: 1,
                uuid: UUID.into(),
                device_index: 0,
                // Only entries carrying the file owner's uid count.
                uid: nm_gpu::host::current_uid(),
                time_unix: 0,
                notify: nm_gpu::Notify::Signal,
                start_time: host.pid_start_time(child.id()),
            },
        )
        .unwrap();
    let report = store
        .request_release(&host, Some("test-holder"), None, &|_| false)
        .unwrap();
    assert_eq!(report.signalled, vec![child.id()]);
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc_sigusr2()));
    let _ = std::fs::remove_dir_all(Path::new(&root));
}

fn libc_sigusr2() -> i32 {
    // SIGUSR2 is 12 on Linux x86_64/aarch64 (the estate's platforms).
    12
}

fn is_root() -> bool {
    nm_gpu::host::current_uid() == 0
}

// Review finding 3: a missing or unreadable lease directory read as empty.
#[test]
fn an_unusable_lease_directory_makes_nothing_spare() {
    let f = Fixture::new("statedir", true);
    // Cannot be created: its parent is a regular file.
    std::fs::write(f.root.join("file"), "").unwrap();
    let decide = f.nm_gpu_in(
        &f.root.join("file/run"),
        &["decide", "--purpose", "aarnn", "--need-mib", "64"],
    );
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("lease directory unusable"),
        "{}",
        stdout(&decide)
    );
    if is_root() {
        return; // root reads and writes whatever the mode
    }
    // Unreadable.
    std::fs::create_dir_all(f.run_dir()).unwrap();
    std::fs::set_permissions(f.run_dir(), std::fs::Permissions::from_mode(0o000)).unwrap();
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    std::fs::set_permissions(f.run_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&decide), 3, "{decide:?}");
    // Readable but Gail's VRAM cannot be recorded.
    std::fs::set_permissions(f.run_dir(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    std::fs::set_permissions(f.run_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("cannot record Gail's VRAM"),
        "{}",
        stdout(&decide)
    );
    // Usable again: spare.
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 0, "{decide:?}");
}

// Review finding 7: the lock took the creator's umask and locked others out.
#[test]
fn the_arbiter_lock_is_readable_by_everyone_whatever_the_umask() {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new("umask", true);
    f.process(5555, "webots-bin\0");
    let fixture_env = f.command(&f.run_dir());
    let envs: Vec<_> = fixture_env
        .get_envs()
        .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
        .collect();
    let output = Command::new("sh")
        .arg("-c")
        .arg("umask 077; exec \"$0\" \"$@\"")
        .arg(env!("CARGO_BIN_EXE_nm-gpu"))
        .args([
            "lease",
            "--purpose",
            "webots",
            "--need-mib",
            "64",
            "--pid",
            "5555",
        ])
        .envs(envs)
        .output()
        .unwrap();
    assert_eq!(code(&output), 0, "{output:?}");
    let mode = std::fs::metadata(f.run_dir().join("arbiter.lock"))
        .unwrap()
        .mode();
    assert_eq!(mode & 0o777, 0o644, "{mode:o}");
}

// Review finding 7: release-request waited behind a slow lease's lock.
#[test]
fn release_request_does_not_wait_for_the_arbiter_lock() {
    let f = Fixture::new("reqlock", true);
    let store = nm_gpu::LeaseStore::new(f.run_dir());
    let held = store.lock_arbiter().unwrap();
    let start = Instant::now();
    let request = f.nm_gpu(&["release-request", "--purpose", "aarnn"]);
    let took = start.elapsed();
    drop(held);
    assert_eq!(code(&request), 0, "{request:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn a_lease_on_a_pid_that_is_not_running_is_refused() {
    let f = Fixture::new("deadpid", true);
    for pid in ["0", "999999"] {
        let lease = f.nm_gpu(&[
            "lease",
            "--purpose",
            "webots",
            "--need-mib",
            "64",
            "--pid",
            pid,
        ]);
        assert_eq!(code(&lease), 1, "{lease:?}");
        assert!(
            String::from_utf8_lossy(&lease.stderr).contains("is not running"),
            "{lease:?}"
        );
    }
}

#[test]
fn status_escapes_control_characters_in_process_names() {
    let f = Fixture::new("escape", true);
    f.write_smi(
        "apps",
        &APPS.replace("/usr/bin/aarnn_rust", "/usr/bin/x\u{1b}[2Jy"),
    );
    let status = f.nm_gpu(&["status"]);
    assert_eq!(code(&status), 0);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains("x\\u{1b}[2Jy"), "{text}");
}

// Round 2, item 1: no policy file (or no floor in it) makes nothing spare.
#[test]
fn a_missing_gail_floor_makes_nothing_spare() {
    let f = Fixture::new("nofloor", true);
    std::fs::remove_file(f.root.join("nm-gpu.toml")).unwrap();
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("gail_floor_mib not configured"),
        "{}",
        stdout(&decide)
    );
    std::fs::write(f.root.join("nm-gpu.toml"), "margin_mib = 1024\n").unwrap();
    assert_eq!(
        code(&f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"])),
        3
    );
}

const XML: &str = r#"<?xml version="1.0" ?>
<nvidia_smi_log>
	<gpu id="00000000:81:00.0">
		<uuid>GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e</uuid>
		<processes>
			<process_info>
				<pid>5555</pid>
				<type>G</type>
				<process_name>/usr/local/webots/bin/webots-bin</process_name>
				<used_memory>1500 MiB</used_memory>
			</process_info>
		</processes>
	</gpu>
</nvidia_smi_log>
"#;

// Round 2, item 4: Webots' OpenGL rendering is not a compute process.
#[test]
fn graphics_users_are_read_when_compute_processes_leave_vram_unexplained() {
    let f = Fixture::new("graphics", true);
    f.write_smi("gpus", &GPUS.replace("9168, 2742", "10668, 1242"));
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("does not list"),
        "{}",
        stdout(&decide)
    );
    f.write_smi("xml", XML);
    f.process(5555, "/usr/local/webots/bin/webots-bin\0");
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 0, "{decide:?}");
    let status = stdout(&f.nm_gpu(&["status"]));
    assert!(
        status.contains("pid 5555 /usr/local/webots/bin/webots-bin 1500 MiB (graphics)"),
        "{status}"
    );
    // The XML report is read only when needed.
    let fresh = Fixture::new("graphics-quiet", true);
    fresh.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert!(
        !fresh.smi_calls().contains("-q -x"),
        "{}",
        fresh.smi_calls()
    );
}

/// A report listing one graphics process `pid` named `name`, printed as an
/// nvidia-smi that does not escape process names would print it.
fn xml_with_raw_name(pid: u32, name: &str, used: &str) -> String {
    XML.replace("<pid>5555</pid>", &format!("<pid>{pid}</pid>"))
        .replace("/usr/local/webots/bin/webots-bin", name)
        .replace("1500 MiB", used)
}

// Round 3, item 1: a process name must not explain away VRAM no listed
// process holds (the reviewer's 9000 MiB invisible owner, scaled to this GPU).
#[test]
fn a_process_name_cannot_explain_away_unlisted_vram() {
    let f = Fixture::new("forged-xml", true);
    // 1862 MiB belong to no compute process.
    f.write_smi("gpus", &GPUS.replace("9168, 2742", "10668, 1242"));
    // Control: a real 1900 MiB graphics user explains them.
    f.process(7777, "/usr/bin/glxgears\0");
    f.write_smi(
        "xml",
        &xml_with_raw_name(7777, "/usr/bin/glxgears", "1900 MiB"),
    );
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 0, "{decide:?}");
    // A 10 MiB process whose name closes its entry and adds a well-formed
    // fake 1900 MiB one: its own command line holds the markup.
    let forged = "a</process_name><used_memory>1 MiB</used_memory></process_info><process_info><pid>7</pid><type>G</type><process_name>/usr/lib/xorg/Xorg</process_name><used_memory>1900 MiB</used_memory></process_info><process_info><pid>8</pid><type>G</type><process_name>b";
    f.process(7777, &format!("{forged}\0"));
    f.process(7, "/usr/lib/xorg/Xorg\0");
    f.process(8, "b\0");
    f.write_smi("xml", &xml_with_raw_name(7777, forged, "10 MiB"));
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("could be forged"),
        "{}",
        stdout(&decide)
    );
    // A lazier forgery repeats fields inside one entry: a parse error.
    let repeated = "x</process_name><used_memory>1900 MiB</used_memory><process_name>y";
    f.write_smi("xml", &xml_with_raw_name(7777, repeated, "10 MiB"));
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(stdout(&decide).contains("repeats <"), "{}", stdout(&decide));
    // An unescaped '&' is not well-formed: still blocked.
    f.write_smi("xml", &xml_with_raw_name(7777, "gears & co", "1900 MiB"));
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("not well-formed"),
        "{}",
        stdout(&decide)
    );
    // A listed pid whose command line cannot be read (it may have forged
    // the report and exited).
    f.write_smi(
        "xml",
        &xml_with_raw_name(9999, "/usr/bin/glxgears", "1900 MiB"),
    );
    let decide = f.nm_gpu(&["decide", "--purpose", "aarnn", "--need-mib", "64"]);
    assert_eq!(code(&decide), 3, "{decide:?}");
    assert!(
        stdout(&decide).contains("cannot be read"),
        "{}",
        stdout(&decide)
    );
}
