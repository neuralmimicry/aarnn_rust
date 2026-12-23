// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Open-loop functional contract generation for an extract.
//!
//! A contract spec names its tasks by the input neurons to drive (by cell
//! type, side, group or sensory target type), never by dense index. The
//! generator resolves each driver against the sparse file's input neurons
//! and writes an explorer task suite (`examples/explorer/tasks/*.toml`
//! format) in which every output's window mean must stay within
//! `amount x |reference| + floor` of the intact network. Drivers that match
//! no neuron are an error unless declared optional; optional misses are
//! listed in the suite header.

use std::fmt::Write;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContractSpec {
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    pub development: Vec<u64>,
    pub locked_validation: Vec<u64>,
    pub defaults: Defaults,
    #[serde(rename = "task")]
    pub tasks: Vec<TaskSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub duration_ms: u32,
    pub stim_start_ms: u32,
    pub measure_start_ms: u32,
    pub value: f64,
    pub jitter_ms: u32,
    /// Relative tolerance against the intact reference.
    pub amount: f64,
    /// Absolute tolerance floor.
    pub floor: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub id: String,
    #[serde(default = "discrimination")]
    pub family: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub drive: Vec<Drive>,
    /// Overrides `defaults.duration_ms` (e.g. a short rest task).
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

fn discrimination() -> String {
    "discrimination".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Drive {
    #[serde(default)]
    pub cell_type: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    /// `descending` or `sensory`.
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub peripheral_target_type: Option<String>,
    #[serde(default)]
    pub body_part: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub value: Option<f64>,
    #[serde(default)]
    pub optional: bool,
}

impl Drive {
    pub fn matches(&self, n: &Value) -> bool {
        let eq = |want: &Option<String>, key: &str| {
            want.as_ref()
                .is_none_or(|w| n[key].as_str() == Some(w.as_str()))
        };
        let contains = |want: &Option<String>, key: &str| {
            want.as_ref().is_none_or(|w| {
                n[key]
                    .as_str()
                    .is_some_and(|v| v.split(',').any(|p| p.trim() == w))
            })
        };
        // An electrode input names the cell it stimulates in `stim_of`.
        let id_key = if n.get("stim_of").is_some() {
            "stim_of"
        } else {
            "id"
        };
        n["role"] == "sensory"
            && eq(&self.cell_type, "cell_type")
            && eq(&self.side, "side")
            && eq(&self.group, "group")
            && eq(&self.id, id_key)
            && contains(&self.peripheral_target_type, "peripheral_target_type")
            && contains(&self.body_part, "body_part")
    }

    pub fn label(&self) -> String {
        let mut p = Vec::new();
        for (k, v) in [
            ("cell_type", &self.cell_type),
            ("side", &self.side),
            ("group", &self.group),
            ("peripheral_target_type", &self.peripheral_target_type),
            ("body_part", &self.body_part),
            ("id", &self.id),
        ] {
            if let Some(v) = v {
                p.push(format!("{k}={v}"));
            }
        }
        p.join(",")
    }
}

impl ContractSpec {
    pub fn parse(text: &str) -> Result<ContractSpec> {
        let c: ContractSpec = toml::from_str(text)?;
        if c.schema_version != 1 {
            bail!("contract schema_version {} (expected 1)", c.schema_version);
        }
        let d = &c.defaults;
        if d.stim_start_ms >= d.duration_ms || d.measure_start_ms >= d.duration_ms {
            bail!("defaults: stimulus and measure windows must start before duration_ms");
        }
        if c.tasks.is_empty() {
            bail!("contract has no tasks");
        }
        for t in &c.tasks {
            let dur = t.duration_ms.unwrap_or(d.duration_ms);
            if d.stim_start_ms >= dur || d.measure_start_ms >= dur {
                bail!(
                    "task {}: duration_ms {dur} ends before the stimulus or measure window starts",
                    t.id
                );
            }
            for dr in &t.drive {
                if dr.label().is_empty() {
                    bail!("task {}: a drive needs at least one selector", t.id);
                }
            }
        }
        Ok(c)
    }
}

/// The resolved drivers of one task.
#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    pub task: String,
    pub drivers: Vec<(String, String, String)>,
    pub missing: Vec<String>,
}

/// Generate the explorer suite TOML. `sparse_sha256` is recorded in the
/// header so a suite names the exact extract it was resolved against.
pub fn generate(
    spec: &ContractSpec,
    doc: &Value,
    sparse_sha256: &str,
) -> Result<(String, Vec<Resolved>)> {
    let neurons = doc["neurons"].as_array().cloned().unwrap_or_default();
    let outputs: Vec<&Value> = neurons.iter().filter(|n| n["role"] == "output").collect();
    if outputs.is_empty() {
        bail!("the extract has no output neurons");
    }
    let d = &spec.defaults;
    let mut resolved = Vec::new();
    let mut body = String::new();
    for t in &spec.tasks {
        let mut r = Resolved {
            task: t.id.clone(),
            drivers: vec![],
            missing: vec![],
        };
        let dur = t.duration_ms.unwrap_or(d.duration_ms);
        let mut stim = Vec::new();
        for dr in &t.drive {
            let hits: Vec<&Value> = neurons.iter().filter(|n| dr.matches(n)).collect();
            if hits.is_empty() {
                if dr.optional {
                    r.missing.push(dr.label());
                    continue;
                }
                bail!(
                    "task {}: drive {} matches no input neuron of the extract",
                    t.id,
                    dr.label()
                );
            }
            for n in hits {
                let id = n["id"].as_str().unwrap_or_default().to_string();
                r.drivers.push((
                    id.clone(),
                    n["cell_type"].as_str().unwrap_or("-").to_string(),
                    n["side"].as_str().unwrap_or("-").to_string(),
                ));
                stim.push(format!(
                    "  {{ channel = \"{id}\", start_ms = {}, end_ms = {}, value = {}, jitter = true }},",
                    d.stim_start_ms,
                    dur,
                    dr.value.unwrap_or(d.value)
                ));
            }
        }
        let _ = write!(
            body,
            "\n[[task]]\nid = \"{}\"\nfamily = \"{}\"\nduration_ms = {}\njitter_ms = {}\nstimulus = [\n",
            t.id, t.family, dur, d.jitter_ms
        );
        for s in &stim {
            let _ = writeln!(body, "{s}");
        }
        body += "]\nmeasure = [\n";
        for (k, o) in outputs.iter().enumerate() {
            let _ = writeln!(
                body,
                "  {{ name = \"m{k:03}\", output = \"{}\", start_ms = {}, end_ms = {}, stat = \"mean\" }},",
                o["id"].as_str().unwrap_or_default(),
                d.measure_start_ms,
                dur
            );
        }
        body += "]\ncriterion = [\n";
        for k in 0..outputs.len() {
            let _ = writeln!(
                body,
                "  {{ measure = \"m{k:03}\", op = \"within-reference\", amount = {}, value = {} }},",
                d.amount, d.floor
            );
        }
        body += "]\n";
        resolved.push(r);
    }
    let mut s = String::new();
    s += "# SPDX-FileCopyrightText: masterkiga\n# SPDX-License-Identifier: MIT\n#\n# Licensed under the MIT License. See LICENSE in the project root.\n#\n";
    let _ = writeln!(
        s,
        "# GENERATED by aarnn-connectome-import suite from contract {:?}",
        spec.name
    );
    let _ = writeln!(
        s,
        "# against extract {} (sha256 {sparse_sha256}).",
        doc["dataset"]["name"].as_str().unwrap_or("?")
    );
    for line in spec.description.lines() {
        let _ = writeln!(s, "# {line}");
    }
    let _ = writeln!(
        s,
        "# Every task: each of the {} outputs' window mean within {} x |reference| + {}.",
        outputs.len(),
        d.amount,
        d.floor
    );
    s += "# Drivers (task: neuron id cell_type side):\n";
    for r in &resolved {
        let ds: Vec<String> = r
            .drivers
            .iter()
            .map(|(i, c, sd)| format!("{i} {c} {sd}"))
            .collect();
        let _ = writeln!(
            s,
            "#   {}: {}{}",
            r.task,
            if ds.is_empty() {
                "none".into()
            } else {
                ds.join("; ")
            },
            if r.missing.is_empty() {
                String::new()
            } else {
                format!(" (optional, not in the extract: {})", r.missing.join("; "))
            }
        );
    }
    let fmt = |v: &[u64]| {
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let _ = write!(
        s,
        "schema_version = 1\nname = \"{}\"\n\n[splits]\ndevelopment = [{}]\nlocked_validation = [{}]\n",
        spec.name,
        fmt(&spec.development),
        fmt(&spec.locked_validation)
    );
    s += &body;
    Ok((s, resolved))
}
