// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Binding a circuit to a robot body.
//!
//! An embodiment graph (`sim/content/embodiments/graphs/<profile>.json`)
//! lists a body's sensory channels and motor outputs in order. Its `io`
//! carries the neural names a network binds by: `neural_sensory_names` and
//! `neural_output_names`, or else the sensor and output names. A binding
//! says which circuit cells each channel reaches. That is either an
//! explicit [`Selector`] (node set, attribute values or node ids) or, for a
//! label with no selector, the cells whose annotation equals the label (see
//! [`BodyBinding::match_attributes`]).
//!
//! The mapped snapshot then has exactly the body's channels, in the body's
//! order, labelled with its neural names. That is what the robot bridges
//! check before they attach a network (`scripts/mujoco_bindings.py`).
//! Channels that match no cell are still created, so the counts agree, and
//! the mapping report lists them as unmatched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ErrorKind, err};

/// Which cells a body channel reaches. Every field given must hold (they
/// intersect): `{"node_set": "leg", "attribute": "side", "values": ["L"]}`
/// is the left cells of the `leg` node set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Selector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_set: Option<String>,
    /// Node attribute (CSV columns included) compared with `values`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// Nodes as `"population:node_id"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

impl Selector {
    pub fn is_empty(&self) -> bool {
        self.node_set.is_none() && self.attribute.is_none() && self.nodes.is_empty()
    }

    /// Short description for the report.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(s) = &self.node_set {
            parts.push(format!("node set {s}"));
        }
        if let Some(a) = &self.attribute {
            parts.push(format!("{a} in {:?}", self.values));
        }
        if !self.nodes.is_empty() {
            parts.push(format!("{} listed nodes", self.nodes.len()));
        }
        parts.join(" and ")
    }
}

fn default_match_attributes() -> Vec<String> {
    [
        "root_id",
        "body_id",
        "bodyId",
        "flywire_id",
        "neuron_id",
        "name",
        "cell_type",
        "mtype",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn one() -> f64 {
    1.0
}

/// A body's ordered channels and how the circuit's cells bind to them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BodyBinding {
    /// Robot profile (e.g. `hexapod`, `drosophila_banc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Embodiment graph the channel lists were read from (as given).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    /// Sensory channels, in the body's order.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Motor outputs, in the body's order.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Explicit selections by channel label.
    #[serde(default)]
    pub map: BTreeMap<String, Selector>,
    /// Node attributes compared with a label that has no selector; the
    /// first attribute with a matching cell is used.
    #[serde(default = "default_match_attributes")]
    pub match_attributes: Vec<String>,
    /// Weight of a motor output from each cell bound to it.
    #[serde(default = "one")]
    pub output_weight: f64,
}

impl Default for BodyBinding {
    fn default() -> Self {
        Self {
            profile: None,
            graph: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
            map: BTreeMap::new(),
            match_attributes: default_match_attributes(),
            output_weight: 1.0,
        }
    }
}

/// Ordered (sensory, output) neural names of an embodiment graph or of its
/// `io` record, as the bridges compare them.
pub fn labels_from_graph(graph: &Value) -> Result<(Option<String>, Vec<String>, Vec<String>)> {
    let io = graph.get("io").unwrap_or(graph);
    let profile = graph
        .get("profile_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let names = |key: &str| -> Option<Vec<String>> {
        io.get(key).and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
    };
    let sensory = match names("neural_sensory_names") {
        Some(n) => n,
        None => io
            .get("sensors")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .ok_or_else(|| {
                err(
                    ErrorKind::InvalidConfig,
                    "embodiment io has neither neural_sensory_names nor sensors",
                )
            })?,
    };
    let outputs = match names("neural_output_names") {
        Some(n) => n,
        None => {
            let raw = names("output_names").ok_or_else(|| {
                err(
                    ErrorKind::InvalidConfig,
                    "embodiment io has neither neural_output_names nor output_names",
                )
            })?;
            // The worm's neural outputs are its muscle names (MDL01, ...),
            // the record's names after the `celegans_o_000_` prefix.
            if profile.as_deref() == Some("celegans") {
                raw.iter()
                    .map(|n| n.splitn(4, '_').last().unwrap_or(n).to_string())
                    .collect()
            } else {
                raw
            }
        }
    };
    Ok((profile, sensory, outputs))
}

impl BodyBinding {
    /// A binding from JSON: either a binding object, or an embodiment graph
    /// (or its `io`), which binds every channel by label. `resolve` turns
    /// a binding's `graph` reference into a readable path; a server uses
    /// it to keep reads inside its root.
    pub fn from_value(v: &Value, resolve: &dyn Fn(&str) -> Result<PathBuf>) -> Result<Self> {
        if v.get("io").is_some() || v.get("sensors").is_some() {
            let (profile, inputs, outputs) = labels_from_graph(v)?;
            return Ok(Self {
                profile,
                inputs,
                outputs,
                ..Self::default()
            });
        }
        let mut b: BodyBinding = serde_json::from_value(v.clone())
            .map_err(|e| err(ErrorKind::InvalidConfig, format!("body binding: {e}")))?;
        if let Some(g) = b.graph.clone() {
            let path = resolve(&g)?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading embodiment graph {}", path.display()))?;
            let graph: Value = serde_json::from_str(&text).map_err(|e| {
                err(
                    ErrorKind::InvalidConfig,
                    format!("embodiment graph {}: {e}", path.display()),
                )
            })?;
            let (profile, inputs, outputs) = labels_from_graph(&graph)?;
            if b.profile.is_none() {
                b.profile = profile;
            }
            if b.inputs.is_empty() {
                b.inputs = inputs;
            }
            if b.outputs.is_empty() {
                b.outputs = outputs;
            }
        }
        b.validate()?;
        Ok(b)
    }

    /// A binding file; a `graph` reference is read relative to the file.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading body binding {}", path.display()))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| {
            err(
                ErrorKind::InvalidConfig,
                format!("body binding {}: {e}", path.display()),
            )
        })?;
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Self::from_value(&v, &|g: &str| Ok(base.join(g)))
    }

    /// Labels are unique per direction and every selector names something.
    pub fn validate(&self) -> Result<()> {
        for (dir, labels) in [("input", &self.inputs), ("output", &self.outputs)] {
            let mut seen = std::collections::HashSet::new();
            for l in labels {
                if !seen.insert(l) {
                    return Err(err(
                        ErrorKind::InvalidConfig,
                        format!("body binding: {dir} channel {l:?} is listed twice"),
                    ));
                }
            }
        }
        for (label, sel) in &self.map {
            if sel.is_empty() {
                return Err(err(
                    ErrorKind::InvalidConfig,
                    format!(
                        "body binding: the selector of {label:?} names no node set, attribute or node"
                    ),
                ));
            }
            if sel.attribute.is_some() && sel.values.is_empty() {
                return Err(err(
                    ErrorKind::InvalidConfig,
                    format!(
                        "body binding: the selector of {label:?} names an attribute but no values"
                    ),
                ));
            }
            if !self.inputs.contains(label) && !self.outputs.contains(label) {
                return Err(err(
                    ErrorKind::InvalidConfig,
                    format!("body binding: {label:?} is not one of the body's channels"),
                ));
            }
        }
        if self.inputs.is_empty() && self.outputs.is_empty() {
            return Err(err(
                ErrorKind::InvalidConfig,
                "body binding has no channels (give inputs/outputs or an embodiment graph)",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn graph_io_gives_ordered_neural_names() {
        let g = json!({"profile_id": "celegans", "io": {
            "sensors": [{"name": "celegans_s_00_touch"}],
            "output_names": ["celegans_o_000_MDL01", "celegans_o_001_MDL02"]}});
        let (p, s, o) = labels_from_graph(&g).unwrap();
        assert_eq!(p.as_deref(), Some("celegans"));
        assert_eq!(s, vec!["celegans_s_00_touch"]);
        assert_eq!(o, vec!["MDL01", "MDL02"]);
        let fly = json!({"io": {"sensors": [{"name": "dros_s_00"}], "output_names": ["dros_o_000_7"],
                         "neural_sensory_names": ["11"], "neural_output_names": ["7"]}});
        let (_, s, o) = labels_from_graph(&fly).unwrap();
        assert_eq!((s, o), (vec!["11".to_string()], vec!["7".to_string()]));
    }

    #[test]
    fn selectors_must_name_a_channel() {
        let v = json!({"inputs": ["a"], "outputs": ["b"], "map": {"c": {"node_set": "x"}}});
        assert!(BodyBinding::from_value(&v, &|g| Ok(PathBuf::from(g))).is_err());
        let v = json!({"inputs": ["a"], "map": {"a": {"attribute": "mtype"}}});
        assert!(BodyBinding::from_value(&v, &|g| Ok(PathBuf::from(g))).is_err());
        let v = json!({"inputs": ["a"], "outputs": ["b"], "map": {"a": {"node_set": "x"}}});
        let b = BodyBinding::from_value(&v, &|g| Ok(PathBuf::from(g))).unwrap();
        assert_eq!(b.output_weight, 1.0);
        assert!(b.match_attributes.contains(&"cell_type".to_string()));
    }
}
