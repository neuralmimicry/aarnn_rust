// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Parsers for `nvidia-smi --format=csv,noheader,nounits` output and the
//! `/proc/driver/nvidia` files. Pure functions over text, so they are tested
//! against output captured on the estate's hosts.

/// `--query-gpu` fields, in the order [`parse_gpu_rows`] expects. The name is
/// last so a comma inside it cannot shift the numeric columns.
pub const GPU_QUERY: &str = "--query-gpu=index,uuid,pci.bus_id,memory.total,memory.used,memory.free,utilization.gpu,driver_version,name";
/// `--query-compute-apps` fields, in the order [`parse_compute_apps`] expects.
/// The process name is last for the same reason.
pub const APPS_QUERY: &str = "--query-compute-apps=gpu_uuid,pid,used_memory,process_name";
/// Utilisation-only query used for the extra utilisation samples.
pub const UTIL_QUERY: &str = "--query-gpu=uuid,utilization.gpu";
/// The output format every query uses.
pub const CSV_FORMAT: &str = "--format=csv,noheader,nounits";

/// One `--query-gpu` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmiGpuRow {
    pub index: u32,
    pub uuid: String,
    pub pci_bus_id: String,
    pub memory_total_mib: Option<u64>,
    pub memory_used_mib: Option<u64>,
    pub memory_free_mib: Option<u64>,
    pub utilization_pct: Option<u32>,
    pub driver_version: Option<String>,
    pub name: String,
}

/// One `--query-compute-apps` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmiAppRow {
    pub gpu_uuid: String,
    pub pid: u32,
    pub used_mib: Option<u64>,
    pub process_name: String,
}

/// One GPU as `/proc/driver/nvidia/gpus/<bus>/information` describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcGpuInfo {
    pub model: String,
    pub uuid: String,
    pub bus_location: String,
    pub device_minor: Option<u32>,
}

/// `nvidia-smi` prints "[N/A]", "[Not Supported]" and similar for values it
/// cannot report.
fn value(field: &str) -> Option<&str> {
    let field = field.trim();
    if field.is_empty()
        || field.starts_with('[')
        || field.eq_ignore_ascii_case("n/a")
        || field.eq_ignore_ascii_case("not supported")
    {
        None
    } else {
        Some(field)
    }
}

fn number<T: std::str::FromStr>(field: &str) -> Option<T> {
    value(field).and_then(|v| {
        // Without `nounits` the value carries a unit ("12288 MiB", "90 %").
        let digits = v.split_whitespace().next().unwrap_or(v);
        digits.parse::<T>().ok()
    })
}

/// Parse the output of `nvidia-smi` [`GPU_QUERY`] [`CSV_FORMAT`].
pub fn parse_gpu_rows(text: &str) -> Result<Vec<SmiGpuRow>, String> {
    let mut rows = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.splitn(9, ',').collect();
        if fields.len() != 9 {
            return Err(format!("unexpected nvidia-smi GPU row: {line:?}"));
        }
        let Some(index) = number::<u32>(fields[0]) else {
            return Err(format!("unexpected nvidia-smi GPU index in row: {line:?}"));
        };
        let uuid = fields[1].trim().to_string();
        if uuid.is_empty() {
            return Err(format!("nvidia-smi GPU row without a UUID: {line:?}"));
        }
        rows.push(SmiGpuRow {
            index,
            uuid,
            pci_bus_id: fields[2].trim().to_string(),
            memory_total_mib: number(fields[3]),
            memory_used_mib: number(fields[4]),
            memory_free_mib: number(fields[5]),
            utilization_pct: number(fields[6]),
            driver_version: value(fields[7]).map(str::to_string),
            name: fields[8].trim().to_string(),
        });
    }
    Ok(rows)
}

/// Parse the output of `nvidia-smi` [`APPS_QUERY`] [`CSV_FORMAT`]. Lines that
/// carry no process (some driver versions print a "No running processes
/// found" banner) are skipped.
pub fn parse_compute_apps(text: &str) -> Vec<SmiAppRow> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let fields: Vec<&str> = line.splitn(4, ',').collect();
            if fields.len() != 4 {
                return None;
            }
            // A pid nvidia-smi cannot report ([N/A]) is kept as 0, so the
            // policy treats the process as unidentifiable instead of
            // never seeing it.
            let pid = number::<u32>(fields[1]).unwrap_or(0);
            Some(SmiAppRow {
                gpu_uuid: fields[0].trim().to_string(),
                pid,
                used_mib: number(fields[2]),
                process_name: fields[3].trim().to_string(),
            })
        })
        .collect()
}

/// Parse the output of `nvidia-smi` [`UTIL_QUERY`] [`CSV_FORMAT`] into
/// `(uuid, utilisation)` pairs.
pub fn parse_util_rows(text: &str) -> Vec<(String, u32)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let (uuid, util) = line.split_once(',')?;
            Some((uuid.trim().to_string(), number::<u32>(util)?))
        })
        .collect()
}

/// Parse `nvidia-smi pmon -c 1 -s u` into `(pid, sm %)` pairs.
pub fn parse_pmon(text: &str) -> Vec<(u32, u32, u32)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // gpu pid type sm mem ... command
            if cols.len() < 4 {
                return None;
            }
            let gpu = cols[0].parse::<u32>().ok()?;
            let pid = cols[1].parse::<u32>().ok()?;
            let sm = cols[3].parse::<u32>().ok().unwrap_or(0);
            Some((gpu, pid, sm))
        })
        .collect()
}

/// Parse one `/proc/driver/nvidia/gpus/<bus>/information` file.
pub fn parse_proc_information(text: &str) -> ProcGpuInfo {
    let mut info = ProcGpuInfo::default();
    for line in text.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let val = val.trim();
        match key.trim() {
            "Model" => info.model = val.to_string(),
            "GPU UUID" => info.uuid = val.to_string(),
            "Bus Location" => info.bus_location = val.to_string(),
            "Device Minor" => info.device_minor = val.parse().ok(),
            _ => {}
        }
    }
    info
}

/// The kernel module version from `/proc/driver/nvidia/version`
/// ("NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.99.02 ...").
pub fn parse_proc_driver_version(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.starts_with("NVRM version"))?;
    line.split_whitespace()
        .find(|token| {
            let parts: Vec<&str> = token.split('.').collect();
            parts.len() >= 2
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_string)
}

/// `nvidia-smi -q -x`: the full XML report, the one query that lists
/// graphics processes (Xorg, OpenGL renderers such as Webots) with their
/// memory. (`-d PIDS` does not combine with `-x`.)
pub const XML_QUERY: [&str; 2] = ["-q", "-x"];

/// One process from the XML report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmiXmlProcess {
    /// The GPU's UUID (`<uuid>`), or its bus id (`<gpu id="...">`) when the
    /// report has no UUID.
    pub gpu: String,
    pub pid: u32,
    /// `C`, `G` or `C+G`.
    pub kind: String,
    pub process_name: String,
    /// `None` when the driver reports `N/A`.
    pub used_mib: Option<u64>,
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The text of the first `<tag>...</tag>` in `block`.
fn xml_tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim())
}

/// Every process of every GPU in an `nvidia-smi -q -x` report. Processes
/// whose pid cannot be read are kept with pid 0 (they cannot be matched).
pub fn parse_xml_processes(text: &str) -> Vec<SmiXmlProcess> {
    let mut processes = Vec::new();
    for gpu_block in text.split("<gpu id=\"").skip(1) {
        let bus = gpu_block.split('"').next().unwrap_or("").to_string();
        let gpu = xml_tag(gpu_block, "uuid")
            .map(xml_unescape)
            .filter(|uuid| !uuid.is_empty())
            .unwrap_or(bus);
        let Some(list) = xml_tag(gpu_block, "processes") else {
            continue;
        };
        for info in list.split("<process_info>").skip(1) {
            let info = info.split("</process_info>").next().unwrap_or("");
            let used_mib = xml_tag(info, "used_memory")
                .and_then(|v| v.trim_end_matches("MiB").trim().parse::<u64>().ok());
            processes.push(SmiXmlProcess {
                gpu: gpu.clone(),
                pid: xml_tag(info, "pid")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                kind: xml_tag(info, "type").unwrap_or("").to_string(),
                process_name: xml_tag(info, "process_name")
                    .map(xml_unescape)
                    .unwrap_or_default(),
                used_mib,
            });
        }
    }
    processes
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured on sm00 (16 Dec 2026) with the field order of GPU_QUERY.
    const SM00_GPU: &str = "0, GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 00000000:81:00.0, 12288, 9168, 2742, 90, 610.43.02, NVIDIA GeForce RTX 3060\n";
    const SM00_APPS: &str = "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3349448, 5452, /opt/llama.cpp/build-sm00/bin/llama-server\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 621043, 136, /usr/bin/aarnn_rust\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3155429, 3354, /opt/llama.cpp/build-sm00/bin/llama-server\n";
    const SM00_INFO: &str = "Model: \t\t NVIDIA GeForce RTX 3060\nIRQ:   \t\t 66\nGPU UUID: \t GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e\nVideo BIOS: \t 94.06.14.00.a1\nBus Type: \t PCIe\nDMA Size: \t 47 bits\nDMA Mask: \t 0x7fffffffffff\nBus Location: \t 0000:81:00.0\nDevice Minor: \t 0\nGPU Firmware: \t 610.43.02\nGPU Excluded:\t No\n";

    #[test]
    fn parses_a_real_gpu_row() {
        let rows = parse_gpu_rows(SM00_GPU).unwrap();
        assert_eq!(
            rows,
            vec![SmiGpuRow {
                index: 0,
                uuid: "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e".into(),
                pci_bus_id: "00000000:81:00.0".into(),
                memory_total_mib: Some(12288),
                memory_used_mib: Some(9168),
                memory_free_mib: Some(2742),
                utilization_pct: Some(90),
                driver_version: Some("610.43.02".into()),
                name: "NVIDIA GeForce RTX 3060".into(),
            }]
        );
    }

    #[test]
    fn unavailable_values_are_none_and_a_comma_in_the_name_is_kept() {
        let rows = parse_gpu_rows(
            "1, GPU-x, 00000000:02:00.0, [N/A], [N/A], [N/A], [Not Supported], 595.112.07, Odd, Name\n",
        )
        .unwrap();
        assert_eq!(rows[0].memory_free_mib, None);
        assert_eq!(rows[0].utilization_pct, None);
        assert_eq!(rows[0].name, "Odd, Name");
    }

    #[test]
    fn units_are_tolerated() {
        let rows =
            parse_gpu_rows("0, GPU-y, 0:1:0.0, 8192 MiB, 100 MiB, 8092 MiB, 7 %, 1.0, RTX\n")
                .unwrap();
        assert_eq!(rows[0].memory_total_mib, Some(8192));
        assert_eq!(rows[0].utilization_pct, Some(7));
    }

    #[test]
    fn a_malformed_gpu_row_is_an_error() {
        assert!(
            parse_gpu_rows("Failed to initialize NVML: Driver/library version mismatch").is_err()
        );
    }

    #[test]
    fn parses_real_compute_apps() {
        let apps = parse_compute_apps(SM00_APPS);
        assert_eq!(apps.len(), 3);
        assert_eq!(apps[0].pid, 3349448);
        assert_eq!(apps[0].used_mib, Some(5452));
        assert_eq!(
            apps[0].process_name,
            "/opt/llama.cpp/build-sm00/bin/llama-server"
        );
        assert_eq!(apps[1].process_name, "/usr/bin/aarnn_rust");
        assert!(parse_compute_apps("").is_empty());
        assert!(parse_compute_apps("No running processes found\n").is_empty());
    }

    #[test]
    fn parses_util_rows_and_pmon() {
        assert_eq!(
            parse_util_rows("GPU-a, 12\nGPU-b, [N/A]\n"),
            vec![("GPU-a".to_string(), 12)]
        );
        let pmon = "# gpu         pid   type     sm    mem    enc    dec    jpg    ofa    command\n# Idx           #    C/G      %      %      %      %      %      %    name\n    0     3349448     C     45     20      -      -      -      -    llama-server\n    0     621043     C      -      -      -      -      -      -    aarnn_rust\n";
        assert_eq!(parse_pmon(pmon), vec![(0, 3349448, 45), (0, 621043, 0)]);
    }

    #[test]
    fn parses_real_proc_files() {
        let info = parse_proc_information(SM00_INFO);
        assert_eq!(info.model, "NVIDIA GeForce RTX 3060");
        assert_eq!(info.uuid, "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e");
        assert_eq!(info.bus_location, "0000:81:00.0");
        assert_eq!(info.device_minor, Some(0));
        let version = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.99.02  Release Build  (dvs-builder@U22-I3-AF05-06-2)  Wed Aug 26 05:20:50 UTC 2026\nGCC version:  gcc version 15.2.0 (Ubuntu 15.2.0-16ubuntu1)\n";
        assert_eq!(
            parse_proc_driver_version(version).as_deref(),
            Some("595.99.02")
        );
        assert_eq!(parse_proc_driver_version("nothing"), None);
    }

    // Shape of `nvidia-smi -q -x` (nvsmi_device_v12): one Xorg and one
    // Webots renderer (graphics), one llama-server (compute), one graphics
    // process whose memory the driver does not report.
    pub(crate) const XML: &str = r#"<?xml version="1.0" ?>
<!DOCTYPE nvidia_smi_log SYSTEM "nvsmi_device_v12.dtd">
<nvidia_smi_log>
	<driver_version>610.43.02</driver_version>
	<attached_gpus>1</attached_gpus>
	<gpu id="00000000:81:00.0">
		<product_name>NVIDIA GeForce RTX 3060</product_name>
		<uuid>GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e</uuid>
		<fb_memory_usage>
			<total>12288 MiB</total>
			<used>10668 MiB</used>
		</fb_memory_usage>
		<processes>
			<process_info>
				<gpu_instance_id>N/A</gpu_instance_id>
				<compute_instance_id>N/A</compute_instance_id>
				<pid>2215</pid>
				<type>G</type>
				<process_name>/usr/lib/xorg/Xorg</process_name>
				<used_memory>4 MiB</used_memory>
			</process_info>
			<process_info>
				<gpu_instance_id>N/A</gpu_instance_id>
				<compute_instance_id>N/A</compute_instance_id>
				<pid>5555</pid>
				<type>G</type>
				<process_name>/usr/local/webots/bin/webots-bin &amp; co</process_name>
				<used_memory>1500 MiB</used_memory>
			</process_info>
			<process_info>
				<gpu_instance_id>N/A</gpu_instance_id>
				<compute_instance_id>N/A</compute_instance_id>
				<pid>3349448</pid>
				<type>C</type>
				<process_name>/opt/llama.cpp/build-sm00/bin/llama-server</process_name>
				<used_memory>5452 MiB</used_memory>
			</process_info>
			<process_info>
				<pid>6666</pid>
				<type>G</type>
				<process_name>gnome-shell</process_name>
				<used_memory>N/A</used_memory>
			</process_info>
		</processes>
	</gpu>
</nvidia_smi_log>
"#;

    #[test]
    fn xml_processes_include_graphics_users() {
        let processes = parse_xml_processes(XML);
        assert_eq!(processes.len(), 4);
        assert_eq!(processes[0].gpu, "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e");
        assert_eq!((processes[0].pid, processes[0].kind.as_str()), (2215, "G"));
        assert_eq!(
            processes[1].process_name,
            "/usr/local/webots/bin/webots-bin & co"
        );
        assert_eq!(processes[1].used_mib, Some(1500));
        assert_eq!(processes[2].kind, "C");
        assert_eq!(processes[3].used_mib, None);
        assert!(parse_xml_processes("garbage").is_empty());
    }
}
