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
//!   `gail_reserve_mib` plus `max(remembered, floor) - resident`: whatever
//!   Gail held in the last `gail_memory_secs` or its configured floor
//!   (`gail_floor_mib`), whichever is larger, beyond what it holds now (a
//!   restarting, loading or failed-over server keeps its reservation);
//! - leases are accounted per pid: a pid's leases on a GPU reserve
//!   `max(0, sum - its VRAM there)`, and a holder re-checking is credited
//!   `max(0, its VRAM - its other leases)`. Every MiB figure from a file is
//!   capped at the GPU's size and summed without overflow;
//! - no release request for the GPU is outstanding (younger than
//!   `release_hold_secs`) unless Gail holds its full reservation again;
//! - the used VRAM not accounted for by the listed compute processes is at
//!   most `max_unaccounted_mib` (an invisible owner may be Gail's);
//! - the lease directory is usable (a missing or unreadable one hides other
//!   leases and Gail's memory).
//!
//! Gail's resident VRAM is already absent from `free`, so it is never handed
//! out. The GPU with the most spare VRAM wins; ties go to the lowest index.

use crate::config::{Config, ConfigStatus};
use crate::detect::{ComputeApp, Gpu, Inventory, Vendor};
use crate::lease::{GailSeen, Lease, ReleaseRequest};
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
    /// Release requests younger than `release_hold_secs`.
    pub release_requests: &'a [ReleaseRequest],
    /// Why the lease directory cannot be trusted (missing, unreadable, or
    /// Gail's memory could not be recorded); blocks every GPU.
    pub state_error: Option<String>,
    /// Milliseconds since the Unix epoch (for request ages).
    pub now_unix_ms: u64,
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

/// `true` when the program (nvidia-smi's process name or argv[0]) is named
/// `prefix*`, like `llama-server-pr33626`.
fn program_named(app: &ComputeApp, cmdline: Option<&[String]>, prefix: &str) -> bool {
    basename(app.process_name.trim()).starts_with(prefix)
        || cmdline
            .and_then(|args| args.first())
            .is_some_and(|argv0| basename(argv0).starts_with(prefix))
}

/// `true` when the process is one of Gail's: any llama.cpp server or ollama
/// (one of Gail's provider backends), or a process whose name or command
/// line contains one of `gail_process_match`.
pub fn is_gail(app: &ComputeApp, cmdline: Option<&[String]>, config: &Config) -> bool {
    is_llama_server(app, cmdline)
        || is_ollama(app, cmdline)
        || config.gail_process_match.iter().any(|pattern| {
            !pattern.is_empty()
                && (app.process_name.contains(pattern.as_str())
                    || cmdline
                        .is_some_and(|args| args.iter().any(|a| a.contains(pattern.as_str()))))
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

/// `true` when the process is a llama.cpp server (`llama-server*`: PR
/// builds carry a suffix).
pub fn is_llama_server(app: &ComputeApp, cmdline: Option<&[String]>) -> bool {
    program_named(app, cmdline, "llama-server")
}

/// `true` when the process is ollama (its server or a model runner).
pub fn is_ollama(app: &ComputeApp, cmdline: Option<&[String]>) -> bool {
    program_named(app, cmdline, "ollama")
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
/// `--ctx-size` left unset. `--fit off` disables all of it. `-ngl -1` and
/// `-ngl auto` leave the layer count to the fit, as does `-c 0` (the
/// model's context) for the context, so they count as unset.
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
            "-ngl" | "--gpu-layers" | "--n-gpu-layers" | "-c" | "--ctx-size" => {
                let value = match inline {
                    Some(v) => Some(v),
                    None => {
                        let next = args.get(i + 1).map(String::as_str);
                        if next.is_some() {
                            i += 1;
                        }
                        next
                    }
                };
                let value = value.map(|v| v.trim().to_ascii_lowercase());
                if flag == "-c" || flag == "--ctx-size" {
                    has_ctx = value.as_deref().is_some_and(|v| v != "0");
                } else {
                    has_ngl = value.as_deref().is_some_and(|v| v != "-1" && v != "auto");
                }
            }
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
    if let Some(error) = &inputs.state_error {
        blockers.push(format!(
            "lease directory unusable (other leases and Gail's memory unknown): {error}"
        ));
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
        if is_ollama(app, args) && !config.allow_with_fit {
            fit_pids.push(app.pid);
            blockers.push(format!(
                "ollama pid {} sizes its layers to the VRAM free when it reloads a model; allow_with_fit = true overrides",
                app.pid
            ));
            continue;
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
    let total = gpu.memory_total_mib.unwrap_or(u64::MAX);
    let capped = |mib: u64| mib.min(total);
    let remembered = capped(inputs.gail_seen.get(&gpu.uuid).map_or(0, |seen| seen.mib));
    // The floor holds whether or not Gail runs now (reboot, rotation,
    // failover to the CPU, a server still loading). Unset fails closed: /run
    // is empty after every reboot, so nothing else protects Gail then.
    let floor = match config.gail_floor_for(gpu.index, &gpu.uuid) {
        // An explicit 0 is for GPUs Gail never uses. Where Gail runs it is
        // more likely a template default (`| default(0)`) than a decision,
        // and it would bring back the unprotected reboot window.
        Ok(0) if !gail_pids.is_empty() || remembered > 0 => {
            blockers.push(
                "gail_floor_mib is 0 but Gail runs on this GPU; set its model size".to_string(),
            );
            0
        }
        Ok(floor) => capped(floor),
        Err(reason) => {
            blockers.push(reason);
            0
        }
    };
    // A per-GPU key that names no detected GPU is a typo (or a stale UUID):
    // the GPU it meant would otherwise go unprotected.
    for key in config.gail_floor_mib_by_gpu.keys() {
        if !inventory
            .gpus
            .iter()
            .any(|g| &g.uuid == key || &g.index.to_string() == key)
        {
            blockers.push(format!(
                "gail_floor_mib_by_gpu key {key:?} matches no detected GPU"
            ));
        }
    }
    let gail_target = remembered.max(floor);
    let gail_planned_mib = gail_target
        .saturating_sub(gail_resident_mib)
        .saturating_add(config.gail_reserve_mib);

    // Leases per pid (each capped, summed without overflow); the holder's
    // lease for this purpose is the one being decided, so it is left out.
    // Gail's VRAM is never available to anyone, whoever claims to hold it.
    let holder = request.holder_pid.filter(|pid| !gail_pids.contains(pid));
    let mut leased_by_pid: BTreeMap<u32, u64> = BTreeMap::new();
    for lease in inputs.leases.iter().filter(|lease| lease.uuid == gpu.uuid) {
        if Some(lease.pid) == holder && lease.purpose == request.purpose {
            continue;
        }
        let sum = leased_by_pid.entry(lease.pid).or_insert(0);
        *sum = sum.saturating_add(capped(lease.mib)).min(total);
    }
    // A holder may re-use only VRAM it leased for this purpose: its VRAM
    // first covers its other leases, and VRAM it never leased is not its to
    // hand to itself. A pid's leases reserve what it has not allocated yet.
    let holder_lease_mib = holder.map_or(0, |pid| {
        inputs
            .leases
            .iter()
            .filter(|l| l.uuid == gpu.uuid && l.pid == pid && l.purpose == request.purpose)
            .map(|l| capped(l.mib))
            .fold(0u64, u64::saturating_add)
            .min(total)
    });
    let holder_credit_mib = holder.map_or(0, |pid| {
        inventory
            .used_by(&gpu.uuid, pid)
            .saturating_sub(leased_by_pid.get(&pid).copied().unwrap_or(0))
            .min(holder_lease_mib)
    });
    let lease_reserved_mib = leased_by_pid
        .iter()
        .map(|(&pid, &leased)| leased.saturating_sub(inventory.used_by(&gpu.uuid, pid)))
        .fold(0u64, u64::saturating_add);

    let free = gpu.memory_free_mib;
    let spare_mib = free.map_or(i64::MIN, |free| {
        let wide = i128::from(free) + i128::from(holder_credit_mib)
            - i128::from(config.margin_mib)
            - i128::from(gail_planned_mib)
            - i128::from(lease_reserved_mib);
        i64::try_from(wide).unwrap_or(if wide < 0 { i64::MIN } else { i64::MAX })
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

    // VRAM nobody listed holds: its owner may be one of Gail's servers in
    // another namespace (nvidia-smi lists only the processes it can see).
    // Graphics users (Xorg, Webots rendering) count as listed when
    // nvidia-smi reports their memory.
    if let (Some(used), None) = (gpu.memory_used_mib, &inventory.apps_error) {
        let unaccounted = used.saturating_sub(inventory.listed_mib(gpu));
        if unaccounted > config.max_unaccounted_mib {
            let graphics = match &inventory.graphics_error {
                Some(error) => format!("; graphics processes unknown: {error}"),
                None => String::new(),
            };
            blockers.push(format!(
                "{unaccounted} MiB used by processes nvidia-smi does not list or whose memory it does not report (another namespace or container; max_unaccounted_mib {}){graphics}",
                config.max_unaccounted_mib
            ));
        }
    }

    // VRAM freed for Gail's rotation is not handed to the next lease: an
    // outstanding release request holds grants until Gail is back to its
    // full reservation or the request has aged out.
    if let Some(request) = inputs
        .release_requests
        .iter()
        .filter(|r| r.applies_to_device(gpu.index, &gpu.uuid))
        .max_by_key(|r| r.time_unix_ms)
    {
        let gail_back = gail_target > 0 && gail_resident_mib >= gail_target;
        if !gail_back {
            blockers.push(format!(
                "release request by pid {} {} s ago is outstanding (new grants wait until Gail holds {} MiB again or {} s pass)",
                request.requester_pid,
                inputs.now_unix_ms.saturating_sub(request.time_unix_ms) / 1000,
                gail_target,
                config.release_hold_secs
            ));
        }
    }

    let holder_here =
        holder_lease_mib > 0 && holder.is_some_and(|pid| inventory.used_by(&gpu.uuid, pid) > 0);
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

    // gpu-a, 16 Dec 2026: two Gail servers, the AARNN node, 2742 MiB free.
    fn gpu_a(util: u32) -> Inventory {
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
                    process_name: "/opt/llama.cpp/build-gpu-a/bin/llama-server".into(),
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
                    process_name: "/opt/llama.cpp/build-gpu-a/bin/llama-server".into(),
                    used_mib: Some(3354),
                },
            ],
            driver_version: Some("610.43.02".into()),
            smi_error: None,
            apps_error: None,
            ..Inventory::default()
        }
    }

    const GPU_A_QWEN: &str = "/opt/llama.cpp/build-gpu-a/bin/llama-server --model /m --port 18080 --ctx-size 16384 --n-gpu-layers 999 --split-mode none";
    const LLM_HOST_FIT: &str = "/opt/llama.cpp/bin/llama-server --model /m --fit --fit-target 1536";

    fn gpu_a_cmdlines(pid: u32) -> Option<Vec<String>> {
        match pid {
            3349448 | 3155429 => Some(args(GPU_A_QWEN)),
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
        requests: Vec<ReleaseRequest>,
        state_error: Option<String>,
    }

    const GPU_A_GAIL_MIB: u64 = 5452 + 3354;

    impl Case {
        fn new(inventory: Inventory) -> Self {
            Self {
                inventory,
                // A configured host: gpu-a's floor is its Gail servers' size
                // (5452 + 3354 MiB). The unset floor has its own test.
                config: Config {
                    gail_floor_mib: Some(GPU_A_GAIL_MIB),
                    ..Config::default()
                },
                status: ConfigStatus::Defaults {
                    path: "/etc/neuralmimicry/nm-gpu.toml".into(),
                },
                leases: Vec::new(),
                seen: BTreeMap::new(),
                cmdline: gpu_a_cmdlines,
                holder_sm: None,
                foreign: false,
                requests: Vec::new(),
                state_error: None,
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
                release_requests: &self.requests,
                state_error: self.state_error.clone(),
                now_unix_ms: 1_800_000_000_000,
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
        let decision = Case::new(gpu_a(10)).decide("webots", 1024, None);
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
        let decision = Case::new(gpu_a(10)).decide("webots", 2000, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("needs 2000 MiB, spare 1718 MiB"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn a_busy_gpu_is_not_spare() {
        let decision = Case::new(gpu_a(90)).decide("aarnn", 64, None);
        assert_eq!(decision.exit_code(), 3);
        assert!(
            decision.reason.contains("utilisation 90%"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn a_holder_rechecking_discounts_its_own_vram_and_load() {
        let mut case = Case::new(gpu_a(85));
        case.holder_sm = Some(20);
        // The AARNN node (pid 621043) leased 512 MiB and holds 136 already.
        case.leases.push(Lease {
            purpose: "aarnn".into(),
            pid: 621043,
            mib: 512,
            uuid: UUID.into(),
            device_index: 0,
            uid: 1000,
            time_unix: 0,
            notify: crate::lease::Notify::File,
            start_time: None,
        });
        let decision = case.decide("aarnn", 1800, Some(621043));
        assert_eq!(decision.exit_code(), 0, "{}", decision.reason);
        assert_eq!(decision.gpus[0].holder_credit_mib, 136);
        assert_eq!(decision.gpus[0].utilization_pct, Some(65));
        // The same load from a non-holder is too much.
        assert_eq!(case.decide("aarnn", 64, None).exit_code(), 3);
    }

    #[test]
    fn a_fit_server_blocks_unless_allowed() {
        let mut case = Case::new(gpu_a(10));
        case.cmdline = |pid| match pid {
            3349448 => Some(args(LLM_HOST_FIT)),
            _ => gpu_a_cmdlines(pid),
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
        let mut case = Case::new(gpu_a(10));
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
        assert!(!uses_fit(&args(GPU_A_QWEN)));
        assert!(uses_fit(&args(LLM_HOST_FIT)));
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
        let mut case = Case::new(gpu_a(10));
        case.config.gail_reserve_mib = 1000;
        let decision = case.decide("webots", 1000, None);
        assert_eq!(decision.exit_code(), 3, "{}", decision.reason);
        assert_eq!(decision.gpus[0].spare_mib, 2742 - 1024 - 1000);
        // One server is restarting: its 3354 MiB looks free but stays Gail's.
        let mut inventory = gpu_a(10);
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
        let mut case = Case::new(gpu_a(10));
        case.leases.push(Lease {
            purpose: "webots".into(),
            pid: 4242,
            mib: 1500,
            uuid: UUID.into(),
            device_index: 0,
            uid: 1000,
            time_unix: 0,
            notify: crate::lease::Notify::File,
            start_time: None,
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
        let mut case = Case::new(gpu_a(10));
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
        let mut inventory = gpu_a(0);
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
        let mut inventory = gpu_a(10);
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
        let case = Case::new(gpu_a(10));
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
        let mut inventory = gpu_a(10);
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
        let mut case = Case::new(gpu_a(10));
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
        let mut case = Case::new(gpu_a(10));
        case.foreign = true;
        let decision = case.decide("aarnn", 512, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(decision.reason.contains("container"), "{}", decision.reason);
    }

    #[test]
    fn a_need_beyond_i64_is_not_spare() {
        let case = Case::new(gpu_a(10));
        let decision = case.decide("aarnn", u64::MAX, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
    }

    #[test]
    fn the_gpu_with_most_spare_vram_wins() {
        let mut inventory = gpu_a(10);
        let mut second = inventory.gpus[0].clone();
        second.index = 1;
        second.uuid = "GPU-second".into();
        second.memory_free_mib = Some(8000);
        // Nothing runs on it: only the driver's own VRAM is in use.
        second.memory_used_mib = Some(200);
        inventory.gpus.push(second);
        // Gail runs on GPU 0 only.
        let case = |inventory: Inventory| {
            let mut case = Case::new(inventory);
            case.config.gail_floor_mib_by_gpu =
                BTreeMap::from([(UUID.to_string(), GPU_A_GAIL_MIB), ("1".to_string(), 0)]);
            case
        };
        let decision = case(inventory.clone()).decide("aarnn", 512, None);
        assert_eq!(decision.chosen.as_ref().map(|c| c.device), Some(1));
        inventory.gpus[1].memory_free_mib = Some(2742);
        let decision = case(inventory).decide("aarnn", 512, None);
        assert_eq!(decision.chosen.as_ref().map(|c| c.device), Some(0));
    }

    fn webots_lease(pid: u32, purpose: &str, mib: u64) -> Lease {
        Lease {
            purpose: purpose.into(),
            pid,
            mib,
            uuid: UUID.into(),
            device_index: 0,
            uid: 1000,
            time_unix: 0,
            notify: crate::lease::Notify::File,
            start_time: None,
        }
    }

    // Review finding 1: a lease's MiB is written by any local user.
    #[test]
    fn a_lease_claiming_more_than_the_gpu_cannot_create_spare_vram() {
        let mut inventory = gpu_a(10);
        inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 4242,
            process_name: "/usr/bin/x".into(),
            used_mib: Some(0),
        });
        let mut case = Case::new(inventory);
        let honest = case.decide("x", 0, None).gpus[0].spare_mib;
        for mib in [u64::MAX - 99_999, u64::MAX, i64::MAX as u64 + 1] {
            case.leases = vec![webots_lease(4242, "x", mib)];
            let decision = case.decide("x", 90_000, None);
            assert_eq!(decision.outcome, Outcome::NotSpare, "mib {mib}");
            let gpu = &decision.gpus[0];
            assert!(gpu.spare_mib <= honest, "mib {mib}: {gpu:?}");
            assert!(gpu.lease_reserved_mib <= 12288, "mib {mib}: {gpu:?}");
        }
        // Two huge leases do not wrap either.
        case.leases = vec![
            webots_lease(4242, "x", u64::MAX),
            webots_lease(4243, "y", u64::MAX),
        ];
        assert!(case.decide("x", 0, None).gpus[0].spare_mib <= honest);
    }

    fn rotating_gpu(gail_mib: Option<u64>) -> Inventory {
        // A 12 GB GPU; Gail's only server is restarting (or holds gail_mib).
        let mut inventory = gpu_a(5);
        inventory.apps.clear();
        let used = gail_mib.unwrap_or(0);
        if let Some(mib) = gail_mib {
            inventory.apps.push(ComputeApp {
                gpu_uuid: UUID.into(),
                pid: 3349448,
                process_name: "/opt/llama.cpp/build-gpu-a/bin/llama-server".into(),
                used_mib: Some(mib),
            });
        }
        inventory.gpus[0].memory_used_mib = Some(used);
        inventory.gpus[0].memory_free_mib = Some(12288 - used);
        inventory
    }

    // Review finding 2: Gail restarting more than gail_memory_secs after the
    // last nm-gpu call (or after a reboot) lost its whole reservation.
    #[test]
    fn gail_floor_holds_while_gail_is_not_running() {
        let mut case = Case::new(rotating_gpu(None));
        case.config.gail_floor_mib = Some(8000);
        let decision = case.decide("aarnn", 11_000, None);
        assert_eq!(decision.outcome, Outcome::NotSpare, "{}", decision.reason);
        assert_eq!(decision.gpus[0].gail_planned_mib, 8000);
        assert_eq!(decision.gpus[0].spare_mib, 12288 - 1024 - 8000);
        assert_eq!(case.decide("aarnn", 3000, None).outcome, Outcome::Spare);
        // A loading server holds part of it; the rest stays reserved.
        let mut case = Case::new(rotating_gpu(Some(5000)));
        case.config.gail_floor_mib = Some(8000);
        assert_eq!(case.decide("aarnn", 0, None).gpus[0].gail_planned_mib, 3000);
        // Per-GPU floors override the default, by UUID or index.
        case.config.gail_floor_mib_by_gpu.insert(UUID.into(), 9000);
        assert_eq!(case.decide("aarnn", 0, None).gpus[0].gail_planned_mib, 4000);
        case.config.gail_floor_mib_by_gpu.clear();
        case.config.gail_floor_mib_by_gpu.insert("0".into(), 6000);
        assert_eq!(case.decide("aarnn", 0, None).gpus[0].gail_planned_mib, 1000);
    }

    // Review finding 4: one pid holding two purposes was counted twice.
    #[test]
    fn a_pid_with_two_leases_is_not_counted_twice() {
        let mut inventory = rotating_gpu(Some(5000));
        inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 4242,
            process_name: "/usr/bin/aarnn_rust".into(),
            used_mib: Some(3000),
        });
        inventory.gpus[0].memory_used_mib = Some(8000);
        inventory.gpus[0].memory_free_mib = Some(4288);
        let mut case = Case::new(inventory);
        case.cmdline = |pid| match pid {
            3349448 => Some(args(GPU_A_QWEN)),
            4242 => Some(args("/usr/bin/aarnn_rust --node")),
            _ => None,
        };
        case.config.gail_reserve_mib = 2000;
        // This GPU's Gail server is 5000 MiB.
        case.config.gail_floor_mib = Some(5000);
        case.leases = vec![webots_lease(4242, "aarnn", 3000)];
        let plain = case.decide("dphys", 3000, None);
        assert_eq!(plain.gpus[0].spare_mib, 1264, "{}", plain.reason);
        // Its 3000 MiB are its aarnn lease's: nothing more to re-use.
        let holder = case.decide("dphys", 3000, Some(4242));
        assert_eq!(holder.outcome, Outcome::NotSpare, "{:?}", holder.gpus[0]);
        assert_eq!(holder.gpus[0].holder_credit_mib, 0);
        assert_eq!(holder.gpus[0].spare_mib, 1264);
        // Re-checking its aarnn lease it may count its own VRAM.
        assert_eq!(
            case.decide("aarnn", 3000, Some(4242)).outcome,
            Outcome::Spare
        );
        // With both leases recorded, the second one's 3000 MiB are reserved.
        case.leases.push(webots_lease(4242, "dphys", 3000));
        assert_eq!(
            case.decide("status", 0, None).gpus[0].lease_reserved_mib,
            3000
        );
    }

    fn request(device: Option<&str>) -> ReleaseRequest {
        ReleaseRequest {
            time_unix_ms: 1_800_000_000_000 - 30_000,
            purpose: Some("webots".into()),
            device: device.map(str::to_string),
            requester_pid: 777,
            uid: 1000,
        }
    }

    // Review finding 8: VRAM freed for Gail's rotation went to the next lease.
    #[test]
    fn a_release_request_holds_new_grants_until_gail_is_back() {
        let mut case = Case::new(rotating_gpu(Some(5000)));
        case.seen.insert(
            UUID.into(),
            GailSeen {
                mib: 8806,
                time_unix: 0,
            },
        );
        assert_eq!(case.decide("aarnn", 64, None).outcome, Outcome::Spare);
        case.requests = vec![request(None)];
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision.reason.contains("release request by pid 777"),
            "{}",
            decision.reason
        );
        // A request for another GPU does not hold this one.
        case.requests = vec![request(Some("GPU-other"))];
        assert_eq!(case.decide("aarnn", 64, None).outcome, Outcome::Spare);
        case.requests = vec![request(Some("0"))];
        assert_eq!(case.decide("aarnn", 64, None).outcome, Outcome::NotSpare);
        // Gail back at its full size releases the hold.
        let mut back = Case::new(rotating_gpu(Some(8806)));
        back.seen = case.seen.clone();
        back.requests = vec![request(None)];
        assert_eq!(back.decide("aarnn", 64, None).outcome, Outcome::Spare);
        // Nothing known about Gail: the hold lasts until the request ages out.
        let mut unknown = Case::new(rotating_gpu(None));
        unknown.requests = vec![request(None)];
        assert_eq!(unknown.decide("aarnn", 64, None).outcome, Outcome::NotSpare);
    }

    // Review finding 9: a llama.cpp PR build and ollama were missed.
    #[test]
    fn pr_builds_of_llama_server_and_ollama_are_gail() {
        let config = Config::default();
        let app = |name: &str| ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 3349448,
            process_name: name.into(),
            used_mib: Some(8000),
        };
        let pr = "/opt/llama.cpp/bin/llama-server-pr33626";
        let pr_args = args(&format!("{pr} --model /m --fit on"));
        assert!(is_llama_server(&app(pr), Some(&pr_args)));
        assert!(is_gail(&app(pr), Some(&pr_args), &config));
        let ollama = app("/usr/local/bin/ollama");
        let ollama_args = args("/usr/local/bin/ollama runner --model /m --port 4242");
        assert!(is_gail(&ollama, Some(&ollama_args), &config));
        let mut no_patterns = config.clone();
        no_patterns.gail_process_match.clear();
        assert!(is_gail(&app(pr), Some(&pr_args), &no_patterns));
        assert!(is_gail(&ollama, Some(&ollama_args), &no_patterns));
        // On a GPU: the PR build's --fit and ollama's reload sizing block.
        for (name, line) in [
            (
                pr,
                "/opt/llama.cpp/bin/llama-server-pr33626 --model /m --fit on",
            ),
            (
                "/usr/local/bin/ollama",
                "/usr/local/bin/ollama runner --model /m",
            ),
        ] {
            let mut inventory = rotating_gpu(Some(8000));
            inventory.apps[0].process_name = name.into();
            let mut case = Case::new(inventory);
            case.cmdline = match line.contains("ollama") {
                true => |_| Some(args("/usr/local/bin/ollama runner --model /m")),
                false => |_| {
                    Some(args(
                        "/opt/llama.cpp/bin/llama-server-pr33626 --model /m --fit on",
                    ))
                },
            };
            let decision = case.decide("aarnn", 64, None);
            assert_eq!(decision.outcome, Outcome::NotSpare, "{name}");
            assert_eq!(decision.gpus[0].gail_resident_mib, 8000, "{name}");
            assert_eq!(decision.gpus[0].fit_pids, vec![3349448], "{name}");
        }
    }

    // Review finding 6 (safety net): inside an undetected container
    // nvidia-smi lists none of the host's processes.
    #[test]
    fn vram_that_no_listed_process_holds_blocks() {
        let mut inventory = gpu_a(10);
        inventory.apps.clear();
        let decision = Case::new(inventory).decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision
                .reason
                .contains("9168 MiB used by processes nvidia-smi does not list"),
            "{}",
            decision.reason
        );
        // gpu-a as captured: 226 MiB are the driver's own.
        assert_eq!(
            Case::new(gpu_a(10)).decide("aarnn", 64, None).outcome,
            Outcome::Spare
        );
    }

    // Review finding 3 (policy side): an unusable lease directory blocks.
    #[test]
    fn an_unusable_lease_directory_blocks() {
        let mut case = Case::new(gpu_a(10));
        case.state_error = Some("/run/nm-gpu: No such file or directory".into());
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision.reason.contains("lease directory unusable"),
            "{}",
            decision.reason
        );
    }

    #[test]
    fn fit_defaults_left_to_llama_cpp_count_as_unset() {
        assert!(uses_fit(&args("llama-server -m x -ngl -1 -c 8192")));
        assert!(uses_fit(&args("llama-server -m x -ngl auto -c 8192")));
        assert!(uses_fit(&args(
            "llama-server -m x --n-gpu-layers=-1 -c 8192"
        )));
        assert!(uses_fit(&args("llama-server -m x -ngl 99 -c 0")));
        assert!(uses_fit(&args("llama-server -m x -ngl 99 --ctx-size=0")));
        assert!(!uses_fit(&args("llama-server -m x -ngl all -c 8192")));
        assert!(!uses_fit(&args(
            "llama-server -m x --n-gpu-layers=99 --ctx-size=8192"
        )));
    }

    // Round 2, item 1: the floor failed open at its default of 0.
    #[test]
    fn an_unset_gail_floor_makes_nothing_spare() {
        let mut case = Case::new(rotating_gpu(None));
        case.config.gail_floor_mib = None;
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision
                .reason
                .contains("gail_floor_mib not configured; set 0 explicitly on hosts without Gail"),
            "{}",
            decision.reason
        );
        // An explicit 0 (a host without Gail) is spare.
        case.config.gail_floor_mib = Some(0);
        assert_eq!(case.decide("aarnn", 64, None).outcome, Outcome::Spare);
        // The release hold now has a target: the old 6000 MiB server is
        // still resident when the rotation asks for 9000.
        let mut rotation = Case::new(rotating_gpu(Some(6000)));
        rotation.config.gail_floor_mib = Some(9000);
        rotation.requests = vec![request(None)];
        assert_eq!(
            rotation.decide("aarnn", 64, None).outcome,
            Outcome::NotSpare
        );
    }

    // Round 3, item 2: `{{ floor | default(0) }}` in a template would
    // satisfy the required floor on a GPU where Gail runs.
    #[test]
    fn a_zero_floor_where_gail_runs_blocks() {
        const REASON: &str = "gail_floor_mib is 0 but Gail runs on this GPU; set its model size";
        // Gail resident.
        let mut case = Case::new(gpu_a(10));
        case.config.gail_floor_mib = Some(0);
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(decision.reason.contains(REASON), "{}", decision.reason);
        // The same through the per-GPU table.
        case.config.gail_floor_mib = None;
        case.config.gail_floor_mib_by_gpu = BTreeMap::from([(UUID.to_string(), 0)]);
        let decision = case.decide("aarnn", 64, None);
        assert!(decision.reason.contains(REASON), "{}", decision.reason);
        // Gail not running now but remembered on this GPU (a rotation).
        let mut case = Case::new(rotating_gpu(None));
        case.config.gail_floor_mib = Some(0);
        case.seen.insert(
            UUID.into(),
            GailSeen {
                mib: 6000,
                time_unix: 0,
            },
        );
        let decision = case.decide("aarnn", 64, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(decision.reason.contains(REASON), "{}", decision.reason);
        // A GPU Gail has not used: 0 is the right floor.
        case.seen.clear();
        assert_eq!(case.decide("aarnn", 64, None).outcome, Outcome::Spare);
        // A real floor where Gail runs.
        let mut case = Case::new(gpu_a(10));
        case.config.gail_floor_mib = Some(GPU_A_GAIL_MIB);
        let decision = case.decide("aarnn", 64, None);
        assert!(!decision.reason.contains(REASON), "{}", decision.reason);
        assert_eq!(decision.outcome, Outcome::Spare, "{}", decision.reason);
    }

    // Round 2, item 2: a mistyped UUID fell back to the global floor.
    #[test]
    fn per_gpu_floors_must_name_the_detected_gpus() {
        let mut case = Case::new(rotating_gpu(None));
        case.config.gail_floor_mib = Some(0);
        // One hex digit off.
        case.config
            .gail_floor_mib_by_gpu
            .insert("GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4f".into(), 8000);
        let decision = case.decide("aarnn", 11_000, None);
        assert_eq!(decision.outcome, Outcome::NotSpare);
        assert!(
            decision.reason.contains("matches no detected GPU"),
            "{}",
            decision.reason
        );
        assert!(
            decision.reason.contains("no entry for GPU 0"),
            "{}",
            decision.reason
        );
        // The right key works; the global floor is not used beside a table.
        case.config.gail_floor_mib_by_gpu.clear();
        case.config.gail_floor_mib_by_gpu.insert(UUID.into(), 8000);
        let decision = case.decide("aarnn", 3000, None);
        assert_eq!(decision.outcome, Outcome::Spare, "{}", decision.reason);
        assert_eq!(decision.gpus[0].gail_planned_mib, 8000);
    }

    // Round 2, item 3: VRAM used without a lease was credited to the same
    // process's later lease.
    #[test]
    fn vram_used_without_a_lease_is_not_credited() {
        let mut inventory = rotating_gpu(Some(5000));
        inventory.apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 4242,
            process_name: "/usr/bin/x".into(),
            used_mib: Some(3000),
        });
        inventory.gpus[0].memory_used_mib = Some(8000);
        inventory.gpus[0].memory_free_mib = Some(4288);
        let mut case = Case::new(inventory);
        case.cmdline = |pid| match pid {
            3349448 => Some(args(GPU_A_QWEN)),
            _ => Some(args("/usr/bin/x")),
        };
        let decision = case.decide("x", 4000, Some(4242));
        assert_eq!(decision.gpus[0].holder_credit_mib, 0);
        assert_eq!(
            decision.outcome,
            Outcome::NotSpare,
            "{:?}",
            decision.gpus[0]
        );
        // With a 2000 MiB lease for this purpose it may re-use only that.
        case.leases = vec![webots_lease(4242, "x", 2000)];
        assert_eq!(
            case.decide("x", 4000, Some(4242)).gpus[0].holder_credit_mib,
            2000
        );
    }

    // Round 2, item 4: graphics users made the GPU "not spare".
    #[test]
    fn graphics_processes_with_reported_memory_are_accounted() {
        let mut inventory = gpu_a(10);
        // Webots renders with 1500 MiB (not a compute process).
        inventory.gpus[0].memory_used_mib = Some(9168 + 1500);
        inventory.gpus[0].memory_free_mib = Some(2742 - 1500);
        let blocked = Case::new(inventory.clone()).decide("webots", 64, None);
        assert_eq!(blocked.outcome, Outcome::NotSpare);
        inventory.graphics_apps.push(ComputeApp {
            gpu_uuid: UUID.into(),
            pid: 5555,
            process_name: "webots-bin".into(),
            used_mib: Some(1500),
        });
        let decision = Case::new(inventory.clone()).decide("webots", 64, None);
        assert_eq!(decision.outcome, Outcome::Spare, "{}", decision.reason);
        // Its graphics VRAM counts as its use against its lease.
        let mut case = Case::new(inventory.clone());
        case.leases = vec![webots_lease(5555, "webots", 1500)];
        assert_eq!(case.decide("aarnn", 0, None).gpus[0].lease_reserved_mib, 0);
        // Memory the driver does not report stays unexplained.
        inventory.graphics_apps[0].used_mib = None;
        assert_eq!(
            Case::new(inventory).decide("webots", 64, None).outcome,
            Outcome::NotSpare
        );
    }
}
