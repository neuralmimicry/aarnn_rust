// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! GPU detection from `/proc/driver/nvidia` and short-lived, time-bounded
//! `nvidia-smi` calls. No NVML handle is kept: a long-lived NVML client was
//! implicated in an Xid 79 on a qc host, so every query is a separate process
//! that exits before nm-gpu returns.

use crate::host::{Host, SmiError};
use crate::smi::{self, APPS_QUERY, CSV_FORMAT, GPU_QUERY, UTIL_QUERY, XML_QUERY};
use serde::Serialize;
use std::time::Duration;

/// GPU vendor. Only NVIDIA is detected today; the field keeps the CLI output
/// (`vendor=nvidia ...`) stable when others are added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Nvidia,
}

impl Vendor {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvidia => "nvidia",
        }
    }
}

/// One detected GPU.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Gpu {
    pub vendor: Vendor,
    /// `nvidia-smi` index (PCI bus order).
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub pci_bus_id: String,
    /// `None` when `nvidia-smi` could not report it.
    pub memory_total_mib: Option<u64>,
    pub memory_used_mib: Option<u64>,
    pub memory_free_mib: Option<u64>,
    /// Mean of [`Gpu::utilization_samples`].
    pub utilization_pct: Option<u32>,
    pub utilization_samples: Vec<u32>,
}

/// One process holding a compute context on a GPU.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComputeApp {
    pub gpu_uuid: String,
    pub pid: u32,
    pub process_name: String,
    pub used_mib: Option<u64>,
}

/// Everything detection found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Inventory {
    pub gpus: Vec<Gpu>,
    pub apps: Vec<ComputeApp>,
    /// Kernel module version (`/proc/driver/nvidia/version`), else the
    /// `nvidia-smi` driver version.
    pub driver_version: Option<String>,
    /// Set when the driver lists GPUs but `nvidia-smi` could not describe
    /// them (memory and utilisation are then unknown).
    pub smi_error: Option<String>,
    /// Set when the compute-process list could not be read; without it Gail's
    /// servers cannot be identified.
    pub apps_error: Option<String>,
    /// Graphics-only processes (Xorg, OpenGL renderers such as Webots) with
    /// their VRAM, read only when the compute processes leave used VRAM
    /// unexplained (`gpu_uuid` holds the UUID, or the bus id).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub graphics_apps: Vec<ComputeApp>,
    /// Set when the graphics processes were needed but could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graphics_error: Option<String>,
}

impl Inventory {
    /// `true` when at least one GPU was detected.
    pub fn has_gpu(&self) -> bool {
        !self.gpus.is_empty()
    }

    /// Compute processes on the GPU with `uuid`.
    pub fn apps_on<'a>(&'a self, uuid: &'a str) -> impl Iterator<Item = &'a ComputeApp> + 'a {
        self.apps.iter().filter(move |app| app.gpu_uuid == uuid)
    }

    /// Graphics-only processes on the GPU (`uuid`, or its bus id `bus`).
    pub fn graphics_on<'a>(
        &'a self,
        uuid: &'a str,
        bus: &'a str,
    ) -> impl Iterator<Item = &'a ComputeApp> + 'a {
        self.graphics_apps
            .iter()
            .filter(move |app| app.gpu_uuid == uuid || (!bus.is_empty() && app.gpu_uuid == bus))
    }

    /// VRAM `pid` holds on the GPU with `uuid` (compute and graphics).
    pub fn used_by(&self, uuid: &str, pid: u32) -> u64 {
        let compute = self
            .apps_on(uuid)
            .filter(|app| app.pid == pid)
            .filter_map(|app| app.used_mib)
            .fold(0u64, u64::saturating_add);
        let bus = self
            .gpus
            .iter()
            .find(|gpu| gpu.uuid == uuid)
            .map_or("", |gpu| gpu.pci_bus_id.as_str());
        let graphics = self
            .graphics_on(uuid, bus)
            .filter(|app| app.pid == pid)
            .filter_map(|app| app.used_mib)
            .fold(0u64, u64::saturating_add);
        compute.saturating_add(graphics)
    }

    /// VRAM the listed processes (compute and graphics) hold on `gpu`. A
    /// process whose memory the driver does not report counts as 0, so its
    /// VRAM stays unexplained.
    pub fn listed_mib(&self, gpu: &Gpu) -> u64 {
        self.apps_on(&gpu.uuid)
            .chain(self.graphics_on(&gpu.uuid, &gpu.pci_bus_id))
            .filter_map(|app| app.used_mib)
            .fold(0u64, u64::saturating_add)
    }

    /// Find a GPU by index or UUID.
    pub fn find(&self, selector: &str) -> Option<&Gpu> {
        let selector = selector.trim();
        self.gpus
            .iter()
            .find(|gpu| gpu.uuid == selector || gpu.index.to_string() == selector)
    }
}

/// How many utilisation samples to take and how far apart.
#[derive(Clone, Copy, Debug)]
pub struct DetectOptions {
    pub util_samples: u32,
    pub util_interval: Duration,
    /// Used VRAM the compute processes may leave unexplained before the
    /// graphics processes are read as well (one more, larger query).
    pub unaccounted_mib: u64,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            util_samples: 3,
            util_interval: Duration::from_millis(200),
            unaccounted_mib: 1024,
        }
    }
}

/// GPUs the kernel driver lists, without running anything. Cheap enough to
/// call on every start-up: a host without the NVIDIA module returns an empty
/// list after one failed `read_dir`.
pub fn proc_gpus(host: &Host) -> Vec<smi::ProcGpuInfo> {
    let Ok(entries) = std::fs::read_dir(host.nvidia_gpus_dir()) else {
        return Vec::new();
    };
    let mut gpus: Vec<smi::ProcGpuInfo> = entries
        .flatten()
        .map(|entry| {
            let text =
                std::fs::read_to_string(entry.path().join("information")).unwrap_or_default();
            let mut info = smi::parse_proc_information(&text);
            if info.bus_location.is_empty() {
                info.bus_location = entry.file_name().to_string_lossy().into_owned();
            }
            info
        })
        .collect();
    gpus.sort_by(|a, b| a.bus_location.cmp(&b.bus_location));
    gpus
}

/// The kernel driver version, without running anything.
pub fn proc_driver_version(host: &Host) -> Option<String> {
    std::fs::read_to_string(host.nvidia_version_file())
        .ok()
        .and_then(|text| smi::parse_proc_driver_version(&text))
}

/// Detect GPUs, their memory and utilisation, and the processes holding them.
///
/// A host without the NVIDIA kernel driver returns an empty inventory at once
/// without spawning anything.
pub fn detect(host: &Host, options: &DetectOptions) -> Inventory {
    let proc = proc_gpus(host);
    if proc.is_empty() {
        return Inventory::default();
    }
    let mut inventory = Inventory {
        driver_version: proc_driver_version(host),
        ..Inventory::default()
    };
    let rows = host
        .run_smi(&[GPU_QUERY, CSV_FORMAT])
        .map_err(|e| e.to_string())
        .and_then(|text| smi::parse_gpu_rows(&text));
    match rows {
        Ok(rows) if !rows.is_empty() => {
            if inventory.driver_version.is_none() {
                inventory.driver_version = rows.iter().find_map(|r| r.driver_version.clone());
            }
            inventory.gpus = rows
                .into_iter()
                .map(|row| Gpu {
                    vendor: Vendor::Nvidia,
                    index: row.index,
                    uuid: row.uuid,
                    name: row.name,
                    pci_bus_id: row.pci_bus_id,
                    memory_total_mib: row.memory_total_mib,
                    memory_used_mib: row.memory_used_mib,
                    memory_free_mib: row.memory_free_mib,
                    utilization_pct: row.utilization_pct,
                    utilization_samples: row.utilization_pct.into_iter().collect(),
                })
                .collect();
        }
        other => {
            inventory.smi_error = Some(match other {
                Err(error) => error,
                Ok(_) => "nvidia-smi listed no GPUs although the driver does".to_string(),
            });
            inventory.gpus = proc
                .iter()
                .enumerate()
                .map(|(order, info)| Gpu {
                    vendor: Vendor::Nvidia,
                    index: info.device_minor.unwrap_or(order as u32),
                    uuid: info.uuid.clone(),
                    name: info.model.clone(),
                    pci_bus_id: info.bus_location.clone(),
                    memory_total_mib: None,
                    memory_used_mib: None,
                    memory_free_mib: None,
                    utilization_pct: None,
                    utilization_samples: Vec::new(),
                })
                .collect();
            inventory.apps_error = Some("nvidia-smi unavailable".to_string());
            return inventory;
        }
    }
    match host.run_smi(&[APPS_QUERY, CSV_FORMAT]) {
        Ok(text) => {
            inventory.apps = smi::parse_compute_apps(&text)
                .into_iter()
                .map(|row| ComputeApp {
                    gpu_uuid: row.gpu_uuid,
                    pid: row.pid,
                    process_name: row.process_name,
                    used_mib: row.used_mib,
                })
                .collect();
        }
        Err(error) => inventory.apps_error = Some(error.to_string()),
    }
    read_graphics_if_needed(host, options, &mut inventory);
    sample_utilization(host, options, &mut inventory);
    inventory
}

/// `--query-compute-apps` does not list graphics users (Xorg, Webots'
/// OpenGL rendering). When the compute processes leave more used VRAM
/// unexplained than allowed, read the graphics-only processes too.
fn read_graphics_if_needed(host: &Host, options: &DetectOptions, inventory: &mut Inventory) {
    if inventory.apps_error.is_some() {
        return;
    }
    let unexplained = inventory.gpus.iter().any(|gpu| {
        gpu.memory_used_mib.is_some_and(|used| {
            used.saturating_sub(inventory.listed_mib(gpu)) > options.unaccounted_mib
        })
    });
    if !unexplained {
        return;
    }
    let processes = match host.run_smi(&XML_QUERY) {
        Ok(text) => smi::parse_xml_processes(&text),
        Err(error) => Err(error.to_string()),
    };
    match processes.and_then(|processes| trusted_xml(host, processes)) {
        Ok(processes) => {
            inventory.graphics_apps = processes
                .into_iter()
                // A "C+G" process is in the compute list already.
                .filter(|p| p.kind.trim() == "G")
                .map(|p| ComputeApp {
                    gpu_uuid: p.gpu,
                    pid: p.pid,
                    process_name: p.process_name,
                    used_mib: p.used_mib,
                })
                .collect();
        }
        Err(error) => inventory.graphics_error = Some(error),
    }
}

/// The XML report as given, unless a listed process could have forged it.
/// If nvidia-smi does not escape a process name, a name holding
/// `</process_name>...</process_info><process_info>...` can add whole,
/// well-formed entries that a strict parser accepts. Such a name needs a
/// `<`, and the first forging process's own pid is genuine (it comes before
/// its name), so a listed process whose command line or name holds `<` or
/// `>`, or whose command line cannot be read (it may have just exited),
/// makes the whole report untrusted.
fn trusted_xml(
    host: &Host,
    processes: Vec<smi::SmiXmlProcess>,
) -> Result<Vec<smi::SmiXmlProcess>, String> {
    let markup = |text: &str| text.contains(['<', '>']);
    for process in &processes {
        let pid = process.pid;
        let Some(cmdline) = host.cmdline(pid) else {
            return Err(format!(
                "nvidia-smi -q -x lists pid {pid} ({}), whose command line cannot be read; the report is not trusted",
                process.process_name
            ));
        };
        if markup(&process.process_name)
            || cmdline.iter().any(|arg| markup(arg))
            || host.comm(pid).is_some_and(|comm| markup(&comm))
        {
            return Err(format!(
                "pid {pid} has '<' or '>' in its name or command line, so the nvidia-smi -q -x report could be forged"
            ));
        }
    }
    Ok(processes)
}

fn sample_utilization(host: &Host, options: &DetectOptions, inventory: &mut Inventory) {
    for _ in 1..options.util_samples.max(1) {
        std::thread::sleep(options.util_interval);
        let Ok(text) = host.run_smi(&[UTIL_QUERY, CSV_FORMAT]) else {
            break;
        };
        for (uuid, util) in smi::parse_util_rows(&text) {
            if let Some(gpu) = inventory.gpus.iter_mut().find(|g| g.uuid == uuid) {
                gpu.utilization_samples.push(util);
            }
        }
    }
    for gpu in &mut inventory.gpus {
        if !gpu.utilization_samples.is_empty() {
            let sum: u64 = gpu.utilization_samples.iter().map(|&u| u as u64).sum();
            gpu.utilization_pct = Some((sum / gpu.utilization_samples.len() as u64) as u32);
        }
    }
}

/// Streaming-multiprocessor share of each process on each GPU
/// (`nvidia-smi pmon`: GPU index, pid, percent), used to discount a lease
/// holder's own load when it re-checks its GPU.
pub fn process_sm_share(host: &Host) -> Result<Vec<(u32, u32, u32)>, SmiError> {
    host.run_smi(&["pmon", "-c", "1", "-s", "u"])
        .map(|text| smi::parse_pmon(&text))
}
