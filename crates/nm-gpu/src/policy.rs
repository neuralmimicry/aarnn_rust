// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The spare-GPU policy. Pure: it reads an [`Inventory`], the configuration,
//! the live leases and Gail's remembered VRAM, and returns a [`Decision`].
//!
//! A GPU is spare for a purpose needing `need_mib` when all of these hold:
//!
//! - the configuration is valid and its `deny` list does not name the
//!   purpose, the GPU's UUID or index (or `"*"`);
//! - `nvidia-smi` reported the GPU's memory and its compute processes;
//! - no llama-server on it may resize itself at its next start: started with
//!   `--fit`/`--fit-target`, or with `-ngl`/`--ctx-size` unset so llama.cpp's
//!   default fit sizes them (taking VRAM would shrink Gail's model). An
//!   explicit `allow_with_fit = true` overrides this;
//! - the mean utilisation is at most `max_util_pct` (a lease holder's own
//!   streaming-multiprocessor share is discounted when it re-checks);
//! - `free + holder's own VRAM - margin - Gail's planned VRAM - other leases'
//!   unallocated MiB >= need_mib`, where Gail's planned VRAM is
//!   `gail_reserve_mib` plus whatever Gail held recently but does not hold now
//!   (a restarting server keeps its reservation).
//!
//! Gail's resident VRAM is already absent from `free`, so it is never handed
//! out. The GPU with the most spare VRAM wins; ties go to the lowest index.

use crate::config::{Config, ConfigStatus};
use crate::detect::{ComputeApp, Gpu, Inventory, Vendor};
use crate::lease::{GailSeen, Lease};
use serde::Serialize;
use std::collections::BTreeMap;

/// What is being asked for.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub purpose: &'a str,
    pub need_mib: u64,
    /// The process that will use (or already uses) the GPU: its own VRAM and
    /// its own leases count as available to it.
    pub holder_pid: Option<u32>,
    /// Restrict the decision to one GPU (index or UUID).
    pub device: Option<&'a str>,
}

/// Everything the policy reads besides the request.
pub struct PolicyInputs<'a> {
    pub inventory: &'a Inventory,
    pub config: &'a Config,
    pub config_status: &'a ConfigStatus,
    /// Live leases (stale ones already removed).
    pub leases: &'a [Lease],
    /// Gail's remembered VRAM per GPU UUID (already merged and unexpired).
    pub gail_seen: &'a BTreeMap<String, GailSeen>,
    /// Reads a process's argument vector.
    pub cmdline: Box<dyn Fn(u32) -> Option<Vec<String>> + 'a>,
    /// The holder's own streaming-multiprocessor share (percent) per GPU
    /// index, when known.
    pub holder_sm_pct: BTreeMap<u32, u32>,
    /// nm-gpu runs in another pid namespace than nvidia-smi's pids (a
    /// container): processes and lease holders cannot be matched.
    pub foreign_pid_namespace: bool,
}

/// The policy's view of one GPU.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GpuAssessment {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub memory_total_mib: Option<u64>,
    pub free_mib: Option<u64>,
    /// VRAM Gail's processes hold now.
    pub gail_resident_mib: u64,
    pub gail_pids: Vec<u32>,
    /// VRAM reserved for Gail beyond what it holds now.
    pub gail_planned_mib: u64,
    /// Other leases' MiB not yet visible as allocated.
    pub lease_reserved_mib: u64,
    /// The holder's own VRAM, counted as available to it.
    pub holder_credit_mib: u64,
    pub margin_mib: u64,
    /// `free + holder_credit - margin - gail_planned - lease_reserved`.
    pub spare_mib: i64,
    pub utilization_pct: Option<u32>,
    /// llama-server processes that may resize themselves at their next start.
    pub fit_pids: Vec<u32>,
    /// Why this GPU is not spare for the request (empty when it is).
    pub blockers: Vec<String>,
}

/// Decision outcome; maps onto the CLI exit codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Exit 0.
    Spare,
    /// Exit 3.
    NotSpare,
    /// Exit 4.
    NoGpu,
}

/// The GPU handed out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Chosen {
    pub vendor: Vendor,
    pub device: u32,
    pub uuid: String,
    pub spare_mib: i64,
}

/// A policy decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub outcome: Outcome,
    pub purpose: String,
    pub need_mib: u64,
    pub chosen: Option<Chosen>,
    /// Why nothing is spare (empty when something is).
    pub reason: String,
    pub gpus: Vec<GpuAssessment>,
}

impl Decision {
    pub fn is_spare(&self) -> bool {
        self.outcome == Outcome::Spare
    }

    /// 0 spare, 3 not spare, 4 no GPU.
    pub fn exit_code(&self) -> i32 {
        match self.outcome {
            Outcome::Spare => 0,
            Outcome::NotSpare => 3,
            Outcome::NoGpu => 4,
        }
    }

    /// The single line the CLI prints.
    pub fn line(&self) -> String {
        match &self.chosen {
            Some(chosen) => format!(
                "vendor={} device={} uuid={}",
                chosen.vendor.label(),
                chosen.device,
                chosen.uuid
            ),
            None => format!("reason={}", self.reason),
        }
    }

    fn no_gpu(request: &Request<'_>, reason: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::NoGpu,
            purpose: request.purpose.to_string(),
            need_mib: request.need_mib,
            chosen: None,
            reason: reason.into(),
            gpus: Vec::new(),
        }
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `true` when the process is one of Gail's (by name or command line).
pub fn is_gail(app: &ComputeApp, cmdline: Option<&[String]>, config: &Config) -> bool {
    config.gail_process_match.iter().any(|pattern| {
        !pattern.is_empty()
            && (app.process_name.contains(pattern.as_str())
                || cmdline.is_some_and(|args| args.iter().any(|a| a.contains(pattern.as_str()))))
    })
}

/// `true` when neither nvidia-smi's process name nor the proc tree tells
/// what the process is: nvidia-smi prints `[Not Found]` (or nothing) for a
/// pid outside its namespace, and the proc entry is missing or unreadable.
/// It may be one of Gail's servers, so it is treated like one whose
/// `--fit` is unknown.
pub fn is_unidentifiable(app: &ComputeApp, cmdline: Option<&[String]>) -> bool {
    // nvidia-smi could not report the pid: nothing can be matched.
    if app.pid == 0 {
        return true;
    }
    let name = app.process_name.trim();
    let unnamed = name.is_empty()
        || name.eq_ignore_ascii_case("[not found]")
        || name.eq_ignore_ascii_case("[n/a]")
        || name.eq_ignore_ascii_case("n/a");
    unnamed && cmdline.is_none_or(|args| args.is_empty())
}

/// `true` when the process is a llama.cpp server.
pub fn is_llama_server(app: &ComputeApp, cmdline: Option<&[String]>) -> bool {
    basename(&app.process_name) == "llama-server"
        || cmdline
            .and_then(|args| args.first())
            .is_some_and(|argv0| basename(argv0) == "llama-server")
}

fn on_off(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "enabled" => Some(true),
        "off" | "false" | "0" | "no" | "disabled" => Some(false),
        _ => None,
    }
}

/// `true` when a llama-server with these arguments may resize itself to the
/// VRAM free at its next start: `--fit` (or `--fit on`), any `--fit-target` /
/// `--fit-ctx` tuning, or llama.cpp's default fit (on) with `-ngl` or
/// `--ctx-size` left unset. `--fit off` disables all of it.
pub fn uses_fit(args: &[String]) -> bool {
    let mut explicit: Option<bool> = None;
    let mut tuning = false;
    let mut has_ngl = false;
    let mut has_ctx = false;
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => (flag, Some(value)),
            _ => (arg, None),
        };
        match flag {
            "--fit" | "-fit" => {
                let value = match inline {
                    Some(v) => on_off(v),
                    None => {
                        let next = args.get(i + 1).and_then(|n| on_off(n));
                        if next.is_some() {
                            i += 1;
                        }
                        next
                    }
                };
                explicit = Some(value.unwrap_or(true));
            }
            "--fit-target" | "-fitt" | "--fit-ctx" | "-fitc" => tuning = true,
            "-ngl" | "--gpu-layers" | "--n-gpu-layers" => has_ngl = true,
            "-c" | "--ctx-size" => has_ctx = true,
            _ => {}
        }
        i += 1;
    }
    match explicit {
        Some(on) => on,
        None => tuning || !has_ngl || !has_ctx,
    }
}

fn denied(config: &Config, purpose: &str, gpu: &Gpu) -> Option<String> {
    config
        .deny
        .iter()
        .find(|entry| {
            let entry = entry.trim();
            entry == "*" || entry == purpose || entry == gpu.uuid || entry == gpu.index.to_string()
        })
        .map(|entry| format!("denied by configuration ({entry:?})"))
}

/// Assess one GPU for `request`.
pub fn assess(inputs: &PolicyInputs<'_>, gpu: &Gpu, request: &Request<'_>) -> GpuAssessment {
    let config = inputs.config;
    let inventory = inputs.inventory;
    let mut blockers = Vec::new();
    if let Some(error) = inputs.config_status.blocking_error() {
        blockers.push(error);
    }
    if let Some(reason) = denied(config, request.purpose, gpu) {
        blockers.push(reason);
    }
    if inputs.foreign_pid_namespace {
        blockers.push(
            "running in a container: nvidia-smi reports host pids, so Gail's servers and lease holders cannot be matched; decide on the host and pass the GPU in (NM_GPU_CONTAINER=0 for a --pid=host container)"
                .to_string(),
        );
    }
    if let Some(error) = &inventory.smi_error {
        blockers.push(format!("GPU state unknown: {error}"));
    } else if let Some(error) = &inventory.apps_error {
        blockers.push(format!(
            "compute processes unknown (Gail cannot be identified): {error}"
        ));
    }

    let mut gail_resident_mib = 0;
    let mut gail_pids = Vec::new();
    let mut fit_pids = Vec::new();
    for app in inventory.apps_on(&gpu.uuid) {
        let cmdline = (inputs.cmdline)(app.pid);
        let args = cmdline.as_deref();
        if is_gail(app, args, config) {
            gail_resident_mib += app.used_mib.unwrap_or(0);
            gail_pids.push(app.pid);
        }
        if is_unidentifiable(app, args) && !config.allow_with_fit {
            fit_pids.push(app.pid);
            blockers.push(format!(
                "compute process pid {} cannot be identified (it may be a Gail server that resizes itself); allow_with_fit = true overrides",
                app.pid
            ));
            continue;
        }
        if is_llama_server(app, args) && !config.allow_with_fit {
            match args {
                Some(args) if !uses_fit(args) => {}
                Some(_) => {
                    fit_pids.push(app.pid);
                    blockers.push(format!(
                        "llama-server pid {} may resize itself to free VRAM at its next start (--fit, or -ngl/--ctx-size unset); allow_with_fit = true overrides",
                        app.pid
                    ));
                }
                None => {
                    fit_pids.push(app.pid);
                    blockers.push(format!(
                        "cannot read the command line of llama-server pid {} (--fit unknown)",
                        app.pid
                    ));
                }
            }
        }
    }

    // Another user's file could claim any size: never more than the GPU.
    let remembered = inputs
        .gail_seen
        .get(&gpu.uuid)
        .map_or(0, |seen| seen.mib)
        .min(gpu.memory_total_mib.unwrap_or(u64::MAX));
    let gail_planned_mib = remembered.saturating_sub(gail_resident_mib) + config.gail_reserve_mib;
    // Gail's VRAM is never available to anyone, whoever claims to hold it.
    let holder_credit_mib = request
        .holder_pid
        .filter(|pid| !gail_pids.contains(pid))
        .map_or(0, |pid| inventory.used_by(&gpu.uuid, pid));
    let lease_reserved_mib: u64 = inputs
        .leases
        .iter()
        .filter(|lease| lease.uuid == gpu.uuid)
        .filter(|lease| Some(lease.pid) != request.holder_pid)
        .map(|lease| {
            lease
                .mib
                .saturating_sub(inventory.used_by(&gpu.uuid, lease.pid))
        })
        .sum();

    let free = gpu.memory_free_mib;
    let spare_mib = free.map_or(i64::MIN, |free| {
        free as i64 + holder_credit_mib as i64
            - config.margin_mib as i64
            - gail_planned_mib as i64
            - lease_reserved_mib as i64
    });
    if free.is_none() && inventory.smi_error.is_none() {
        blockers.push("free VRAM not reported".to_string());
    }
    // A request beyond i64 is more than any GPU has.
    let need = i64::try_from(request.need_mib).unwrap_or(i64::MAX);
    if free.is_some() && spare_mib < need {
        blockers.push(format!(
            "needs {} MiB, spare {} MiB (free {} + own {} - margin {} - Gail planned {} - leases {})",
            request.need_mib,
            spare_mib,
            free.unwrap_or(0),
            holder_credit_mib,
            config.margin_mib,
            gail_planned_mib,
            lease_reserved_mib
        ));
    }

    let holder_here = holder_credit_mib > 0;
    let utilization_pct =
        gpu.utilization_pct
            .map(|util| match inputs.holder_sm_pct.get(&gpu.index) {
                Some(&own) if holder_here => util.saturating_sub(own),
                _ => util,
            });
    if let Some(util) = utilization_pct
        && util > config.max_util_pct
    {
        blockers.push(format!(
            "utilisation {util}% above max_util_pct {}%",
            config.max_util_pct
        ));
    }

    GpuAssessment {
        index: gpu.index,
        uuid: gpu.uuid.clone(),
        name: gpu.name.clone(),
        memory_total_mib: gpu.memory_total_mib,
        free_mib: free,
        gail_resident_mib,
        gail_pids,
        gail_planned_mib,
        lease_reserved_mib,
        holder_credit_mib,
        margin_mib: config.margin_mib,
        spare_mib: if free.is_some() { spare_mib } else { 0 },
        utilization_pct,
        fit_pids,
        blockers,
    }
}

/// Decide whether a GPU is spare for `request`.
pub fn decide(inputs: &PolicyInputs<'_>, request: &Request<'_>) -> Decision {
    let inventory = inputs.inventory;
    if !inventory.has_gpu() {
        return Decision::no_gpu(request, "no GPU detected");
    }
    let candidates: Vec<&Gpu> = match request.device {
        Some(selector) => match inventory.find(selector) {
            Some(gpu) => vec![gpu],
            None => {
                return Decision {
                    outcome: Outcome::NotSpare,
                    purpose: request.purpose.to_string(),
                    need_mib: request.need_mib,
                    chosen: None,
                    reason: format!("no GPU matches device {selector:?}"),
                    gpus: Vec::new(),
                };
            }
        },
        None => inventory.gpus.iter().collect(),
    };
    let gpus: Vec<GpuAssessment> = candidates
        .iter()
        .map(|gpu| assess(inputs, gpu, request))
        .collect();
    let best = gpus
        .iter()
        .filter(|a| a.blockers.is_empty())
        .max_by(|a, b| a.spare_mib.cmp(&b.spare_mib).then(b.index.cmp(&a.index)));
    match best {
        Some(best) => Decision {
            outcome: Outcome::Spare,
            purpose: request.purpose.to_string(),
            need_mib: request.need_mib,
            chosen: Some(Chosen {
                vendor: Vendor::Nvidia,
                device: best.index,
                uuid: best.uuid.clone(),
                spare_mib: best.spare_mib,
            }),
            reason: String::new(),
            gpus,
        },
        None => {
            let reason = if gpus.len() == 1 {
                gpus[0].blockers.join("; ")
            } else {
                gpus.iter()
                    .map(|a| format!("gpu {}: {}", a.index, a.blockers.join("; ")))
                    .collect::<Vec<_>>()
                    .join(" | ")
            };
            Decision {
                outcome: Outcome::NotSpare,
                purpose: request.purpose.to_string(),
                need_mib: request.need_mib,
                chosen: None,
                reason,
                gpus,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e";

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    // sm00, 16 Dec 2026: two Gail servers, the AARNN node, 2742 MiB free.
    fn sm00(util: u32) -> Inventory {
        Inventory {
            gpus: vec![Gpu {
                vendor: Vendor::Nvidia,
                index: 0,
                uuid: UUID.into(),
                name: "NVIDIA GeForce RTX 3060".into(),
                pci_bus_id: "00000000:81:00.0".into(),
                memory_total_mib: Some(12288),
                memory_used_mib: Some(9168),
                memory_free_mib: Some(2742),
                utilization_pct: Some(util),
                utilization_samples: vec![util],
            }],
            apps: vec![
                ComputeApp {
                    gpu_uuid: UUID.into(),
                    pid: 3349448,
                    process_name: "/opt/llama.cpp/build-sm00/bin/llama-server".into(),
                    used_mib: Some(5452),
                },
                ComputeApp {
                    gpu_uuid: UUID.into(),
                    pid: 621043,
                    process_name: "/usr/bin/aarnn_rust".into(),
                    used_mib: Some(136),
                },
                ComputeApp {
                    gpu_uuid: UUID.into(),
                    pid: 3155429,
                    process_name: "/opt/llama.cpp/build-sm00/bin/llama-server".into(),
                    used_mib: Some(3354),
                },
            ],
            driver_version: Some("610.43.02".into()),
            smi_error: None,
            apps_error: None,
        }
    }

    const SM00_QWEN: &str = "/opt/llama.cpp/build-sm00/bin/llama-server --model /m --port 18080 --ctx-size 16384 --n-gpu-layers 999 --split-mode none";
    const N1SDP_FIT: &str = "/opt/llama.cpp/bin/llama-server --model /m --fit --fit-target 1536";

    fn sm00_cmdlines(pid: u32) -> Option<Vec<String>> {
        match pid {
            3349448 | 3155429 => Some(args(SM00_QWEN)),
            621043 => Some(args("/usr/bin/aarnn_rust --node")),
            _ => None,
        }
    }

    struct Case {
        inventory: Inventory,
        config: Config,
        status: ConfigStatus,
        leases: Vec<Lease>,
        seen: BTreeMap<String, GailSeen>,
        cmdline: fn(u32) -> Option<Vec<String>>,
        holder_sm: Option<u32>,
        foreign: bool,
    }

    impl Case {
        fn new(inventory: Inventory) -> Self {
            Self {
                inventory,
                config: Config::default(),
                status: ConfigStatus::Defaults {
                    path: "/etc/neuralmimicry/nm-gpu.toml".into(),
                },
                leases: Vec::new(),
                seen: BTreeMap::new(),
                cmdline: sm00_cmdlines,
                holder_sm: None,
                foreign: false,
            }
        }

        fn decide(&self, purpose: &str, need: u64, holder: Option<u32>) -> Decision {
            let cmdline = self.cmdline;
            let inputs = PolicyInputs {
                inventory: &self.inventory,
                config: &self.config,
                config_status: &self.status,
                leases: &self.leases,
                gail_seen: &self.seen,
                cmdline: Box::new(cmdline),
                holder_sm_pct: self.holder_sm.map(|sm| (0, sm)).into_iter().collect(),
                foreign_pid_namespace: self.foreign,
            };
            decide(
                &inputs,
                &Request {
                    purpose,
                    need_mib: need,
                    holder_pid: holder,
                    device: None,
                },
            )
        }
    }

    #[test]
    fn no_gpu_is_exit_4() {
        let decision = Case::new(Inventory::default()).decide("webots", 512, None);
        assert_eq!(decision.exit_code(), 4);
        assert_eq!(decision.line(), "reason=no GPU detected");
    }

    #[test]
    fn spare_vram_beyond_gail_and_the_margin_is_handed_out() {
        let decision = Case::new(sm00(10)).decide("webots", 1024, None);
        assert_eq!(decision.exit_code(), 0, "{}", decision.reason);
        assert_eq!(
            decision.line(),
            format!("vendor=nvidia device=0 uuid={UUID}")
        );
        let gpu = &decision.gpus[0];
        assert_eq!(gpu.gail_resident_mib, 5452 + 3354);
        assert_eq!(gpu.gail_pids, vec![3349448, 3155429]);
        assert_eq!(gpu.spare_mib, 2742 - 1024);
    }

    #[test]
    fn more_than_the_spare_vram_is_refused_with_the_arithmetic() {
        let decision = Case::new(sm00(10)).decide("webots", 2000, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("needs 2000 MiB, spare 1718 MiB"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn a_busy_gpu_is_not_spare() {
        let decision = Case::new(sm00(90)).decide("aarnn", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("utilisation 90%"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn a_holder_rechecking_discounts_its_own_vram_and_load() {
        let mut case = Case::new(sm00(85));
        case.holder_sm = Some(20);
        // The AARNN node (pid 621043) holds 136 MiB already.
        let decision = case.decide("aarnn", 1800, Some(621043));
        assert_eq!(decision.exit_code(), 0, "{}", decision.reason);
        assert_eq!(decision.gpus[0].holder_credit_mib, 136);
        assert_eq!(decision.gpus[0].utilization_pct, Some(65));
        // The same load from a non-holder is too much.
        assert_eq!(case.decide("aarnn", 64, None).exit_code(), 3);
    }

    #[test]
    fn a_fit_server_blocks_unless_allowed() {
        let mut case = Case::new(sm00(10));
        case.cmdline = |pid| match pid {
            3349448 => Some(args(N1SDP_FIT)),
            _ => sm00_cmdlines(pid),
        };
        let decision = case.decide("webots", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision
                .reason
                .contains("llama-server pid 3349448 may resize"),
            "{}",
            decision.reason
        );
        assert_eq!(decision.gpus[0].fit_pids, vec![3349448]);
        case.config.allow_with_fit = true;
        assert_eq!(case.decide("webots", 64, None).exit_code(), 0);
    }

    #[test]
    fn an_unreadable_llama_server_command_line_blocks() {
        let mut case = Case::new(sm00(10));
        case.cmdline = |_| None;
        let decision = case.decide("webots", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("cannot read the command line"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn fit_detection_follows_llama_cpp_arguments() {
        assert!(!uses_fit(&args(SM00_QWEN)));
        assert!(uses_fit(&args(N1SDP_FIT)));
        assert!(uses_fit(&args("llama-server -fit on -ngl 99 -c 4096")));
        assert!(uses_fit(&args("llama-server --fit=on -ngl 99 -c 4096")));
        assert!(!uses_fit(&args("llama-server --fit off -m x")));
        assert!(!uses_fit(&args("llama-server --fit=off --fit-target 512")));
        assert!(uses_fit(&args(
            "llama-server -ngl 99 -c 4096 --fit-target 512"
        )));
        // llama.cpp's default fit sizes whatever is left unset.
        assert!(uses_fit(&args("llama-server -m x -ngl 99")));
        assert!(uses_fit(&args("llama-server -m x -c 8192")));
        assert!(!uses_fit(&args("llama-server -m x -c 8192 -ngl 99")));
        // `--fit` followed by an unrelated flag means on.
        assert!(uses_fit(&args("llama-server --fit -ngl 99 -c 8192")));
    }

    #[test]
    fn gail_planned_vram_and_restarting_servers_are_reserved() {
        let mut case = Case::new(sm00(10));
        case.config.gail_reserve_mib = 1000;
        let decision = case.decide("webots", 1000, None);
        assert_eq!(decision.exit_code(), 3, "{}", decision.reason);
        assert_eq!(decision.gpus[0].spare_mib, 2742 - 1024 - 1000);
        // One server is restarting: its 3354 MiB looks free but stays Gail's.
        let mut inventory = sm00(10);
        inventory.apps.retain(|a| a.pid != 3155429);
        inventory.gpus[0].memory_free_mib = Some(2742 + 3354);
        let mut case = Case::new(inventory);
        case.seen.insert(
            UUID.into(),
            GailSeen {
                mib: 8806,
                time_unix: 0,
            },
        );
        let decision = case.decide("webots", 2000, None);
        assert_eq!(decision.exit_code(), 3, "{}", decision.reason);
        assert_eq!(decision.gpus[0].gail_planned_mib, 3354);
        assert_eq!(decision.gpus[0].spare_mib, 2742 - 1024);
    }

    #[test]
    fn other_leases_reserve_their_unallocated_vram() {
        let mut case = Case::new(sm00(10));
        case.leases.push(Lease {
            purpose: "webots".into(),
            pid: 4242,
            mib: 1500,
            uuid: UUID.into(),
            device_index: 0,
            uid: 1000,
            time_unix: 0,
            notify: crate::lease::Notify::File,
        });
        let decision = case.decide("aarnn", 512, None);
        assert_eq!(decision.exit_code(), 3, "{}", decision.reason);
        assert_eq!(decision.gpus[0].lease_reserved_mib, 1500);
        // Its own lease does not count against the holder.
        let decision = case.decide("webots", 1500, Some(4242));
        assert_eq!(decision.exit_code(), 0, "{}", decision.reason);
        // Allocated lease VRAM is already out of `free` and is not counted twice.
        case.inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 4242,
            process_name: "webots-bin".into(),
            used_mib: Some(1000),
        });
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.gpus[0].lease_reserved_mib, 500);
    }

    #[test]
    fn deny_list_and_bad_configuration_block() {
        let mut case = Case::new(sm00(10));
        case.config.deny = vec!["webots".into()];
        assert_eq!(case.decide("webots", 64, None).exit_code(), 3);
        assert_eq!(case.decide("aarnn", 64, None).exit_code(), 0);
        case.config.deny = vec![UUID.into()];
        assert_eq!(case.decide("aarnn", 64, None).exit_code(), 3);
        case.config.deny = vec!["*".into()];
        assert_eq!(case.decide("aarnn", 64, None).exit_code(), 3);
        case.config.deny.clear();
        case.status = ConfigStatus::Invalid {
            path: "x".into(),
            error: "cannot be read: Permission denied".into(),
        };
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(decision.reason.contains("Permission denied"));
    }

    #[test]
    fn a_driver_mismatch_is_not_spare_rather_than_no_gpu() {
        let mut inventory = sm00(0);
        inventory.gpus[0].memory_free_mib = None;
        inventory.smi_error = Some("nvidia-smi exited with status 18: Failed to initialize NVML: Driver/library version mismatch".into());
        inventory.apps.clear();
        let decision = Case::new(inventory).decide("aarnn", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("Driver/library version mismatch"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn an_unidentifiable_compute_process_blocks() {
        // nvidia-smi names a pid it cannot see "[Not Found]"; no proc entry.
        let mut inventory = sm00(10);
        inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 4242,
            process_name: "[Not Found]".into(),
            used_mib: Some(2000),
        });
        let mut case = Case::new(inventory);
        let decision = case.decide("aarnn", 512, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision.reason.contains("pid 4242 cannot be identified"),
            "{}",
            decision.reason
        );
        assert!(decision.gpus[0].fit_pids.contains(&4242));
        case.config.allow_with_fit = true;
        assert!(!case.decide("aarnn", 512, None).reason.contains("4242"));
    }

    #[test]
    fn a_gail_server_named_as_holder_gets_no_credit() {
        let case = Case::new(sm00(10));
        let honest = case.decide("webots", 6000, None);
        let claimed = case.decide("webots", 6000, Some(3349448));
        assert_eq!(claimed.gpus[0].holder_credit_mib, 0);
        assert_eq!(claimed.gpus[0].spare_mib, honest.gpus[0].spare_mib);
        assert_eq!(claimed.outcome, Outcome::NotSpare);
    }

    #[test]
    fn a_process_whose_pid_nvidia_smi_cannot_report_blocks() {
        let rows = crate::smi::parse_compute_apps("GPU-x, [N/A], 5452, llama-server\n");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, 0);
        let mut inventory = sm00(10);
        inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 0,
            process_name: "llama-server".into(),
            used_mib: Some(5452),
        });
        let decision = Case::new(inventory).decide("aarnn", 512, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision.reason.contains("pid 0 cannot be identified"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn remembered_gail_vram_is_capped_at_the_gpu_size() {
        let mut case = Case::new(sm00(10));
        case.seen.insert(
            UUID.into(),
            GailSeen {
                mib: 99_999_999,
                time_unix: 0,
            },
        );
        let decision = case.decide("aarnn", 0, None);
        let total = decision.gpus[0].memory_total_mib.unwrap();
        assert!(
            decision.gpus[0].gail_planned_mib <= total + case.config.gail_reserve_mib,
            "{:?}",
            decision.gpus[0]
        );
    }

    #[test]
    fn inside_a_container_nothing_is_spare() {
        let mut case = Case::new(sm00(10));
        case.foreign = true;
        let decision = case.decide("aarnn", 512, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(decision.reason.contains("container"), "{}", decision.reason);
    }

    #[test]
    fn a_need_beyond_i64_is_not_spare() {
        let case = Case::new(sm00(10));
        let decision = case.decide("aarnn", u64::MAX, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
    }

    #[test]
    fn the_gpu_with_most_spare_vram_wins() {
        let mut inventory = sm00(10);
        let mut second = inventory.gpus[0].clone();
        second.index = 1;
        second.uuid = "GPU-second".into();
        second.memory_free_mib = Some(8000);
        inventory.gpus.push(second);
        let decision = Case::new(inventory.clone()).decide("aarnn", 512, None);
        assert_eq!(decision.chosen.as_ref().map(|c| c.device), Some(1));
        inventory.gpus[1].memory_free_mib = Some(2742);
        let decision = Case::new(inventory).decide("aarnn", 512, None);
        assert_eq!(decision.chosen.as_ref().map(|c| c.device), Some(0));
    }
}
