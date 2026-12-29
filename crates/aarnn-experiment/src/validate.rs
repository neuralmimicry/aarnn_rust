// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Validation with structured, typed issues.
//!
//! Three layers, each cheap and side-effect free:
//! 1. the JSON Schema (ranges, lengths, types, unknown fields);
//! 2. spec semantics (references between blocks, time windows, scan
//!    expansion, analysis inputs, embodiment rules);
//! 3. the target network and executor (depth policy, set resolution,
//!    targets, capabilities, body I/O).

use crate::limits;
use crate::network::{EngineCapabilities, NetworkDescriptor, NeuronLayout, ResolveError};
use crate::scan::{self, ScanAxis, ScanType};
use crate::spec::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// What kind of problem an issue is. Stable snake_case codes for clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// The JSON does not match the schema (type, unknown field, missing).
    Schema,
    /// A number or length is outside its limits.
    OutOfRange,
    /// A name refers to an entry that does not exist.
    UnknownReference,
    /// A block name is not a valid identifier.
    InvalidName,
    /// A block has too many entries.
    TooManyEntries,
    /// A start is not before its end.
    Order,
    /// A time falls outside the run.
    OutsideRun,
    /// The campaign has more runs than allowed.
    TooManyRuns,
    /// A coupled scan has lists of different lengths.
    CoupledLengthMismatch,
    /// An analysis lacks the recording it needs.
    MissingInput,
    /// The executor or network cannot do this yet.
    Unsupported,
    /// The spec would lower the network's biological detail.
    DepthReduction,
    /// A neuron set is empty on this network.
    EmptySet,
    /// A stimulus or manipulation targets neurons it cannot act on.
    InvalidTarget,
    /// The body's sensors and motors do not match the network.
    BodyMismatch,
    /// An unknown body profile or world.
    UnknownBody,
    /// A rule for the physical robot.
    RealRobot,
    /// Something needs a human decision before it can run.
    NeedsApproval,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// One problem, located by a JSON pointer into the spec.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationIssue {
    pub path: String,
    pub kind: IssueKind,
    pub severity: Severity,
    pub message: String,
}

impl ValidationIssue {
    pub fn error(path: impl Into<String>, kind: IssueKind, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind,
            severity: Severity::Error,
            message: message.into(),
        }
    }

    pub fn warning(path: impl Into<String>, kind: IssueKind, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(path, kind, message)
        }
    }

    pub fn info(path: impl Into<String>, kind: IssueKind, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Info,
            ..Self::error(path, kind, message)
        }
    }
}

/// The outcome of validation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationReport {
    /// No issue has severity `error`.
    pub valid: bool,
    pub issues: Vec<ValidationIssue>,
    /// Runs the campaign expands to, when it expands.
    pub runs: Option<u64>,
    /// The scan axes, in expansion order.
    pub axes: Vec<ScanAxis>,
}

impl ValidationReport {
    pub fn from_issues(issues: Vec<ValidationIssue>) -> Self {
        let mut report = Self {
            issues,
            ..Self::default()
        };
        report.finish();
        report
    }

    pub fn extend(&mut self, issues: impl IntoIterator<Item = ValidationIssue>) {
        self.issues.extend(issues);
        self.finish();
    }

    fn finish(&mut self) {
        self.issues
            .sort_by(|a, b| b.severity.cmp(&a.severity).then(a.path.cmp(&b.path)));
        self.issues.dedup();
        self.valid = !self.issues.iter().any(|i| i.severity == Severity::Error);
    }

    pub fn errors(&self) -> impl Iterator<Item = &ValidationIssue> {
        self.issues.iter().filter(|i| i.severity == Severity::Error)
    }
}

/// Limits a deployment applies on top of the hard limits.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationPolicy {
    /// Most runs in one campaign.
    pub max_runs: usize,
}

impl Default for ValidationPolicy {
    fn default() -> Self {
        Self {
            max_runs: limits::DEFAULT_MAX_RUNS,
        }
    }
}

impl ValidationPolicy {
    pub fn from_env() -> Self {
        let max_runs = std::env::var("NM_EXPERIMENT_MAX_RUNS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(limits::DEFAULT_MAX_RUNS)
            .clamp(1, limits::HARD_MAX_RUNS);
        Self { max_runs }
    }
}

/// Parses and validates untrusted JSON (from a model, a form or a client).
/// Returns the typed spec when it parses, and the report either way.
pub fn validate_value(
    value: &Value,
    policy: &ValidationPolicy,
) -> (Option<ExperimentSpec>, ValidationReport) {
    if let Some(issue) = size_issue(value) {
        // Refuse before walking or parsing a huge document.
        return (None, ValidationReport::from_issues(vec![issue]));
    }
    let mut issues = schema_issues(value);
    let parsed: Result<ExperimentSpec, _> = serde_path_to_error::deserialize(value);
    match parsed {
        Ok(spec) => {
            let report = semantic(&spec, policy);
            issues.extend(report.issues);
            let mut out = ValidationReport::from_issues(issues);
            out.runs = report.runs;
            out.axes = report.axes;
            (Some(spec), out)
        }
        Err(error) => {
            let path = pointer_from_serde_path(&error.path().to_string());
            issues.push(ValidationIssue::error(
                path,
                IssueKind::Schema,
                error.inner().to_string(),
            ));
            (None, ValidationReport::from_issues(issues))
        }
    }
}

fn pointer_from_serde_path(path: &str) -> String {
    if path == "." || path.is_empty() {
        return "/".into();
    }
    let mut out = String::new();
    for segment in path.split('.') {
        // serde_path_to_error writes sequence indices as `[n]`.
        let mut rest = segment;
        if let Some(open) = rest.find('[') {
            let (head, tail) = rest.split_at(open);
            if !head.is_empty() {
                out.push('/');
                out.push_str(&scan::escape_pointer(head));
            }
            rest = tail;
            for index in rest.split('[').filter(|s| !s.is_empty()) {
                out.push('/');
                out.push_str(index.trim_end_matches(']'));
            }
        } else {
            out.push('/');
            out.push_str(&scan::escape_pointer(rest));
        }
    }
    out
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && name.len() <= limits::MAX_NAME_LEN
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn max_of(scan: &scan::Scan<f64>) -> f64 {
    scan.values().into_iter().copied().fold(f64::MIN, f64::max)
}

fn min_of(scan: &scan::Scan<f64>) -> f64 {
    scan.values().into_iter().copied().fold(f64::MAX, f64::min)
}

fn size_issue(value: &Value) -> Option<ValidationIssue> {
    let len = crate::campaign::json_len_capped(value, limits::MAX_SPEC_BYTES);
    (len > limits::MAX_SPEC_BYTES).then(|| {
        ValidationIssue::error(
            "/",
            IssueKind::OutOfRange,
            format!(
                "the spec is larger than {} KiB; use fewer explicit ids or times",
                limits::MAX_SPEC_BYTES / 1024
            ),
        )
    })
}

/// JSON Schema issues (types, unknown fields, ranges, lengths).
fn schema_issues(value: &Value) -> Vec<ValidationIssue> {
    crate::schema::check(crate::schema::experiment_schema(), value)
        .into_iter()
        .map(|v| {
            let kind = match v.keyword {
                "minimum" | "maximum" | "minLength" | "maxLength" | "minItems" | "maxItems" => {
                    IssueKind::OutOfRange
                }
                _ => IssueKind::Schema,
            };
            ValidationIssue::error(v.path, kind, v.message)
        })
        .collect()
}

/// Full validation of a typed spec: size, the schema's ranges and lengths
/// (a typed spec can still hold out-of-range numbers), and semantics. Every
/// path that accepts a spec (tools, analysis requests, forms, submit) goes
/// through this or [`validate_value`].
pub fn validate_spec(spec: &ExperimentSpec, policy: &ValidationPolicy) -> ValidationReport {
    let value = serde_json::to_value(spec).unwrap_or(Value::Null);
    if let Some(issue) = size_issue(&value) {
        return ValidationReport::from_issues(vec![issue]);
    }
    let mut issues = schema_issues(&value);
    let report = semantic(spec, policy);
    issues.extend(report.issues);
    let mut out = ValidationReport::from_issues(issues);
    out.runs = report.runs;
    out.axes = report.axes;
    out
}

/// Spec-level semantic validation (no network needed).
fn semantic(spec: &ExperimentSpec, policy: &ValidationPolicy) -> ValidationReport {
    let mut issues = Vec::new();
    if spec.schema_version != SCHEMA_VERSION {
        issues.push(ValidationIssue::error(
            "/schema_version",
            IssueKind::Schema,
            format!("unsupported version; use `{SCHEMA_VERSION}`"),
        ));
    }

    check_names(spec, &mut issues);
    check_references(spec, &mut issues);
    check_times(spec, &mut issues);
    check_analyses(spec, &mut issues);
    check_embodiment(spec, &mut issues);

    // Scan expansion.
    let axes = scan::axes(spec);
    let mut runs = None;
    match scan::run_count(&axes, spec.scan_type) {
        Ok(count) => {
            runs = Some(count.min(u64::MAX as u128) as u64);
            let spec_bytes = crate::campaign::json_len_capped(
                &serde_json::to_value(spec).unwrap_or(Value::Null),
                limits::MAX_SPEC_BYTES,
            ) as u128;
            if count <= policy.max_runs as u128
                && spec_bytes * count > limits::MAX_EXPANDED_BYTES as u128
            {
                issues.push(ValidationIssue::error(
                    "/",
                    IssueKind::TooManyRuns,
                    format!(
                        "{count} runs of a {} KiB spec exceed the {} MiB expansion budget; use fewer runs or a smaller spec",
                        spec_bytes / 1024,
                        limits::MAX_EXPANDED_BYTES / (1024 * 1024)
                    ),
                ));
            }
            if count > policy.max_runs as u128 {
                issues.push(ValidationIssue::error(
                    "/",
                    IssueKind::TooManyRuns,
                    format!(
                        "the campaign expands to {count} runs; the limit is {}. Use fewer scan values or a coupled scan",
                        policy.max_runs
                    ),
                ));
            }
        }
        Err(scan::ExpansionError::CoupledLengthMismatch { lengths }) => {
            issues.push(ValidationIssue::error(
                "/scan_type",
                IssueKind::CoupledLengthMismatch,
                format!("a coupled scan needs lists of one length; found {lengths:?}"),
            ));
        }
        Err(other) => issues.push(ValidationIssue::error(
            "/",
            IssueKind::OutOfRange,
            other.to_string(),
        )),
    }
    let mut report = ValidationReport::from_issues(issues);
    report.runs = runs;
    report.axes = axes;
    report
}

fn check_names(spec: &ExperimentSpec, issues: &mut Vec<ValidationIssue>) {
    let blocks: [(&str, Vec<&String>); 9] = [
        ("neuron_sets", spec.neuron_sets.keys().collect()),
        ("timestamps", spec.timestamps.keys().collect()),
        ("distributions", spec.distributions.keys().collect()),
        ("stimuli", spec.stimuli.keys().collect()),
        ("recordings", spec.recordings.keys().collect()),
        (
            "synaptic_manipulations",
            spec.synaptic_manipulations.keys().collect(),
        ),
        (
            "neuronal_manipulations",
            spec.neuronal_manipulations.keys().collect(),
        ),
        ("analyses", spec.analyses.keys().collect()),
        ("info", Vec::new()),
    ];
    for (block, names) in blocks {
        if names.len() > limits::MAX_BLOCK_ENTRIES {
            issues.push(ValidationIssue::error(
                format!("/{block}"),
                IssueKind::TooManyEntries,
                format!("at most {} entries", limits::MAX_BLOCK_ENTRIES),
            ));
        }
        for name in names {
            if !valid_name(name) {
                issues.push(ValidationIssue::error(
                    format!("/{block}/{}", scan::escape_pointer(name)),
                    IssueKind::InvalidName,
                    "names start with a letter and use letters, digits, `_` or `-` (at most 64)",
                ));
            }
        }
    }
}

fn reference(
    issues: &mut Vec<ValidationIssue>,
    path: String,
    name: &str,
    block: &str,
    exists: bool,
) {
    if !exists {
        issues.push(ValidationIssue::error(
            path,
            IssueKind::UnknownReference,
            format!("no `{name}` in `{block}`"),
        ));
    }
}

fn check_references(spec: &ExperimentSpec, issues: &mut Vec<ValidationIssue>) {
    let set = |name: &str| spec.neuron_sets.contains_key(name);
    for (name, definition) in &spec.neuron_sets {
        if let NeuronSet::Combined(combined) = definition {
            for (i, member) in combined.sets.iter().enumerate() {
                reference(
                    issues,
                    format!("/neuron_sets/{name}/sets/{i}"),
                    member,
                    "neuron_sets",
                    set(member),
                );
            }
        }
    }
    for (name, stimulus) in &spec.stimuli {
        let base = format!("/stimuli/{name}");
        if let Some(delivery) = stimulus.delivery() {
            reference(
                issues,
                format!("{base}/delivery/targeted"),
                &delivery.targeted,
                "neuron_sets",
                set(&delivery.targeted),
            );
            reference(
                issues,
                format!("{base}/delivery/timestamps"),
                &delivery.timestamps,
                "timestamps",
                spec.timestamps.contains_key(&delivery.timestamps),
            );
        }
        let scale = match stimulus {
            Stimulus::ConstantCurrent(s) => s.per_neuron_scale.as_ref(),
            Stimulus::LinearCurrent(s) => s.per_neuron_scale.as_ref(),
            Stimulus::PulseCurrent(s) => s.per_neuron_scale.as_ref(),
            _ => None,
        };
        if let Some(scale) = scale {
            reference(
                issues,
                format!("{base}/per_neuron_scale"),
                scale,
                "distributions",
                spec.distributions.contains_key(scale),
            );
        }
        if let Stimulus::NeuromodulatorPulse(pulse) = stimulus {
            reference(
                issues,
                format!("{base}/timestamps"),
                &pulse.timestamps,
                "timestamps",
                spec.timestamps.contains_key(&pulse.timestamps),
            );
        }
    }
    for (name, recording) in &spec.recordings {
        if let Some(target) = recording.neuron_set() {
            reference(
                issues,
                format!("/recordings/{name}/neuron_set"),
                target,
                "neuron_sets",
                set(target),
            );
        }
    }
    for (name, manipulation) in &spec.synaptic_manipulations {
        let base = format!("/synaptic_manipulations/{name}");
        match manipulation {
            SynapticManipulation::ScaleWeights(m) => {
                reference(
                    issues,
                    format!("{base}/source_neuron_set"),
                    &m.source_neuron_set,
                    "neuron_sets",
                    set(&m.source_neuron_set),
                );
                reference(
                    issues,
                    format!("{base}/target_neuron_set"),
                    &m.target_neuron_set,
                    "neuron_sets",
                    set(&m.target_neuron_set),
                );
            }
            SynapticManipulation::Disconnect(m) => {
                reference(
                    issues,
                    format!("{base}/source_neuron_set"),
                    &m.source_neuron_set,
                    "neuron_sets",
                    set(&m.source_neuron_set),
                );
                reference(
                    issues,
                    format!("{base}/target_neuron_set"),
                    &m.target_neuron_set,
                    "neuron_sets",
                    set(&m.target_neuron_set),
                );
            }
            SynapticManipulation::ReceptorBlock(m) => {
                reference(
                    issues,
                    format!("{base}/neuron_set"),
                    &m.neuron_set,
                    "neuron_sets",
                    set(&m.neuron_set),
                );
            }
        }
    }
    for (name, manipulation) in &spec.neuronal_manipulations {
        let target = manipulation.neuron_set();
        reference(
            issues,
            format!("/neuronal_manipulations/{name}/neuron_set"),
            target,
            "neuron_sets",
            set(target),
        );
    }
    for (name, analysis) in &spec.analyses {
        let recording = analysis.recording();
        reference(
            issues,
            format!("/analyses/{name}/recording"),
            recording,
            "recordings",
            spec.recordings.contains_key(recording),
        );
        if let Analysis::Psth(psth) = analysis {
            reference(
                issues,
                format!("/analyses/{name}/align_to"),
                &psth.align_to,
                "timestamps",
                spec.timestamps.contains_key(&psth.align_to),
            );
        }
    }
}

fn window(issues: &mut Vec<ValidationIssue>, path: String, window: &Window, run_ms: f64) {
    if window.start_ms >= window.end_ms {
        issues.push(ValidationIssue::error(
            path.clone(),
            IssueKind::Order,
            "start must be before end",
        ));
    }
    if window.end_ms > run_ms {
        issues.push(ValidationIssue::warning(
            path,
            IssueKind::OutsideRun,
            format!("the window ends after the shortest run ({run_ms} ms)"),
        ));
    }
}

fn check_times(spec: &ExperimentSpec, issues: &mut Vec<ValidationIssue>) {
    let run_ms = min_of(&spec.initialise.duration_ms);
    for (name, timestamps) in &spec.timestamps {
        let base = format!("/timestamps/{name}");
        let first = match timestamps {
            Timestamps::Single(t) => max_of(&t.start_time_ms),
            Timestamps::Regular(t) => max_of(&t.start_time_ms),
            Timestamps::Explicit(t) => {
                if t.times_ms.windows(2).any(|w| w[0] > w[1]) {
                    issues.push(ValidationIssue::warning(
                        format!("{base}/times_ms"),
                        IssueKind::Order,
                        "times are not in order; they will be sorted",
                    ));
                }
                t.times_ms.iter().copied().fold(f64::MAX, f64::min)
            }
        };
        if first >= run_ms {
            issues.push(ValidationIssue::warning(
                base,
                IssueKind::OutsideRun,
                format!("starts at or after the end of the shortest run ({run_ms} ms)"),
            ));
        }
    }
    for (name, distribution) in &spec.distributions {
        if let Distribution::Uniform { low, high } = distribution
            && max_of(low) > min_of(high)
        {
            issues.push(ValidationIssue::error(
                format!("/distributions/{name}"),
                IssueKind::Order,
                "`low` must not exceed `high`",
            ));
        }
    }
    for (name, stimulus) in &spec.stimuli {
        if let Stimulus::SinusoidalPoissonSpikes(s) = stimulus
            && max_of(&s.minimum_rate_hz) > min_of(&s.maximum_rate_hz)
        {
            issues.push(ValidationIssue::error(
                format!("/stimuli/{name}"),
                IssueKind::Order,
                "`minimum_rate_hz` must not exceed `maximum_rate_hz`",
            ));
        }
        if let Stimulus::PulseCurrent(s) = stimulus {
            let period_ms = 1000.0 / max_of(&s.frequency_hz).max(f64::MIN_POSITIVE);
            if max_of(&s.width_ms) > period_ms {
                issues.push(ValidationIssue::warning(
                    format!("/stimuli/{name}/width_ms"),
                    IssueKind::Order,
                    "pulses are wider than their period and merge into a step",
                ));
            }
        }
    }
    for (name, manipulation) in &spec.neuronal_manipulations {
        if let NeuronalManipulation::Silence(s) = manipulation
            && let Some(to) = &s.to_time_ms
            && max_of(&s.from_time_ms) >= min_of(to)
        {
            issues.push(ValidationIssue::error(
                format!("/neuronal_manipulations/{name}"),
                IssueKind::Order,
                "`from_time_ms` must be before `to_time_ms`",
            ));
        }
    }
    for (name, analysis) in &spec.analyses {
        let base = format!("/analyses/{name}");
        match analysis {
            Analysis::Psth(a) => {
                if a.window.start_ms >= a.window.end_ms {
                    issues.push(ValidationIssue::error(
                        format!("{base}/window"),
                        IssueKind::Order,
                        "start must be before end",
                    ));
                }
            }
            Analysis::ScanCurve(a) => {
                if let Some(w) = &a.window {
                    window(issues, format!("{base}/window"), w, run_ms);
                }
            }
            Analysis::ResponseComparison(a) => {
                window(issues, format!("{base}/baseline"), &a.baseline, run_ms);
                window(issues, format!("{base}/response"), &a.response, run_ms);
            }
            _ => {}
        }
    }
}

fn check_analyses(spec: &ExperimentSpec, issues: &mut Vec<ValidationIssue>) {
    let axes = scan::axes(spec);
    for (name, analysis) in &spec.analyses {
        let base = format!("/analyses/{name}");
        let Some(recording) = spec.recordings.get(analysis.recording()) else {
            continue;
        };
        let needs: &[&str] = match analysis {
            Analysis::FiringRates(_) | Analysis::IsiStatistics(_) | Analysis::Psth(_) => {
                &["spikes"]
            }
            Analysis::ResponseComparison(_) => &["spikes", "population_rate"],
            Analysis::NeuromodulatorSummary(_) => &["neuromodulators"],
            Analysis::ScanCurve(a) => match a.measure {
                CurveMeasure::SteadyStateVoltage => &["voltage"],
                CurveMeasure::MeanRate | CurveMeasure::SpikeCount => &["spikes"],
            },
        };
        if !needs.contains(&recording.kind()) {
            issues.push(ValidationIssue::error(
                format!("{base}/recording"),
                IssueKind::MissingInput,
                format!(
                    "`{}` needs a {} recording; `{}` records {}",
                    analysis.kind(),
                    needs.join(" or "),
                    analysis.recording(),
                    recording.kind()
                ),
            ));
        }
        if let Analysis::Psth(p) = analysis {
            let run_ms = max_of(&spec.initialise.duration_ms);
            match psth_bins(p, run_ms) {
                Ok(_) => {}
                Err(reason) => issues.push(ValidationIssue::error(
                    base.clone(),
                    IssueKind::OutOfRange,
                    reason,
                )),
            }
        }
        if let Analysis::ScanCurve(a) = analysis {
            match &a.axis {
                Some(axis) if !axes.iter().any(|x| &x.path == axis) => {
                    issues.push(ValidationIssue::error(
                        format!("{base}/axis"),
                        IssueKind::UnknownReference,
                        format!("`{axis}` is not a scan axis of this campaign"),
                    ));
                }
                None if axes.len() != 1 => {
                    issues.push(ValidationIssue::error(
                        format!("{base}/axis"),
                        IssueKind::MissingInput,
                        format!(
                            "the campaign has {} scan axes; name the x axis (one of: {})",
                            axes.len(),
                            axes.iter()
                                .map(|a| a.path.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
                _ => {}
            }
        }
    }
}

/// Bins of a PSTH over runs of at most `run_ms`, with the window clamped
/// to what a run can contain. The single bound used by validation and by
/// the analysis itself.
pub fn psth_bins(p: &PsthAnalysis, run_ms: f64) -> Result<(f64, Window, usize), String> {
    let bins_max = |bin: f64| bin.is_finite() && limits::BIN_MS.contains(bin);
    let bin_values = p.bin_ms.values();
    let bin = bin_values.into_iter().copied().fold(f64::MAX, f64::min);
    if !bins_max(bin) {
        return Err(format!(
            "`bin_ms` must be between {} and {} ms",
            limits::BIN_MS.min,
            limits::BIN_MS.max
        ));
    }
    let w = p.window;
    if !(w.start_ms.is_finite() && w.end_ms.is_finite() && w.start_ms < w.end_ms) {
        return Err("the window must start before it ends".into());
    }
    let limit = if run_ms.is_finite() && run_ms > 0.0 {
        run_ms
    } else {
        limits::DURATION_MS.max
    };
    let window = Window {
        start_ms: w.start_ms.clamp(-limit, limit),
        end_ms: w.end_ms.clamp(-limit, limit),
    };
    if window.start_ms >= window.end_ms {
        return Err(format!("the window lies outside the run ({limit} ms)"));
    }
    let bins = ((window.end_ms - window.start_ms) / bin).ceil().max(1.0);
    if bins > limits::MAX_PSTH_BINS as f64 {
        return Err(format!(
            "the window needs {bins} bins of {bin} ms; the limit is {}. Use wider bins or a shorter window",
            limits::MAX_PSTH_BINS
        ));
    }
    Ok((bin, window, bins as usize))
}

fn check_embodiment(spec: &ExperimentSpec, issues: &mut Vec<ValidationIssue>) {
    let Some(embodiment) = &spec.embodiment else {
        return;
    };
    let base = "/embodiment";
    match crate::library::body(&embodiment.body) {
        None => issues.push(ValidationIssue::error(
            format!("{base}/body"),
            IssueKind::UnknownBody,
            format!(
                "unknown body `{}`; known bodies: {}",
                embodiment.body,
                crate::library::bodies()
                    .iter()
                    .map(|b| b.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        Some(body) => {
            if !body.engines.contains(&embodiment.engine) {
                issues.push(ValidationIssue::error(
                    format!("{base}/engine"),
                    IssueKind::Unsupported,
                    format!("`{}` has no {} model", body.id, embodiment.engine.as_str()),
                ));
            }
            if !crate::library::world_known(&embodiment.world, body) {
                issues.push(ValidationIssue::warning(
                    format!("{base}/world"),
                    IssueKind::UnknownBody,
                    format!(
                        "world `{}` is not in the library for `{}`",
                        embodiment.world, body.id
                    ),
                ));
            }
        }
    }
    if embodiment.engine.is_physical() {
        let duration = embodiment
            .duration_ms
            .as_ref()
            .map(max_of)
            .unwrap_or_else(|| max_of(&spec.initialise.duration_ms));
        if duration > limits::REAL_ROBOT_MAX_MS {
            issues.push(ValidationIssue::error(
                format!("{base}/duration_ms"),
                IssueKind::RealRobot,
                format!(
                    "real-robot episodes last at most {} s",
                    limits::REAL_ROBOT_MAX_MS / 1000.0
                ),
            ));
        }
        let runs = scan::run_count(&scan::axes(spec), spec.scan_type).unwrap_or(0);
        if runs > limits::REAL_ROBOT_MAX_RUNS as u128 {
            issues.push(ValidationIssue::error(
                base,
                IssueKind::RealRobot,
                format!(
                    "a real-robot campaign has at most {} runs",
                    limits::REAL_ROBOT_MAX_RUNS
                ),
            ));
        }
        if embodiment.real_time_factor.as_ref().is_some_and(|f| {
            f.values()
                .into_iter()
                .any(|v| (*v - 1.0).abs() > f64::EPSILON)
        }) {
            issues.push(ValidationIssue::error(
                format!("{base}/real_time_factor"),
                IssueKind::RealRobot,
                "the real robot runs in real time (factor 1)",
            ));
        }
        issues.push(ValidationIssue::info(
            base,
            IssueKind::NeedsApproval,
            "moving the real robot is risk class R5: it needs a fresh human approval in this session, and the robot bridge's arm/disarm and emergency stop stay in force",
        ));
    }
}

/// Validation against a resolved network and the executor that would run
/// it.
pub fn validate_for_network(
    spec: &ExperimentSpec,
    descriptor: &NetworkDescriptor,
    layout: &NeuronLayout,
    capabilities: &EngineCapabilities,
) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    if let Some(depth) = spec.initialise.fidelity.aarnn_depth
        && depth < descriptor.aarnn_depth
    {
        issues.push(ValidationIssue::error(
                "/initialise/fidelity/aarnn_depth",
                IssueKind::DepthReduction,
                format!(
                    "the network runs at depth {}; runs may keep or raise biological detail, never lower it",
                    descriptor.aarnn_depth
                ),
            ));
    }
    if let Some(dt) = &spec.initialise.dt_ms
        && max_of(dt) > descriptor.dt_ms + 1e-12
    {
        issues.push(ValidationIssue::warning(
            "/initialise/dt_ms",
            IssueKind::OutOfRange,
            format!(
                "coarser than the network's own step of {} ms",
                descriptor.dt_ms
            ),
        ));
    }
    if spec.initialise.fidelity.numerical_profile == NumericalProfile::GpuWhereCertified
        && !capabilities.gpu
    {
        issues.push(ValidationIssue::info(
            "/initialise/fidelity/numerical_profile",
            IssueKind::Unsupported,
            "no certified GPU on this executor; the CPU reference kernels run instead",
        ));
    }

    // Capabilities.
    for (name, stimulus) in &spec.stimuli {
        if !capabilities.supports_stimulus(stimulus) {
            issues.push(ValidationIssue::error(
                format!("/stimuli/{name}"),
                IssueKind::Unsupported,
                format!(
                    "the `{}` executor cannot apply `{}` yet",
                    capabilities.executor,
                    stimulus.kind()
                ),
            ));
        }
    }
    for (name, recording) in &spec.recordings {
        if !capabilities.supports_recording(recording) {
            issues.push(ValidationIssue::error(
                format!("/recordings/{name}"),
                IssueKind::Unsupported,
                format!(
                    "the `{}` executor cannot record `{}` yet",
                    capabilities.executor,
                    recording.kind()
                ),
            ));
        }
    }
    for (name, manipulation) in &spec.synaptic_manipulations {
        if !capabilities.supports_synaptic(manipulation) {
            issues.push(ValidationIssue::error(
                format!("/synaptic_manipulations/{name}"),
                IssueKind::Unsupported,
                format!(
                    "the `{}` executor cannot apply this manipulation yet",
                    capabilities.executor
                ),
            ));
        }
    }
    for (name, manipulation) in &spec.neuronal_manipulations {
        let kind = match manipulation {
            NeuronalManipulation::Silence(_) => "silence",
            NeuronalManipulation::ThresholdOffset(_) => "threshold_offset",
        };
        if !capabilities.neuronal_manipulations.contains(kind) {
            issues.push(ValidationIssue::error(
                format!("/neuronal_manipulations/{name}"),
                IssueKind::Unsupported,
                format!(
                    "the `{}` executor cannot apply `{kind}` yet",
                    capabilities.executor
                ),
            ));
        }
    }
    if let Some(embodiment) = &spec.embodiment {
        if !capabilities.supports_engine(embodiment.engine) {
            issues.push(ValidationIssue::error(
                "/embodiment/engine",
                IssueKind::Unsupported,
                format!(
                    "the `{}` executor cannot drive {} bodies; the draft can be validated and estimated, and runs once an embodiment executor for it is connected",
                    capabilities.executor,
                    embodiment.engine.as_str()
                ),
            ));
        }
        if let Some(body) = crate::library::body(&embodiment.body)
            && (body.sensory != descriptor.sensory || body.output != descriptor.output)
        {
            issues.push(ValidationIssue::error(
                    "/embodiment/body",
                    IssueKind::BodyMismatch,
                    format!(
                        "`{}` has {} sensory and {} motor channels; the network has {} sensory and {} output neurons",
                        body.id, body.sensory, body.output, descriptor.sensory, descriptor.output
                    ),
                ));
        }
    }
    if !capabilities.labels || descriptor.labels.is_empty() {
        for (name, set) in &spec.neuron_sets {
            if matches!(set, NeuronSet::Property(_)) && descriptor.labels.is_empty() {
                issues.push(ValidationIssue::error(
                    format!("/neuron_sets/{name}"),
                    IssueKind::Unsupported,
                    "this network has no cell-type, region or modality labels; use populations or ids",
                ));
            }
        }
    }

    // Set resolution and targets.
    let resolved = match crate::network::resolve_sets(&spec.neuron_sets, layout) {
        Ok(resolved) => resolved,
        Err(error) => {
            let (set, kind) = match &error {
                ResolveError::UnknownSet { set, .. } | ResolveError::NoSuchNodeSet { set, .. } => {
                    (set.clone(), IssueKind::UnknownReference)
                }
                ResolveError::Cycle { set } => (set.clone(), IssueKind::UnknownReference),
                ResolveError::NoSuchLayer { set, .. }
                | ResolveError::IndexOutOfRange { set, .. } => (set.clone(), IssueKind::OutOfRange),
            };
            issues.push(ValidationIssue::error(
                format!("/neuron_sets/{}", scan::escape_pointer(&set)),
                kind,
                error.to_string(),
            ));
            return issues;
        }
    };
    let empty: Vec<_> = Vec::new();
    let members = |name: &str| resolved.get(name).unwrap_or(&empty);
    for (name, neurons) in &resolved {
        if neurons.is_empty() {
            issues.push(ValidationIssue::warning(
                format!("/neuron_sets/{name}"),
                IssueKind::EmptySet,
                "matches no neurons on this network",
            ));
        }
    }
    for (name, stimulus) in &spec.stimuli {
        let Some(delivery) = stimulus.delivery() else {
            continue;
        };
        let targets = members(&delivery.targeted);
        let base = format!("/stimuli/{name}");
        if targets.is_empty() {
            issues.push(ValidationIssue::error(
                format!("{base}/delivery/targeted"),
                IssueKind::EmptySet,
                format!("`{}` matches no neurons", delivery.targeted),
            ));
        }
        if stimulus.is_current()
            && targets
                .iter()
                .any(|n| n.population == PopulationKind::Sensory)
        {
            issues.push(ValidationIssue::error(
                format!("{base}/delivery/targeted"),
                IssueKind::InvalidTarget,
                "afferents receive spike input, not current; use a spike or sensory_drive stimulus, or target hidden/output neurons",
            ));
        }
        if let Stimulus::SensoryDrive(drive) = stimulus {
            let known = descriptor
                .labels
                .get("modality")
                .is_some_and(|m| m.keys().any(|k| k.eq_ignore_ascii_case(&drive.modality)));
            if !known {
                issues.push(ValidationIssue::error(
                    format!("{base}/modality"),
                    IssueKind::UnknownReference,
                    format!(
                        "the network has no `{}` afferents (modalities: {})",
                        drive.modality,
                        descriptor
                            .labels
                            .get("modality")
                            .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                            .unwrap_or_else(|| "none".into())
                    ),
                ));
            }
        }
        if let Stimulus::SpikeReplay(replay) = stimulus
            && let Some(bad) = replay
                .spikes
                .iter()
                .find(|s| s.neuron as usize >= targets.len())
        {
            issues.push(ValidationIssue::error(
                format!("{base}/spikes"),
                IssueKind::OutOfRange,
                format!(
                    "neuron {} is outside the {} targeted neurons",
                    bad.neuron,
                    targets.len()
                ),
            ));
        }
    }
    for (name, recording) in &spec.recordings {
        if let Recording::Voltage(_) | Recording::SynapticCurrent(_) = recording
            && let Some(target) = recording.neuron_set()
            && members(target)
                .iter()
                .all(|n| n.population == PopulationKind::Sensory)
            && !members(target).is_empty()
        {
            issues.push(ValidationIssue::error(
                format!("/recordings/{name}/neuron_set"),
                IssueKind::InvalidTarget,
                "afferents have no membrane trace; record hidden or output neurons",
            ));
        }
    }
    for (name, manipulation) in &spec.neuronal_manipulations {
        if members(manipulation.neuron_set())
            .iter()
            .any(|n| n.population == PopulationKind::Sensory)
        {
            issues.push(ValidationIssue::error(
                format!("/neuronal_manipulations/{name}/neuron_set"),
                IssueKind::InvalidTarget,
                "neuronal manipulations act on hidden and output neurons",
            ));
        }
    }
    issues
}

/// Counts runs per scan type, for callers that only need the number.
pub fn count_runs(spec: &ExperimentSpec) -> Result<u128, scan::ExpansionError> {
    scan::run_count(&scan::axes(spec), spec.scan_type)
}

/// Convenience for `ScanType` users.
pub fn scan_type(spec: &ExperimentSpec) -> ScanType {
    spec.scan_type
}

/// Groups issues by severity, for summaries.
pub fn tally(issues: &[ValidationIssue]) -> BTreeMap<Severity, usize> {
    let mut out = BTreeMap::new();
    for issue in issues {
        *out.entry(issue.severity).or_insert(0) += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({
            "info": {"title": "IV curve"},
            "initialise": {
                "network": {"kind": "template", "template": "single_cell"},
                "duration_ms": 1000
            },
            "neuron_sets": {"cell": {"type": "population", "population": "hidden"}},
            "timestamps": {"t0": {"type": "single", "start_time_ms": 100}},
            "stimuli": {"step": {
                "type": "constant_current",
                "delivery": {"targeted": "cell", "timestamps": "t0", "duration_ms": 800},
                "amplitude_na": [-0.2, -0.1, 0.1, 0.2]
            }},
            "recordings": {"v": {"type": "voltage", "neuron_set": "cell"}},
            "analyses": {"iv": {"type": "scan_curve", "recording": "v", "measure": "steady_state_voltage",
                                 "window": {"start_ms": 600, "end_ms": 900}}}
        })
    }

    #[test]
    fn a_good_spec_is_valid() {
        let (spec, report) = validate_value(&base(), &ValidationPolicy::default());
        assert!(report.valid, "{report:#?}");
        assert_eq!(report.runs, Some(4));
        assert!(spec.is_some());
    }

    #[test]
    fn broken_references_and_injected_fields_are_reported() {
        let mut value = base();
        value["stimuli"]["step"]["delivery"]["targeted"] = json!("nope");
        value["recordings"]["v"]["neuron_set"] = json!("cell");
        let (_, report) = validate_value(&value, &ValidationPolicy::default());
        assert!(!report.valid);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::UnknownReference
                    && i.path == "/stimuli/step/delivery/targeted")
        );

        let mut value = base();
        value["initialise"]["growth_enabled"] = json!(false);
        let (spec, report) = validate_value(&value, &ValidationPolicy::default());
        assert!(spec.is_none());
        assert!(!report.valid);
        assert!(report.issues.iter().any(|i| i.kind == IssueKind::Schema));
    }

    fn with_psth(bin_ms: f64, start_ms: f64, end_ms: f64) -> Value {
        let mut value = base();
        value["recordings"]["s"] = json!({"type": "spikes", "neuron_set": "cell"});
        value["analyses"]["p"] = json!({"type": "psth", "recording": "s", "align_to": "t0",
            "bin_ms": bin_ms, "window": {"start_ms": start_ms, "end_ms": end_ms}});
        value
    }

    #[test]
    fn psth_bins_are_bounded_on_every_path() {
        // Review finding 1: a tiny bin over a huge window allocated one
        // counter per bin. The typed-spec path (used by analysis requests)
        // now applies the schema ranges too, and the bin count is capped.
        let value = with_psth(1e-6, 0.0, 1e9);
        let spec: ExperimentSpec = serde_json::from_value(value.clone()).unwrap();
        let report = validate_spec(&spec, &ValidationPolicy::default());
        assert!(!report.valid);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::OutOfRange)
        );
        // Inside the schema ranges but too many bins: refused by count.
        let spec: ExperimentSpec =
            serde_json::from_value(with_psth(0.1, 0.0, 86_400_000.0)).unwrap();
        let Analysis::Psth(p) = &spec.analyses["p"] else {
            panic!("psth")
        };
        // The window is clamped to the run (1 s), so 0.1 ms bins fit.
        assert_eq!(psth_bins(p, 1000.0).unwrap().2, 10_000);
        assert!(
            psth_bins(p, 3_600_000.0).is_err(),
            "36M bins must be refused"
        );
        // A normal PSTH is fine.
        let (_, report) = validate_value(&with_psth(5.0, 0.0, 500.0), &ValidationPolicy::default());
        assert!(report.valid, "{report:#?}");
        // The analysis refuses again for specs that skipped validation.
        let spec: ExperimentSpec = serde_json::from_value(with_psth(1e-6, 0.0, 1e9)).unwrap();
        let runs = crate::campaign::expand(&spec, 16).unwrap();
        let started = std::time::Instant::now();
        let results =
            crate::analysis::analyse(&spec, &runs, &Vec::<crate::artefacts::RunArtefacts>::new());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(matches!(
            results["p"],
            crate::analysis::AnalysisResult::Unavailable { .. }
        ));
    }

    #[test]
    fn oversized_specs_are_refused_before_parsing() {
        // Review finding 4: spec size is capped on every path.
        let mut value = base();
        value["info"]["description"] = json!("x".repeat(limits::MAX_SPEC_BYTES));
        let (spec, report) = validate_value(&value, &ValidationPolicy::default());
        assert!(spec.is_none());
        assert!(!report.valid);
        assert!(report.issues[0].message.contains("larger than"));
        // Large explicit lists times many runs exceed the expansion budget.
        let mut value = base();
        value["timestamps"]["many"] = json!({"type": "explicit",
            "times_ms": (0..25_000).map(|i| i as f64 * 0.01).collect::<Vec<_>>()});
        value["initialise"]["random_seed"] = json!((0..64).collect::<Vec<u32>>());
        value["stimuli"]["step"]["amplitude_na"] =
            json!([-0.4, -0.3, -0.2, -0.1, 0.1, 0.2, 0.3, 0.4]);
        let (_, report) = validate_value(&value, &ValidationPolicy { max_runs: 1000 });
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::TooManyRuns && i.message.contains("budget")),
            "{report:#?}"
        );
    }

    #[test]
    fn too_many_runs_and_wrong_analysis_input() {
        let mut value = base();
        value["initialise"]["random_seed"] = json!((0..64).collect::<Vec<u32>>());
        value["stimuli"]["step"]["delivery"]["duration_ms"] = json!([100, 200, 300, 400, 500]);
        let (_, report) = validate_value(&value, &ValidationPolicy { max_runs: 100 });
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::TooManyRuns)
        );
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::MissingInput)
        );
    }

    #[test]
    fn real_robot_rules() {
        let mut value = base();
        value["embodiment"] = json!({"engine": "real_hexapod", "body": "hexapod", "world": "lab_floor",
                                      "duration_ms": 900000, "mode": "stand"});
        let (_, report) = validate_value(&value, &ValidationPolicy::default());
        assert!(report.issues.iter().any(|i| i.kind == IssueKind::RealRobot));
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::NeedsApproval)
        );
        value["embodiment"]["body"] = json!("nao");
        let (_, report) = validate_value(&value, &ValidationPolicy::default());
        assert!(report.issues.iter().any(|i| i.path == "/embodiment/engine"));
    }

    #[test]
    fn serde_paths_become_pointers() {
        assert_eq!(
            pointer_from_serde_path("stimuli.step.spikes[3].neuron"),
            "/stimuli/step/spikes/3/neuron"
        );
        assert_eq!(pointer_from_serde_path("."), "/");
    }
}
