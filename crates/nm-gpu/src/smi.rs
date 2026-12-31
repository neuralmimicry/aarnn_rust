// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Parsers for `nvidia-smi --format=csv,noheader,nounits` output and the
//! `/proc/driver/nvidia` files. Pure functions over text, so they are tested
//! against output captured on the estate's hosts.

use std::collections::{BTreeMap, BTreeSet};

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

/// The text of a leaf element. An element inside it (markup smuggled in
/// through a process name) is an error, not text.
fn xml_leaf(node: roxmltree::Node<'_, '_>) -> Result<String, String> {
    if let Some(child) = node.children().find(|c| c.is_element()) {
        return Err(format!(
            "<{}> contains an element <{}>",
            node.tag_name().name(),
            child.tag_name().name()
        ));
    }
    Ok(node
        .children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect::<String>()
        .trim()
        .to_string())
}

/// The element children of `node`, each name at most once: a repeated
/// field (a second `<used_memory>` smuggled in through a process name) is
/// an error.
fn xml_fields<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
) -> Result<BTreeMap<&'a str, roxmltree::Node<'a, 'input>>, String> {
    let mut fields = BTreeMap::new();
    for child in node.children().filter(|c| c.is_element()) {
        let name = child.tag_name().name();
        if fields.insert(name, child).is_some() {
            return Err(format!("<{}> repeats <{name}>", node.tag_name().name()));
        }
    }
    Ok(fields)
}

/// Every process of every GPU in an `nvidia-smi -q -x` report, parsed as
/// strict XML. Output that is not well-formed (an unescaped `<` or `&` in a
/// process name, a truncated report), a field repeated within a GPU or a
/// process, an element inside a field, or a GPU or process listed twice is
/// an error, so the caller keeps the GPU blocked. Processes whose pid
/// cannot be read are kept with pid 0 (they cannot be matched).
pub fn parse_xml_processes(text: &str) -> Result<Vec<SmiXmlProcess>, String> {
    let options = roxmltree::ParsingOptions {
        // The report starts with `<!DOCTYPE nvidia_smi_log SYSTEM ...>`;
        // external entities are never resolved.
        allow_dtd: true,
        nodes_limit: 1_000_000,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(text, options)
        .map_err(|error| format!("nvidia-smi -q -x is not well-formed XML: {error}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "nvidia_smi_log" {
        return Err(format!(
            "nvidia-smi -q -x: unexpected root <{}>",
            root.tag_name().name()
        ));
    }
    let malformed = |error: String| format!("nvidia-smi -q -x: {error}");
    let mut processes = Vec::new();
    let mut gpus_seen = BTreeSet::new();
    for gpu_node in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "gpu")
    {
        let fields = xml_fields(gpu_node).map_err(malformed)?;
        let bus = gpu_node.attribute("id").unwrap_or("").to_string();
        let uuid = match fields.get("uuid") {
            Some(node) => xml_leaf(*node).map_err(malformed)?,
            None => String::new(),
        };
        let gpu = if uuid.is_empty() { bus } else { uuid };
        if !gpus_seen.insert(gpu.clone()) {
            return Err(malformed(format!("GPU {gpu} is listed twice")));
        }
        let Some(list) = fields.get("processes") else {
            continue;
        };
        let mut pids_seen = BTreeSet::new();
        for info in list.children().filter(|n| n.is_element()) {
            if info.tag_name().name() != "process_info" {
                return Err(malformed(format!(
                    "unexpected <{}> in <processes>",
                    info.tag_name().name()
                )));
            }
            let fields = xml_fields(info).map_err(malformed)?;
            let field = |tag: &str| -> Result<String, String> {
                fields
                    .get(tag)
                    .map_or(Ok(String::new()), |node| xml_leaf(*node))
                    .map_err(malformed)
            };
            let pid = field("pid")?.parse::<u32>().unwrap_or(0);
            // MIG instances may list one pid more than once; "N/A" (no MIG)
            // is the same as no instance.
            let instance_id =
                |tag: &str| field(tag).map(|id| if id == "N/A" { String::new() } else { id });
            let instance = (
                instance_id("gpu_instance_id")?,
                instance_id("compute_instance_id")?,
            );
            if pid != 0 && !pids_seen.insert((pid, instance)) {
                return Err(malformed(format!("pid {pid} is listed twice on GPU {gpu}")));
            }
            let used_mib = field("used_memory")?
                .trim_end_matches("MiB")
                .trim()
                .parse::<u64>()
                .ok();
            processes.push(SmiXmlProcess {
                gpu: gpu.clone(),
                pid,
                kind: field("type")?,
                process_name: field("process_name")?,
                used_mib,
            });
        }
    }
    Ok(processes)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured on gpu-a (16 Dec 2026) with the field order of GPU_QUERY.
    const GPU_A_GPU: &str = "0, GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 00000000:81:00.0, 12288, 9168, 2742, 90, 610.43.02, NVIDIA GeForce RTX 3060\n";
    const GPU_A_APPS: &str = "GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3349448, 5452, /opt/llama.cpp/build-gpu-a/bin/llama-server\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 621043, 136, /usr/bin/aarnn_rust\nGPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e, 3155429, 3354, /opt/llama.cpp/build-gpu-a/bin/llama-server\n";
    const GPU_A_INFO: &str = "Model: \t\t NVIDIA GeForce RTX 3060\nIRQ:   \t\t 66\nGPU UUID: \t GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e\nVideo BIOS: \t 94.06.14.00.a1\nBus Type: \t PCIe\nDMA Size: \t 47 bits\nDMA Mask: \t 0x7fffffffffff\nBus Location: \t 0000:81:00.0\nDevice Minor: \t 0\nGPU Firmware: \t 610.43.02\nGPU Excluded:\t No\n";

    #[test]
    fn parses_a_real_gpu_row() {
        let rows = parse_gpu_rows(GPU_A_GPU).unwrap();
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
        let apps = parse_compute_apps(GPU_A_APPS);
        assert_eq!(apps.len(), 3);
        assert_eq!(apps[0].pid, 3349448);
        assert_eq!(apps[0].used_mib, Some(5452));
        assert_eq!(
            apps[0].process_name,
            "/opt/llama.cpp/build-gpu-a/bin/llama-server"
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
        let info = parse_proc_information(GPU_A_INFO);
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
				<process_name>/opt/llama.cpp/build-gpu-a/bin/llama-server</process_name>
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
        let processes = parse_xml_processes(XML).unwrap();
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
        assert!(parse_xml_processes("garbage").is_err());
    }

    /// The report with Webots' entry renamed to `name`, unescaped, as an
    /// nvidia-smi that does not escape process names would print it.
    fn with_raw_name(name: &str) -> String {
        XML.replace("/usr/local/webots/bin/webots-bin &amp; co", name)
    }

    // Round 3, item 1: a process name must not be able to add or change
    // entries.
    #[test]
    fn process_names_cannot_inject_xml() {
        // A second <used_memory> (and <process_name>) smuggled into one entry.
        let repeated =
            with_raw_name("x</process_name><used_memory>9000 MiB</used_memory><process_name>y");
        let error = parse_xml_processes(&repeated).unwrap_err();
        assert!(error.contains("repeats <"), "{error}");
        // A bare '<' or '&' is not well-formed.
        for name in ["a<b", "webots & co", "x</process_name>"] {
            let error = parse_xml_processes(&with_raw_name(name)).unwrap_err();
            assert!(error.contains("not well-formed"), "{name}: {error}");
        }
        // Markup inside a field is not text.
        let error = parse_xml_processes(&with_raw_name("a<b/>c")).unwrap_err();
        assert!(error.contains("contains an element"), "{error}");
        // A second entry for the same pid, or a second block for a GPU.
        let twice = with_raw_name(
            "a</process_name><used_memory>1 MiB</used_memory></process_info><process_info><pid>5555</pid><type>G</type><process_name>b",
        );
        let error = parse_xml_processes(&twice).unwrap_err();
        assert!(error.contains("pid 5555 is listed twice"), "{error}");
        let gpu_twice = with_raw_name(
            "a</process_name><used_memory>1 MiB</used_memory></process_info></processes></gpu><gpu id=\"00000000:81:00.0\"><uuid>GPU-e9d13e35-d0a9-4972-9ced-16bc6ae33f4e</uuid><processes><process_info><pid>7</pid><type>G</type><process_name>b",
        );
        let error = parse_xml_processes(&gpu_twice).unwrap_err();
        assert!(error.contains("listed twice"), "{error}");
        // Truncated output.
        assert!(parse_xml_processes(&XML[..XML.len() / 2]).is_err());
        // A name that closes its entry and opens whole new ones is
        // well-formed: the parser cannot see it, `detect` rejects the report
        // because the forging process's command line holds '<' (tested
        // there and in the CLI tests).
        let forged = with_raw_name(
            "a</process_name><used_memory>1 MiB</used_memory></process_info><process_info><pid>7</pid><type>G</type><process_name>fake</process_name><used_memory>9000 MiB</used_memory></process_info><process_info><pid>8</pid><type>G</type><process_name>b",
        );
        assert_eq!(parse_xml_processes(&forged).unwrap().len(), 6);
    }
}
