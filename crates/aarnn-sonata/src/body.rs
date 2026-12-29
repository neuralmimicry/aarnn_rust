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
/// is the left cells of the `leg` node set, and
/// `{"where": {"cell_sub_class": ["fl"], "side": ["left"]}}` the cells whose
/// `cell_sub_class` is `fl` and whose `side` is `left`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Selector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_set: Option<String>,
    /// Node attribute (CSV columns included) compared with `values`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// Further attribute conditions, all of which must hold: attribute ->
    /// accepted values (any one of them).
    #[serde(default, rename = "where", skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, Vec<String>>,
    /// Nodes as `"population:node_id"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

impl Selector {
    pub fn is_empty(&self) -> bool {
        self.node_set.is_none()
            && self.attribute.is_none()
            && self.conditions.is_empty()
            && self.nodes.is_empty()
    }

    /// Every (attribute, accepted values) condition: `attribute`/`values`
    /// first, then `where`.
    pub fn attribute_conditions(&self) -> Vec<(&str, &[String])> {
        let mut out: Vec<(&str, &[String])> = Vec::new();
        if let Some(a) = &self.attribute {
            out.push((a.as_str(), self.values.as_slice()));
        }
        for (a, v) in &self.conditions {
            out.push((a.as_str(), v.as_slice()));
        }
        out
    }

    /// Short description for the report.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(s) = &self.node_set {
            parts.push(format!("node set {s}"));
        }
        for (a, v) in self.attribute_conditions() {
            parts.push(format!("{a} in {v:?}"));
        }
        if !self.nodes.is_empty() {
            parts.push(format!("{} listed nodes", self.nodes.len()));
        }
        parts.join(" and ")
    }
}

/// Body channels the circuit has no cells for (a sense organ that is not
/// in the connectome, or a device with no organ at all), kept as a named
/// virtual sensory population so the body's channel list stays whole. The
/// channels are the body's sensory neurons; without `targets` they project
/// onto nothing, and the mapping report lists them as virtual rather than
/// matched. With `targets`, each channel reaches those real cells at the
/// stimulus weight, which the report records as a virtual projection, not
/// as connectome data.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VirtualPopulation {
    pub name: String,
    /// Why the circuit has no cells for these channels.
    pub reason: String,
    /// Sensory channel labels of the population.
    pub channels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Selector>,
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
    /// Channel groups for the coverage report (group name -> labels).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, Vec<String>>,
    /// Sensory channels with no counterpart cells in the circuit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub virtual_populations: Vec<VirtualPopulation>,
    /// Free-form provenance (generator, sources, rules), copied into the
    /// mapping report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Value>,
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
            groups: BTreeMap::new(),
            virtual_populations: Vec::new(),
            provenance: None,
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
        let mut virtual_seen = std::collections::HashSet::new();
        for vp in &self.virtual_populations {
            for l in &vp.channels {
                if !self.inputs.contains(l) {
                    return Err(err(
                        ErrorKind::InvalidConfig,
                        format!(
                            "body binding: virtual population {:?} lists {l:?}, which is not one of the body's sensory channels",
                            vp.name
                        ),
                    ));
                }
                if self.map.contains_key(l) || !virtual_seen.insert(l) {
                    return Err(err(
                        ErrorKind::InvalidConfig,
                        format!(
                            "body binding: {l:?} is in a virtual population and also has another binding"
                        ),
                    ));
                }
            }
            if let Some(t) = &vp.targets {
                Self::check_selector(&format!("virtual population {:?}", vp.name), t)?;
            }
        }
        for (group, labels) in &self.groups {
            if let Some(l) = labels
                .iter()
                .find(|l| !self.inputs.contains(l) && !self.outputs.contains(l))
            {
                return Err(err(
                    ErrorKind::InvalidConfig,
                    format!("body binding: group {group:?} lists {l:?}, which is not a channel"),
                ));
            }
        }
        for (label, sel) in &self.map {
            Self::check_selector(&format!("the selector of {label:?}"), sel)?;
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

    /// The virtual population a sensory channel belongs to.
    pub fn virtual_population(&self, label: &str) -> Option<&VirtualPopulation> {
        self.virtual_populations
            .iter()
            .find(|vp| vp.channels.iter().any(|c| c == label))
    }

    fn check_selector(what: &str, sel: &Selector) -> Result<()> {
        if sel.is_empty() {
            return Err(err(
                ErrorKind::InvalidConfig,
                format!("body binding: {what} names no node set, attribute or node"),
            ));
        }
        if sel.attribute.is_some() && sel.values.is_empty() {
            return Err(err(
                ErrorKind::InvalidConfig,
                format!("body binding: {what} names an attribute but no values"),
            ));
        }
        if let Some((a, _)) = sel.conditions.iter().find(|(_, v)| v.is_empty()) {
            return Err(err(
                ErrorKind::InvalidConfig,
                format!("body binding: {what} has a `where` condition on {a:?} with no values"),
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

    #[test]
    fn where_conditions_and_virtual_populations_are_checked() {
        let r = |v: serde_json::Value| BodyBinding::from_value(&v, &|g| Ok(PathBuf::from(g)));
        let b = r(json!({"inputs": ["eye0", "jo"], "outputs": ["m"],
            "map": {"m": {"where": {"cell_sub_class": ["fl"], "side": ["left"]}}},
            "virtual_populations": [{"name": "virtual_photoreceptors", "reason": "no R1-R6",
                                     "channels": ["eye0"]}],
            "groups": {"camera": ["eye0"], "legs": ["m"]}}))
        .unwrap();
        let sel = &b.map["m"];
        assert!(!sel.is_empty());
        assert_eq!(sel.attribute_conditions().len(), 2);
        assert_eq!(
            sel.describe(),
            "cell_sub_class in [\"fl\"] and side in [\"left\"]"
        );
        assert_eq!(
            b.virtual_population("eye0").map(|v| v.name.as_str()),
            Some("virtual_photoreceptors")
        );
        assert!(b.virtual_population("jo").is_none());
        // A `where` condition needs values.
        assert!(r(json!({"outputs": ["m"], "map": {"m": {"where": {"side": []}}}})).is_err());
        // A virtual channel is a sensory channel with no other binding.
        assert!(
            r(json!({"inputs": ["a"], "outputs": ["m"],
            "virtual_populations": [{"name": "v", "reason": "", "channels": ["m"]}]}))
            .is_err()
        );
        assert!(
            r(json!({"inputs": ["a"], "map": {"a": {"node_set": "x"}},
            "virtual_populations": [{"name": "v", "reason": "", "channels": ["a"]}]}))
            .is_err()
        );
        // Groups list channels.
        assert!(r(json!({"inputs": ["a"], "groups": {"g": ["zz"]}})).is_err());
    }
}
