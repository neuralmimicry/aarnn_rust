// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Experiment-form adapter.
//!
//! A form is a schema of blocks and fields with UI hints (`group`,
//! `group_order`, `ui_element`); the GUIs render any schema generically and
//! edit a JSON value. Every scannable numeric field takes a value or a list;
//! lists expand into a scan (the cartesian grid of coordinates), each
//! coordinate one run. The values are what a chat assistant would produce
//! too, so the customer edits the same form before it runs.
//!
//! This module is the seam to the shared experiment specification: when
//! that crate lands, [`single_neuron_form`] and [`expand_single_neuron`]
//! become thin conversions from its schema and scan expansion, and the
//! GUIs keep rendering whatever schema they are given.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::single_neuron::{Family, Protocol, SimRequest, Site, TierRequest};
use super::synaptome::{Drive, Region, SynKind, SynapseGroup, SynaptomeSpec};

/// Largest number of scan coordinates one form may expand to.
pub const MAX_COORDINATES: usize = 256;

/// Field type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Number,
    Integer,
    /// A list of numbers that is one parameter (not a scan axis).
    NumberList,
    Bool,
    Enum,
    Text,
}

/// One field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    pub title: String,
    pub kind: FieldKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub default: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// `(value, label)` for enums.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<(String, String)>,
    /// Accepts a list of values that becomes a scan axis.
    #[serde(default)]
    pub scannable: bool,
    #[serde(default)]
    pub description: String,
}

/// One variant of a union block (e.g. a stimulus type).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormVariant {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub fields: Vec<FormField>,
}

/// A block of fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormBlock {
    pub key: String,
    pub title: String,
    pub group: String,
    pub group_order: u32,
    /// `block_single` (fields) or `block_union` (pick one variant; the
    /// chosen key is stored under `variant`).
    pub ui_element: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fields: Vec<FormField>,
    #[serde(default)]
    pub variants: Vec<FormVariant>,
}

/// A form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormSchema {
    pub id: String,
    pub title: String,
    pub blocks: Vec<FormBlock>,
}

fn num(
    key: &str,
    title: &str,
    unit: &str,
    default: f64,
    min: Option<f64>,
    max: Option<f64>,
) -> FormField {
    FormField {
        key: key.into(),
        title: title.into(),
        kind: FieldKind::Number,
        unit: (!unit.is_empty()).then(|| unit.into()),
        default: json!(default),
        min,
        max,
        options: Vec::new(),
        scannable: true,
        description: String::new(),
    }
}

fn timing(delay: f64, duration: f64, total: f64) -> [FormField; 3] {
    [
        num("delay_ms", "Delay", "ms", delay, Some(0.0), Some(60_000.0)),
        num(
            "duration_ms",
            "Duration",
            "ms",
            duration,
            Some(0.0),
            Some(60_000.0),
        ),
        num(
            "total_ms",
            "Sweep length",
            "ms",
            total,
            Some(1.0),
            Some(60_000.0),
        ),
    ]
}

fn variant(
    key: &str,
    title: &str,
    description: &str,
    mut fields: Vec<FormField>,
    t: [FormField; 3],
) -> FormVariant {
    fields.extend(t);
    FormVariant {
        key: key.into(),
        title: title.into(),
        description: description.into(),
        fields,
    }
}

/// An integer field.
fn int(key: &str, title: &str, default: f64, min: f64, max: f64) -> FormField {
    let mut f = num(key, title, "", default, Some(min), Some(max));
    f.kind = FieldKind::Integer;
    f
}

/// An enum field (not scannable).
pub(crate) fn choice(key: &str, title: &str, default: &str, options: &[(&str, &str)]) -> FormField {
    FormField {
        key: key.into(),
        title: title.into(),
        kind: FieldKind::Enum,
        unit: None,
        default: json!(default),
        min: None,
        max: None,
        options: options
            .iter()
            .map(|(k, l)| (k.to_string(), l.to_string()))
            .collect(),
        scannable: false,
        description: String::new(),
    }
}

/// A boolean field.
pub(crate) fn flag(key: &str, title: &str, default: bool) -> FormField {
    FormField {
        key: key.into(),
        title: title.into(),
        kind: FieldKind::Bool,
        unit: None,
        default: json!(default),
        min: None,
        max: None,
        options: Vec::new(),
        scannable: false,
        description: String::new(),
    }
}

const REGIONS: [(&str, &str); 6] = [
    ("dendrites", "Dendrites (basal + apical)"),
    ("basal", "Basal dendrites"),
    ("apical", "Apical dendrite"),
    ("soma", "Soma"),
    ("axon", "Axon"),
    ("all", "Whole cell"),
];
const EXCITATORY: [(&str, &str); 3] = [
    ("ampa_nmda", "AMPA + NMDA"),
    ("ampa", "AMPA"),
    ("nmda", "NMDA"),
];
const INHIBITORY: [(&str, &str); 2] = [("gaba_a", "GABA-A"), ("gaba_b", "GABA-B")];

/// The synapse-input block (synaptome) of the single-neuron form.
fn synapse_block() -> FormBlock {
    let window = |prefix: &str| {
        [
            num(
                &format!("{prefix}_min_um"),
                "From (path distance)",
                "µm",
                0.0,
                Some(0.0),
                Some(100_000.0),
            ),
            num(
                &format!("{prefix}_max_um"),
                "To (path distance)",
                "µm",
                10_000.0,
                Some(0.0),
                Some(100_000.0),
            ),
        ]
    };
    let seed = int("syn_seed", "Placement and train seed", 1.0, 0.0, 1e12);
    let [emin, emax] = window("exc");
    let [imin, imax] = window("inh");
    let [vmin, vmax] = window("volley");
    let mut kinds: Vec<(&str, &str)> = EXCITATORY.to_vec();
    kinds.extend(INHIBITORY);
    FormBlock {
        key: "synapses".into(),
        title: "Synaptic inputs".into(),
        group: "Stimuli & recordings".into(),
        group_order: 3,
        ui_element: "block_union".into(),
        description: "Synapses placed on the morphology by region and path distance (uniform density per µm, seeded) and driven by presynaptic trains; receptor decay times are the cell's own, NMDA has the Mg2+ block".into(),
        fields: Vec::new(),
        variants: vec![
            FormVariant {
                key: "none".into(),
                title: "None".into(),
                description: String::new(),
                fields: Vec::new(),
            },
            FormVariant {
                key: "poisson".into(),
                title: "Poisson background".into(),
                description: "Independent excitatory and inhibitory Poisson inputs".into(),
                fields: vec![
                    int("exc_count", "Excitatory synapses", 200.0, 0.0, 20_000.0),
                    choice("exc_kind", "Excitatory receptor", "ampa_nmda", &EXCITATORY),
                    choice("exc_region", "Excitatory region", "dendrites", &REGIONS),
                    emin,
                    emax,
                    num("exc_weight_ns", "Excitatory peak conductance", "nS", 0.5, Some(0.0), Some(100.0)),
                    num("nmda_ratio", "NMDA/AMPA ratio", "", 0.5, Some(0.0), Some(10.0)),
                    num("exc_rate_hz", "Excitatory rate", "Hz", 5.0, Some(0.0), Some(500.0)),
                    int("inh_count", "Inhibitory synapses", 50.0, 0.0, 20_000.0),
                    choice("inh_kind", "Inhibitory receptor", "gaba_a", &INHIBITORY),
                    choice("inh_region", "Inhibitory region", "all", &REGIONS),
                    imin,
                    imax,
                    num("inh_weight_ns", "Inhibitory peak conductance", "nS", 1.0, Some(0.0), Some(100.0)),
                    num("inh_rate_hz", "Inhibitory rate", "Hz", 10.0, Some(0.0), Some(500.0)),
                    num("syn_start_ms", "Inputs from", "ms", 0.0, Some(0.0), Some(60_000.0)),
                    num("syn_stop_ms", "Inputs until", "ms", 60_000.0, Some(0.0), Some(60_000.0)),
                    flag("stp", "Short-term plasticity (the cell's U, τrec, τfacil)", true),
                    seed.clone(),
                ],
            },
            FormVariant {
                key: "volley".into(),
                title: "Synchronous volley".into(),
                description: "One spike per synapse at a time, with jitter".into(),
                fields: vec![
                    int("volley_count", "Synapses", 50.0, 0.0, 20_000.0),
                    choice("volley_kind", "Receptor", "ampa_nmda", &kinds),
                    choice("volley_region", "Region", "dendrites", &REGIONS),
                    vmin,
                    vmax,
                    num("volley_weight_ns", "Peak conductance", "nS", 0.5, Some(0.0), Some(100.0)),
                    num("nmda_ratio", "NMDA/AMPA ratio", "", 0.5, Some(0.0), Some(10.0)),
                    num("volley_time_ms", "Volley time", "ms", 500.0, Some(0.0), Some(60_000.0)),
                    num("volley_jitter_ms", "Jitter (SD)", "ms", 1.0, Some(0.0), Some(1000.0)),
                    seed,
                ],
            },
        ],
    }
}

/// Synapse inputs from one coordinate's values (`None` for no inputs).
pub fn synapse_spec(values: &Value) -> Result<Option<SynaptomeSpec>, String> {
    let s = "synapses";
    let text = |k: &str, d: &str| values[s][k].as_str().unwrap_or(d).to_string();
    let region = |k: &str| -> Result<Region, String> {
        let r = text(k, "dendrites");
        Region::from_name(&r).ok_or(format!("unknown region {r}"))
    };
    let kind = |k: &str, d: &str| -> Result<SynKind, String> {
        let r = text(k, d);
        SynKind::from_name(&r).ok_or(format!("unknown receptor {r}"))
    };
    let count = |k: &str, d: f64| f(values, s, k, d).max(0.0).round() as usize;
    let seed = f(values, s, "syn_seed", 1.0).max(0.0) as u64;
    let nmda = f(values, s, "nmda_ratio", 0.5);
    let groups = match values[s]["variant"].as_str().unwrap_or("none") {
        "none" => return Ok(None),
        "poisson" => {
            let (start_ms, stop_ms) = (
                f(values, s, "syn_start_ms", 0.0),
                f(values, s, "syn_stop_ms", 60_000.0),
            );
            vec![
                SynapseGroup {
                    name: "excitatory".into(),
                    kind: kind("exc_kind", "ampa_nmda")?,
                    count: count("exc_count", 200.0),
                    region: region("exc_region")?,
                    min_um: f(values, s, "exc_min_um", 0.0),
                    max_um: f(values, s, "exc_max_um", 10_000.0),
                    weight_ns: f(values, s, "exc_weight_ns", 0.5),
                    nmda_ratio: nmda,
                    drive: Drive::Poisson {
                        rate_hz: f(values, s, "exc_rate_hz", 5.0),
                        start_ms,
                        stop_ms,
                    },
                },
                SynapseGroup {
                    name: "inhibitory".into(),
                    kind: kind("inh_kind", "gaba_a")?,
                    count: count("inh_count", 50.0),
                    region: region("inh_region")?,
                    min_um: f(values, s, "inh_min_um", 0.0),
                    max_um: f(values, s, "inh_max_um", 10_000.0),
                    weight_ns: f(values, s, "inh_weight_ns", 1.0),
                    nmda_ratio: 0.0,
                    drive: Drive::Poisson {
                        rate_hz: f(values, s, "inh_rate_hz", 10.0),
                        start_ms,
                        stop_ms,
                    },
                },
            ]
        }
        "volley" => vec![SynapseGroup {
            name: "volley".into(),
            kind: kind("volley_kind", "ampa_nmda")?,
            count: count("volley_count", 50.0),
            region: region("volley_region")?,
            min_um: f(values, s, "volley_min_um", 0.0),
            max_um: f(values, s, "volley_max_um", 10_000.0),
            weight_ns: f(values, s, "volley_weight_ns", 0.5),
            nmda_ratio: nmda,
            drive: Drive::Volley {
                time_ms: f(values, s, "volley_time_ms", 500.0),
                jitter_ms: f(values, s, "volley_jitter_ms", 1.0),
            },
        }],
        other => return Err(format!("unknown synaptic input {other}")),
    };
    Ok(Some(SynaptomeSpec {
        groups,
        seed,
        stp: values[s]["stp"].as_bool().unwrap_or(false),
    }))
}

/// The single-neuron simulation form.
pub fn single_neuron_form() -> FormSchema {
    let amp = |d: f64| num("amp_na", "Amplitude", "nA", d, Some(-50.0), Some(50.0));
    let mut seed = num("seed", "Random seed", "", 1.0, Some(0.0), None);
    seed.kind = FieldKind::Integer;
    let family = FormField {
        key: "family".into(),
        title: "Protocol".into(),
        kind: FieldKind::Enum,
        unit: None,
        default: json!("idrest"),
        min: None,
        max: None,
        options: Family::ALL
            .iter()
            .map(|f| (f.key().to_string(), f.label().to_string()))
            .collect(),
        scannable: false,
        description:
            "Step on at 250 ms: IDRest 1350 ms, APWaveform 50 ms, IV 3000 ms, FirePattern 3600 ms"
                .into(),
    };
    let amps = FormField {
        key: "amps_na".into(),
        title: "Amplitudes (one sweep each)".into(),
        kind: FieldKind::NumberList,
        unit: Some("nA".into()),
        default: json!([]),
        min: Some(-50.0),
        max: Some(50.0),
        options: Vec::new(),
        scannable: false,
        description: "Empty: the family's default % of the threshold current".into(),
    };
    let tier = FormField {
        key: "tier".into(),
        title: "Depth tier".into(),
        kind: FieldKind::Enum,
        unit: None,
        default: json!("auto"),
        min: None,
        max: None,
        options: vec![
            (
                "auto".into(),
                "Auto (network depth + resource budget)".into(),
            ),
            ("0".into(), "0: point neuron at the network kernel".into()),
            ("1".into(), "1: cable, 40 µm compartments".into()),
            ("2".into(), "2: cable, 10 µm + active dendrites".into()),
        ],
        scannable: false,
        description: String::new(),
    };
    let mut budget = num(
        "budget_e8",
        "Budget per worker",
        "1e8 compartment-steps",
        4.0,
        Some(0.01),
        Some(1000.0),
    );
    budget.scannable = false;
    let mut relative = num(
        "relative_to_threshold",
        "Amplitudes in % of threshold",
        "",
        0.0,
        None,
        None,
    );
    relative.kind = FieldKind::Bool;
    relative.default = json!(false);
    relative.scannable = false;
    let site = |key: &str, title: &str, default: &str| FormField {
        key: key.into(),
        title: title.into(),
        kind: FieldKind::Enum,
        unit: None,
        default: json!(default),
        min: None,
        max: None,
        options: vec![
            ("soma".into(), "Soma".into()),
            ("siz".into(), "Spike initiation zone".into()),
            ("section".into(), "Section (below)".into()),
        ],
        scannable: false,
        description: String::new(),
    };
    let mut sec = num(
        "inject_section",
        "Injection section",
        "",
        0.0,
        Some(0.0),
        None,
    );
    sec.kind = FieldKind::Integer;
    sec.scannable = false;
    let mut pos = num(
        "inject_position",
        "Injection position",
        "0-1",
        0.5,
        Some(0.0),
        Some(1.0),
    );
    pos.scannable = false;
    let record = FormField {
        key: "record_sections".into(),
        title: "Record also at sections".into(),
        kind: FieldKind::NumberList,
        unit: None,
        default: json!([]),
        min: Some(0.0),
        max: None,
        options: Vec::new(),
        scannable: false,
        description: "Section indices (midpoint); soma and SIZ are always recorded".into(),
    };
    FormSchema {
        id: "single_neuron_simulation".into(),
        title: "Single-neuron simulation".into(),
        blocks: vec![
            FormBlock {
                key: "initialize".into(),
                title: "Initialise".into(),
                group: "Setup".into(),
                group_order: 0,
                ui_element: "block_single".into(),
                description: "Depth tier, resource budget and holding current".into(),
                fields: vec![
                    tier,
                    budget,
                    num(
                        "holding_na",
                        "Holding current",
                        "nA",
                        0.0,
                        Some(-10.0),
                        Some(10.0),
                    ),
                    relative,
                ],
                variants: Vec::new(),
            },
            FormBlock {
                key: "stimulus".into(),
                title: "Stimulus".into(),
                group: "Stimuli & recordings".into(),
                group_order: 1,
                ui_element: "block_union".into(),
                description: "Current clamp; any number given as a list scans it".into(),
                fields: Vec::new(),
                variants: vec![
                    FormVariant {
                        key: "ecode".into(),
                        title: "E-code family".into(),
                        description: "IDRest / APWaveform / IV / FirePattern step families".into(),
                        fields: vec![family, amps],
                    },
                    variant(
                        "step",
                        "Constant step",
                        "",
                        vec![amp(0.5)],
                        timing(250.0, 1350.0, 1850.0),
                    ),
                    variant(
                        "ramp",
                        "Linear ramp",
                        "",
                        vec![
                            num(
                                "from_na",
                                "Start amplitude",
                                "nA",
                                0.0,
                                Some(-50.0),
                                Some(50.0),
                            ),
                            num("to_na", "End amplitude", "nA", 1.0, Some(-50.0), Some(50.0)),
                        ],
                        timing(250.0, 2000.0, 2500.0),
                    ),
                    variant(
                        "noise",
                        "Ornstein-Uhlenbeck noise",
                        "",
                        vec![
                            num("mean_na", "Mean", "nA", 0.3, Some(-50.0), Some(50.0)),
                            num(
                                "sd_na",
                                "Standard deviation",
                                "nA",
                                0.1,
                                Some(0.0),
                                Some(50.0),
                            ),
                            num(
                                "tau_ms",
                                "Time constant",
                                "ms",
                                2.7,
                                Some(0.01),
                                Some(1000.0),
                            ),
                            seed,
                        ],
                        timing(250.0, 2000.0, 2500.0),
                    ),
                    variant(
                        "pulses",
                        "Pulse train",
                        "",
                        vec![
                            amp(1.0),
                            num(
                                "width_ms",
                                "Pulse width",
                                "ms",
                                5.0,
                                Some(0.01),
                                Some(10_000.0),
                            ),
                            num(
                                "frequency_hz",
                                "Frequency",
                                "Hz",
                                10.0,
                                Some(0.01),
                                Some(1000.0),
                            ),
                        ],
                        timing(250.0, 1000.0, 1500.0),
                    ),
                    variant(
                        "sinusoid",
                        "Sinusoid",
                        "",
                        vec![
                            amp(0.3),
                            num(
                                "frequency_hz",
                                "Frequency",
                                "Hz",
                                5.0,
                                Some(0.01),
                                Some(1000.0),
                            ),
                        ],
                        timing(250.0, 2000.0, 2500.0),
                    ),
                ],
            },
            FormBlock {
                key: "locations".into(),
                title: "Injection and recording".into(),
                group: "Stimuli & recordings".into(),
                group_order: 2,
                ui_element: "block_single".into(),
                description: String::new(),
                fields: vec![site("inject_at", "Inject at", "soma"), sec, pos, record],
                variants: Vec::new(),
            },
            synapse_block(),
        ],
    }
}

/// Default values of a schema.
pub fn default_values(schema: &FormSchema) -> Value {
    let mut root = Map::new();
    for b in &schema.blocks {
        let mut o = Map::new();
        for f in &b.fields {
            o.insert(f.key.clone(), f.default.clone());
        }
        if let Some(v) = b.variants.first() {
            o.insert("variant".into(), json!(v.key));
            for v in &b.variants {
                for f in &v.fields {
                    o.entry(f.key.clone()).or_insert_with(|| f.default.clone());
                }
            }
        }
        root.insert(b.key.clone(), Value::Object(o));
    }
    Value::Object(root)
}

/// Fields active for `values` (union blocks: the chosen variant's).
pub fn active_fields<'s>(
    schema: &'s FormSchema,
    values: &Value,
) -> Vec<(&'s FormBlock, &'s FormField)> {
    let mut out = Vec::new();
    for b in &schema.blocks {
        for f in &b.fields {
            out.push((b, f));
        }
        if !b.variants.is_empty() {
            let chosen = values[&b.key]["variant"].as_str().unwrap_or("");
            if let Some(v) = b
                .variants
                .iter()
                .find(|v| v.key == chosen)
                .or(b.variants.first())
            {
                for f in &v.fields {
                    out.push((b, f));
                }
            }
        }
    }
    out
}

/// Number of scan coordinates of `values` (product of list lengths).
pub fn coordinate_count(schema: &FormSchema, values: &Value) -> usize {
    active_fields(schema, values)
        .iter()
        .filter(|(_, f)| f.scannable)
        .map(|(b, f)| match &values[&b.key][&f.key] {
            Value::Array(a) => a.len().max(1),
            _ => 1,
        })
        .fold(1usize, |a, n| a.saturating_mul(n))
}

/// Expand list-valued scannable fields into coordinates: `(label, values)`
/// with every scannable field a scalar.
pub fn expand(schema: &FormSchema, values: &Value) -> Result<Vec<(String, Value)>, String> {
    let n = coordinate_count(schema, values);
    if n > MAX_COORDINATES {
        return Err(format!("{n} scan coordinates (at most {MAX_COORDINATES})"));
    }
    let mut out = vec![(String::new(), values.clone())];
    for (b, f) in active_fields(schema, values) {
        if !f.scannable {
            continue;
        }
        let Value::Array(list) = &values[&b.key][&f.key] else {
            continue;
        };
        if list.is_empty() {
            return Err(format!("{}: empty list", f.title));
        }
        let mut next = Vec::with_capacity(out.len() * list.len());
        for (label, v) in &out {
            for x in list {
                let mut v = v.clone();
                v[&b.key][&f.key] = x.clone();
                let part = format!("{}={}", f.key, x);
                let label = if label.is_empty() {
                    part
                } else {
                    format!("{label}, {part}")
                };
                next.push((label, v));
            }
        }
        out = next;
    }
    if out.len() == 1 && out[0].0.is_empty() {
        out[0].0 = "single run".into();
    }
    Ok(out)
}

/// Validate one coordinate's values against the schema limits.
pub fn validate(schema: &FormSchema, values: &Value) -> Result<(), String> {
    for (b, f) in active_fields(schema, values) {
        let v = &values[&b.key][&f.key];
        let check = |x: f64| -> Result<(), String> {
            if !x.is_finite() {
                return Err(format!("{}: not a number", f.title));
            }
            if let Some(lo) = f.min
                && x < lo
            {
                return Err(format!("{}: {x} is below {lo}", f.title));
            }
            if let Some(hi) = f.max
                && x > hi
            {
                return Err(format!("{}: {x} is above {hi}", f.title));
            }
            Ok(())
        };
        match f.kind {
            FieldKind::Number | FieldKind::Integer => match v {
                Value::Number(x) => check(x.as_f64().unwrap_or(f64::NAN))?,
                Value::Array(a) if f.scannable => {
                    for x in a {
                        check(x.as_f64().unwrap_or(f64::NAN))?;
                    }
                }
                Value::Null => {}
                _ => return Err(format!("{}: expected a number", f.title)),
            },
            FieldKind::NumberList => {
                if let Value::Array(a) = v {
                    for x in a {
                        check(x.as_f64().unwrap_or(f64::NAN))?;
                    }
                }
            }
            FieldKind::Enum => {
                if let Some(s) = v.as_str()
                    && !f.options.iter().any(|o| o.0 == s)
                {
                    return Err(format!("{}: unknown option {s}", f.title));
                }
            }
            FieldKind::Bool | FieldKind::Text => {}
        }
    }
    Ok(())
}

/// One field a proposal changes: the hook for a "proposed change" overlay.
/// An assistant (chat, MCP tool or agent) proposes whole form values; the
/// GUI shows these rows over the form and the user accepts or rejects each
/// before anything runs. Nothing is applied without the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldChange {
    pub block: String,
    /// Field key; `variant` for the choice of a union block.
    pub key: String,
    pub title: String,
    pub from: Value,
    pub to: Value,
}

/// Fields that differ between the current and the proposed values (the
/// proposal's active fields plus union-block variant choices).
pub fn diff(schema: &FormSchema, current: &Value, proposed: &Value) -> Vec<FieldChange> {
    let mut out = Vec::new();
    for b in &schema.blocks {
        if !b.variants.is_empty() {
            let (from, to) = (&current[&b.key]["variant"], &proposed[&b.key]["variant"]);
            if !to.is_null() && from != to {
                out.push(FieldChange {
                    block: b.key.clone(),
                    key: "variant".into(),
                    title: format!("{}: protocol", b.title),
                    from: from.clone(),
                    to: to.clone(),
                });
            }
        }
    }
    for (b, f) in active_fields(schema, proposed) {
        let (from, to) = (&current[&b.key][&f.key], &proposed[&b.key][&f.key]);
        if !to.is_null() && from != to {
            out.push(FieldChange {
                block: b.key.clone(),
                key: f.key.clone(),
                title: f.title.clone(),
                from: from.clone(),
                to: to.clone(),
            });
        }
    }
    out
}

/// Apply the accepted changes of a proposal to the current values.
pub fn apply_changes(current: &Value, changes: &[FieldChange]) -> Value {
    let mut v = current.clone();
    for c in changes {
        if !v[&c.block].is_object() {
            v[&c.block] = json!({});
        }
        v[&c.block][&c.key] = c.to.clone();
    }
    v
}

fn f(v: &Value, block: &str, key: &str, default: f64) -> f64 {
    v[block][key].as_f64().unwrap_or(default)
}

fn list(v: &Value, block: &str, key: &str) -> Vec<f64> {
    v[block][key]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

/// A simulation request from one coordinate's values.
pub fn sim_request(values: &Value) -> Result<SimRequest, String> {
    let s = "stimulus";
    let timing = || {
        (
            f(values, s, "delay_ms", 250.0),
            f(values, s, "duration_ms", 1350.0),
            f(values, s, "total_ms", 1850.0),
        )
    };
    let (delay_ms, duration_ms, total_ms) = timing();
    let protocol = match values[s]["variant"].as_str().unwrap_or("step") {
        "ecode" => Protocol::Family {
            family: Family::from_name(values[s]["family"].as_str().unwrap_or("idrest"))
                .ok_or("unknown e-code family")?,
            rheobase_na: None,
            amps_na: list(values, s, "amps_na"),
        },
        "step" => Protocol::Step {
            amp_na: f(values, s, "amp_na", 0.5),
            delay_ms,
            duration_ms,
            total_ms,
        },
        "ramp" => Protocol::Ramp {
            from_na: f(values, s, "from_na", 0.0),
            to_na: f(values, s, "to_na", 1.0),
            delay_ms,
            duration_ms,
            total_ms,
        },
        "noise" => Protocol::Noise {
            mean_na: f(values, s, "mean_na", 0.3),
            sd_na: f(values, s, "sd_na", 0.1),
            tau_ms: f(values, s, "tau_ms", 2.7),
            seed: f(values, s, "seed", 1.0).max(0.0) as u64,
            delay_ms,
            duration_ms,
            total_ms,
        },
        "pulses" => Protocol::Pulses {
            amp_na: f(values, s, "amp_na", 1.0),
            width_ms: f(values, s, "width_ms", 5.0),
            frequency_hz: f(values, s, "frequency_hz", 10.0),
            delay_ms,
            duration_ms,
            total_ms,
        },
        "sinusoid" => Protocol::Sinusoid {
            amp_na: f(values, s, "amp_na", 0.3),
            frequency_hz: f(values, s, "frequency_hz", 5.0),
            delay_ms,
            duration_ms,
            total_ms,
        },
        other => return Err(format!("unknown stimulus {other}")),
    };
    let site = |key: &str| -> Site {
        match values["locations"][key].as_str().unwrap_or("soma") {
            "siz" => Site::Siz,
            "section" => Site::Section {
                section: f(values, "locations", "inject_section", 0.0).max(0.0) as usize,
                position: f(values, "locations", "inject_position", 0.5).clamp(0.0, 1.0),
            },
            _ => Site::Soma,
        }
    };
    let tier = match values["initialize"]["tier"].as_str().unwrap_or("auto") {
        "auto" => TierRequest::Auto,
        t => TierRequest::Fixed(t.parse::<u8>().map_err(|_| format!("bad tier {t}"))?.min(2)),
    };
    Ok(SimRequest {
        protocol,
        inject_at: site("inject_at"),
        record: list(values, "locations", "record_sections")
            .into_iter()
            .map(|x| Site::Section {
                section: x.max(0.0) as usize,
                position: 0.5,
            })
            .collect(),
        tier,
        budget: Some(f(values, "initialize", "budget_e8", 4.0).max(0.01) * 1e8),
        holding_na: f(values, "initialize", "holding_na", 0.0),
        relative_to_threshold: values["initialize"]["relative_to_threshold"]
            .as_bool()
            .unwrap_or(false),
        synapses: synapse_spec(values)?,
    })
}

/// Validate, expand and convert a single-neuron form.
pub fn expand_single_neuron(values: &Value) -> Result<Vec<(String, SimRequest)>, String> {
    let schema = single_neuron_form();
    validate(&schema, values)?;
    expand(&schema, values)?
        .into_iter()
        .map(|(label, v)| sim_request(&v).map(|r| (label, r)))
        .collect()
}
