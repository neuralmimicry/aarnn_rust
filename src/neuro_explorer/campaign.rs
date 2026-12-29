// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Simulation campaigns (h): the single-neuron form with list values run
//! as a background job, either as a grid (every combination) or coupled
//! (lists of one length zipped: the i-th values together), with progress,
//! cancel and a campaign-level summary: one row of features per
//! coordinate and series of a chosen feature against a scanned parameter.
//!
//! Coordinates run in parallel on the explorer's own pool; each keeps only
//! its feature row, so memory does not grow with traces. Any coordinate can
//! be reopened in the single-neuron view by loading its values.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Task;
use super::form::{self, FieldKind, FormBlock, FormField, FormSchema, choice};
use super::single_neuron::{self as sn, CellSpec, SimResult};

/// Largest campaign a desktop job runs.
pub const MAX_COORDINATES: usize = 4096;

/// How list values combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    /// Every combination of the lists.
    #[default]
    Grid,
    /// Lists of one length, zipped.
    Coupled,
}

impl ScanMode {
    pub fn from_name(s: &str) -> Option<ScanMode> {
        match s {
            "grid" => Some(ScanMode::Grid),
            "coupled" => Some(ScanMode::Coupled),
            _ => None,
        }
    }
}

/// A scanned parameter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Axis {
    pub block: String,
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    pub values: Vec<f64>,
}

impl Axis {
    pub fn label(&self) -> String {
        match &self.unit {
            Some(u) => format!("{} ({u})", self.title),
            None => self.title.clone(),
        }
    }
}

/// Features summarised per coordinate.
pub const METRICS: [(&str, &str); 10] = [
    ("mean_frequency_hz", "Mean firing rate (Hz)"),
    ("spike_count", "Spikes"),
    ("first_spike_latency_ms", "First-spike latency (ms)"),
    ("isi_cv", "ISI CV"),
    ("voltage_base_mv", "Baseline voltage (mV)"),
    ("steady_state_mv", "Steady-state voltage (mV)"),
    ("voltage_deflection_mv", "Voltage deflection (mV)"),
    ("input_resistance_mohm", "Input resistance (MΩ)"),
    ("ap_peak_soma_mv", "Somatic AP peak (mV)"),
    ("rheobase_na", "Threshold current (nA)"),
];

/// The campaign form: the single-neuron form plus how its lists combine
/// and which feature the summary plots. The same schema drives both GUIs
/// and the assistants' propose-with-diff hook.
pub fn campaign_form() -> FormSchema {
    let mut s = form::single_neuron_form();
    s.id = "campaign".into();
    s.title = "Simulation campaign".into();
    let mut name = FormField {
        key: "name".into(),
        title: "Campaign name".into(),
        kind: FieldKind::Text,
        unit: None,
        default: json!("campaign"),
        min: None,
        max: None,
        options: Vec::new(),
        scannable: false,
        description: String::new(),
    };
    name.description = "Shown on the summary and in exports".into();
    s.blocks.insert(
        0,
        FormBlock {
            key: "campaign".into(),
            title: "Campaign".into(),
            group: "Campaign".into(),
            group_order: 0,
            ui_element: "block_single".into(),
            description: "Lists in any numeric field become scan axes: a grid runs every combination, coupled runs the i-th values together".into(),
            fields: vec![
                name,
                choice(
                    "mode",
                    "Combine lists",
                    "grid",
                    &[("grid", "Grid (every combination)"), ("coupled", "Coupled (zip lists of one length)")],
                ),
                choice("metric", "Summary feature", "mean_frequency_hz", &METRICS),
            ],
            variants: Vec::new(),
        },
    );
    s
}

/// The scan axes of campaign values (list-valued scannable fields).
pub fn axes(schema: &FormSchema, values: &Value) -> Vec<Axis> {
    form::active_fields(schema, values)
        .into_iter()
        .filter(|(_, f)| f.scannable)
        .filter_map(|(b, f)| {
            let Value::Array(a) = &values[&b.key][&f.key] else {
                return None;
            };
            Some(Axis {
                block: b.key.clone(),
                key: f.key.clone(),
                title: f.title.clone(),
                unit: f.unit.clone(),
                values: a.iter().filter_map(Value::as_f64).collect(),
            })
        })
        .collect()
}

/// One coordinate: label, values and its position on each axis.
#[derive(Clone, Debug, PartialEq)]
pub struct Coordinate {
    pub label: String,
    pub values: Value,
    pub at: Vec<f64>,
}

/// Expand campaign values into coordinates.
pub fn expand(
    schema: &FormSchema,
    values: &Value,
    mode: ScanMode,
    limit: usize,
) -> Result<(Vec<Axis>, Vec<Coordinate>), String> {
    form::validate(schema, values)?;
    let axes = axes(schema, values);
    for a in &axes {
        if a.values.is_empty() {
            return Err(format!("{}: empty list", a.title));
        }
    }
    let count = match mode {
        ScanMode::Grid => axes
            .iter()
            .fold(1usize, |n, a| n.saturating_mul(a.values.len())),
        ScanMode::Coupled => {
            let n = axes
                .iter()
                .map(|a| a.values.len())
                .filter(|n| *n > 1)
                .max()
                .unwrap_or(1);
            if let Some(bad) = axes
                .iter()
                .find(|a| a.values.len() != 1 && a.values.len() != n)
            {
                return Err(format!(
                    "coupled scan: {} has {} values, other lists have {n}",
                    bad.title,
                    bad.values.len()
                ));
            }
            n
        }
    };
    if count > limit {
        return Err(format!("{count} coordinates (at most {limit})"));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut v = values.clone();
        let mut at = Vec::with_capacity(axes.len());
        let mut parts = Vec::with_capacity(axes.len());
        // Grid: mixed radix, last axis fastest.
        let mut rest = i;
        let mut idx = vec![0usize; axes.len()];
        if mode == ScanMode::Grid {
            for (k, a) in axes.iter().enumerate().rev() {
                idx[k] = rest % a.values.len();
                rest /= a.values.len();
            }
        }
        for (k, a) in axes.iter().enumerate() {
            let j = match mode {
                ScanMode::Grid => idx[k],
                ScanMode::Coupled => i.min(a.values.len() - 1),
            };
            let x = a.values[j];
            v[&a.block][&a.key] = json!(x);
            at.push(x);
            parts.push(format!("{}={}", a.key, x));
        }
        out.push(Coordinate {
            label: if parts.is_empty() {
                "single run".into()
            } else {
                parts.join(", ")
            },
            values: v,
            at,
        });
    }
    Ok((axes, out))
}

/// One coordinate's result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub index: usize,
    pub label: String,
    pub at: Vec<f64>,
    pub metrics: BTreeMap<String, f64>,
    pub sweeps: usize,
    pub error: Option<String>,
}

/// A campaign's results.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CampaignResult {
    pub name: String,
    pub mode: ScanMode,
    pub axes: Vec<Axis>,
    pub rows: Vec<Row>,
    pub metric: String,
    pub cancelled: bool,
    pub wall_ms: f64,
    pub cell: String,
}

/// Feature row of a run: the sweep with the largest stimulus (the only
/// sweep for single-sweep protocols), plus the threshold current.
pub fn metrics_of(r: &SimResult) -> BTreeMap<String, f64> {
    let mut m = BTreeMap::new();
    let sweep = r.sweeps.iter().max_by(|a, b| {
        let x = a.amplitude_na.unwrap_or(0.0).abs();
        let y = b.amplitude_na.unwrap_or(0.0).abs();
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });
    if let Some(s) = sweep {
        let f = &s.features;
        m.insert("spike_count".into(), f.spike_count as f64);
        m.insert(
            "mean_frequency_hz".into(),
            f.mean_frequency_hz.unwrap_or(0.0),
        );
        let opt = |m: &mut BTreeMap<String, f64>, k: &str, v: Option<f64>| {
            if let Some(v) = v.filter(|v| v.is_finite()) {
                m.insert(k.into(), v);
            }
        };
        opt(&mut m, "first_spike_latency_ms", f.first_spike_latency_ms);
        opt(&mut m, "isi_cv", f.isi_cv);
        opt(&mut m, "input_resistance_mohm", f.input_resistance_mohm);
        opt(&mut m, "ap_peak_soma_mv", f.ap_peak_soma_mv);
        m.insert("voltage_base_mv".into(), f.voltage_base_mv);
        m.insert("steady_state_mv".into(), f.steady_state_mv);
        m.insert("voltage_deflection_mv".into(), f.voltage_deflection_mv);
    }
    if let Some(r) = r.rheobase_na {
        m.insert("rheobase_na".into(), r);
    }
    m
}

/// Run a campaign on `cell`. `budget_cap` bounds each run's compute
/// (compartment-steps). Progress counts finished coordinates; cancelling
/// stops at the next checkpoint and keeps the rows finished so far.
pub fn run(
    name: &str,
    cell: &CellSpec,
    axes: Vec<Axis>,
    coords: Vec<Coordinate>,
    mode: ScanMode,
    metric: &str,
    budget_cap: Option<f64>,
    task: &Task,
) -> CampaignResult {
    let started = Instant::now();
    let total = coords.len() as u64;
    let done = AtomicU64::new(0);
    task.report("campaign", 0, total, "");
    let one = |(index, c): (usize, &Coordinate)| -> Row {
        let mut row = Row {
            index,
            label: c.label.clone(),
            at: c.at.clone(),
            metrics: BTreeMap::new(),
            sweeps: 0,
            error: None,
        };
        if task.cancelled() {
            row.error = Some("cancelled".into());
            return row;
        }
        match form::sim_request(&c.values) {
            Ok(mut req) => {
                if let Some(cap) = budget_cap {
                    req.budget = Some(req.budget.unwrap_or(cap).min(cap));
                }
                let cancel: &AtomicBool = &task.cancel;
                match sn::simulate(cell, &req, cancel) {
                    Some(r) => {
                        row.sweeps = r.sweeps.len();
                        row.metrics = metrics_of(&r);
                    }
                    None => row.error = Some("cancelled".into()),
                }
            }
            Err(e) => row.error = Some(e),
        }
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        task.report("campaign", n, total, row.label.clone());
        row
    };
    #[cfg(feature = "parallel")]
    let rows: Vec<Row> = {
        use rayon::prelude::*;
        super::run_isolated(|| coords.par_iter().enumerate().map(one).collect())
    };
    #[cfg(not(feature = "parallel"))]
    let rows: Vec<Row> = coords.iter().enumerate().map(one).collect();
    let cancelled = task.cancelled();
    CampaignResult {
        name: name.to_string(),
        mode,
        axes,
        rows,
        metric: metric.to_string(),
        cancelled,
        wall_ms: started.elapsed().as_secs_f64() * 1e3,
        cell: cell.name.clone(),
    }
}

/// A plotted series: label and (x, y) points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    pub label: String,
    pub points: Vec<[f64; 2]>,
}

/// Summary series: `metric` against axis `x`, one series per value of axis
/// `by` (grid) or a single series (coupled, or one axis). Rows without the
/// metric are left out.
pub fn summary(r: &CampaignResult, metric: &str, x: usize, by: Option<usize>) -> Vec<Series> {
    let mut groups: BTreeMap<String, (f64, Vec<[f64; 2]>)> = BTreeMap::new();
    for row in &r.rows {
        let (Some(&xv), Some(&y)) = (row.at.get(x), row.metrics.get(metric)) else {
            continue;
        };
        let (key, order) = match by.and_then(|b| row.at.get(b).map(|v| (b, *v))) {
            Some((b, v)) if b != x => (
                format!(
                    "{} = {}",
                    r.axes.get(b).map(|a| a.title.as_str()).unwrap_or("?"),
                    v
                ),
                v,
            ),
            _ => (metric.to_string(), 0.0),
        };
        groups
            .entry(key)
            .or_insert_with(|| (order, Vec::new()))
            .1
            .push([xv, y]);
    }
    let mut out: Vec<(f64, Series)> = groups
        .into_iter()
        .map(|(label, (order, mut points))| {
            points.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
            (order, Series { label, points })
        })
        .collect();
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    out.into_iter().map(|(_, s)| s).collect()
}

/// CSV of a campaign: one line per coordinate, axes then metrics.
pub fn csv(r: &CampaignResult) -> String {
    let mut out = String::from("index,label");
    for a in &r.axes {
        out.push(',');
        out.push_str(&a.key);
    }
    for (k, _) in METRICS {
        out.push(',');
        out.push_str(k);
    }
    out.push_str(",error\n");
    for row in &r.rows {
        out.push_str(&format!(
            "{},\"{}\"",
            row.index,
            row.label.replace('"', "'")
        ));
        for v in &row.at {
            out.push_str(&format!(",{v}"));
        }
        for (k, _) in METRICS {
            out.push(',');
            if let Some(v) = row.metrics.get(k) {
                out.push_str(&format!("{v}"));
            }
        }
        out.push(',');
        if let Some(e) = &row.error {
            out.push_str(&e.replace(',', ";"));
        }
        out.push('\n');
    }
    out
}
