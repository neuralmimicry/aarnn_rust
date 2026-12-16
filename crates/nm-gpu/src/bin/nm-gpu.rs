// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `nm-gpu`: GPU detector and arbiter CLI. See the library documentation for
//! the policy; the exit codes of `decide` and `lease` are a contract:
//! 0 spare (prints `vendor=nvidia device=<index> uuid=<uuid>`), 3 not spare
//! (prints `reason=<why>`), 4 no GPU. Other failures exit 1; usage errors 2.

use clap::{Parser, Subcommand, ValueEnum};
use nm_gpu::{Arbiter, Decision, Notify, Request, StatusReport};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "nm-gpu",
    version,
    about = "Detect GPUs and decide whether one is spare without taking Gail's VRAM"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum NotifyArg {
    /// Poll the release-request files (never signalled).
    File,
    /// Also send SIGUSR2 (the holder must handle it).
    Signal,
}

#[derive(Subcommand)]
enum Command {
    /// Show GPUs, their users, Gail's reservation, leases and spare VRAM.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Advisory: would a GPU be spare now? Exit 0 (spare), 3 (not spare), 4
    /// (no GPU). Takes no lock and records nothing: launchers use `lease`.
    Decide {
        #[arg(long)]
        purpose: String,
        #[arg(long = "need-mib")]
        need_mib: u64,
        /// Only consider this GPU (index or UUID).
        #[arg(long)]
        device: Option<String>,
        /// The process that already uses the GPU: its own VRAM and lease count
        /// as available to it.
        #[arg(long = "holder-pid")]
        holder_pid: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    /// Decide for <pid> and record a cooperative lease when spare (same exit codes as decide).
    Lease {
        #[arg(long)]
        purpose: String,
        #[arg(long = "need-mib")]
        need_mib: u64,
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        device: Option<String>,
        /// How the holder hears about release requests.
        #[arg(long, value_enum, default_value = "file")]
        notify: NotifyArg,
        #[arg(long)]
        json: bool,
    },
    /// Remove the caller's lease for a purpose and pid (without --pid: every
    /// lease the caller holds for that purpose).
    Unlease {
        #[arg(long)]
        purpose: String,
        #[arg(long)]
        pid: Option<u32>,
    },
    /// Ask lease holders to give their GPU back (request file + SIGUSR2 for signal holders).
    ReleaseRequest {
        #[arg(long)]
        purpose: Option<String>,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let arbiter = Arbiter::from_env();
    match cli.command {
        Command::Status { json } => {
            let report = arbiter.status();
            if json {
                print_json(&report)
            } else {
                print_status(&report);
                ExitCode::SUCCESS
            }
        }
        Command::Decide {
            purpose,
            need_mib,
            device,
            holder_pid,
            json,
        } => {
            let decision = arbiter.decide(&Request {
                purpose: &purpose,
                need_mib,
                holder_pid,
                device: device.as_deref(),
            });
            report_decision(&decision, json)
        }
        Command::Lease {
            purpose,
            need_mib,
            pid,
            device,
            notify,
            json,
        } => {
            let notify = match notify {
                NotifyArg::File => Notify::File,
                NotifyArg::Signal => Notify::Signal,
            };
            match arbiter.lease(&purpose, need_mib, pid, device.as_deref(), notify) {
                Ok(decision) => report_decision(&decision, json),
                Err(error) => fail(&format!(
                    "cannot record the lease in {}: {error}",
                    arbiter.store.dir().display()
                )),
            }
        }
        Command::Unlease { purpose, pid } => match arbiter.unlease(&purpose, pid) {
            Ok(removed) => {
                println!("removed={removed}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(&format!(
                "cannot update leases in {}: {error}",
                arbiter.store.dir().display()
            )),
        },
        Command::ReleaseRequest {
            purpose,
            device,
            json,
        } => match arbiter.release_request(purpose.as_deref(), device.as_deref()) {
            Ok(report) => {
                if json {
                    return print_json(&report);
                }
                println!(
                    "requested=1 holders={} signalled={} file={}",
                    report.matched.len(),
                    report.signalled.len(),
                    report.request_file
                );
                for (pid, error) in &report.signal_errors {
                    eprintln!("nm-gpu: pid {pid} not signalled: {error}");
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&format!(
                "cannot write the release request in {}: {error}",
                arbiter.store.dir().display()
            )),
        },
    }
}

fn report_decision(decision: &Decision, json: bool) -> ExitCode {
    if json {
        match serde_json::to_string_pretty(decision) {
            Ok(text) => println!("{text}"),
            Err(error) => return fail(&error.to_string()),
        }
    } else {
        println!("{}", decision.line());
    }
    ExitCode::from(decision.exit_code() as u8)
}

fn print_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("nm-gpu: {message}");
    ExitCode::from(1)
}

/// `text` with control characters escaped: process names and lease
/// purposes come from other users and must not drive the terminal.
fn shown(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

fn mib(value: Option<u64>) -> String {
    value.map_or_else(|| "?".to_string(), |v| v.to_string())
}

fn print_status(report: &StatusReport) {
    let config = match &report.config {
        nm_gpu::ConfigStatus::Defaults { path } => format!("{path} (absent: defaults)"),
        nm_gpu::ConfigStatus::Loaded { path } => path.clone(),
        nm_gpu::ConfigStatus::Invalid { path, error } => format!("{path} (INVALID: {error})"),
    };
    println!(
        "gpus={} driver={} config={config}",
        report.gpus.len(),
        report.driver_version.as_deref().unwrap_or("-")
    );
    if !report.overrides.is_empty() {
        println!("overrides: {}", shown(&report.overrides.join(" ")));
    }
    if report.gpus.is_empty() {
        println!("no GPU detected");
        return;
    }
    if let Some(error) = &report.smi_error {
        println!("nvidia-smi: {error}");
    }
    if let Some(error) = &report.apps_error {
        println!("compute processes: {error}");
    }
    for gpu in &report.gpus {
        let samples: Vec<String> = gpu.utilization_samples.iter().map(u32::to_string).collect();
        println!(
            "gpu {} {} name={:?} bus={} total={} used={} free={} MiB util={}% (samples {})",
            gpu.index,
            gpu.uuid,
            gpu.name,
            gpu.pci_bus_id,
            mib(gpu.memory_total_mib),
            mib(gpu.memory_used_mib),
            mib(gpu.memory_free_mib),
            gpu.utilization_pct
                .map_or_else(|| "?".to_string(), |u| u.to_string()),
            if samples.is_empty() {
                "-".to_string()
            } else {
                samples.join(",")
            }
        );
        for app in report.apps.iter().filter(|a| a.gpu_uuid == gpu.uuid) {
            println!(
                "  pid {} {} {} MiB",
                app.pid,
                shown(&app.process_name),
                mib(app.used_mib)
            );
        }
        for app in report
            .graphics_apps
            .iter()
            .filter(|a| a.gpu_uuid == gpu.uuid || a.gpu_uuid == gpu.pci_bus_id)
        {
            println!(
                "  pid {} {} {} MiB (graphics)",
                app.pid,
                shown(&app.process_name),
                mib(app.used_mib)
            );
        }
        for lease in report.leases.iter().filter(|l| l.uuid == gpu.uuid) {
            println!(
                "  lease purpose={} pid={} mib={} uid={} since={}",
                shown(&lease.purpose),
                lease.pid,
                lease.mib,
                lease.uid,
                lease.time_unix
            );
        }
        if let Some(a) = report.assessments.iter().find(|a| a.uuid == gpu.uuid) {
            println!(
                "  gail resident={} MiB pids={:?} planned={} MiB; leases reserve {} MiB; margin {} MiB",
                a.gail_resident_mib,
                a.gail_pids,
                a.gail_planned_mib,
                a.lease_reserved_mib,
                a.margin_mib
            );
            if a.blockers.is_empty() {
                println!("  spare={} MiB", a.spare_mib);
            } else {
                println!("  spare=0 ({})", shown(&a.blockers.join("; ")));
            }
        }
    }
}
