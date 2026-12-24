// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The published JSON Schema of [`ExperimentSpec`] and a checker for the
//! keywords it uses, so every spec is validated against the very schema
//! that forms and models are given.

use crate::spec::ExperimentSpec;
use serde_json::{Map, Value};
use std::sync::OnceLock;

/// The experiment JSON Schema (draft 2020-12) with units, limits and UI
/// hints.
pub fn experiment_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let mut schema = schemars::schema_for!(ExperimentSpec).to_value();
        if let Some(object) = schema.as_object_mut() {
            object.insert(
                "$id".into(),
                Value::String("https://neuralmimicry.ai/schemas/aarnn/experiment/v1.json".into()),
            );
        }
        schema
    })
}

/// The form layout: groups in order and the top-level blocks in each,
/// read from the schema's hints.
pub fn form_layout() -> Value {
    let schema = experiment_schema();
    let mut groups: Vec<(u64, String, Vec<Value>)> = Vec::new();
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            let group = property
                .get("group")
                .and_then(Value::as_str)
                .unwrap_or("Setup")
                .to_string();
            let order = property
                .get("group_order")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let entry = serde_json::json!({
                "block": name,
                "ui_element": property.get("ui_element").cloned().unwrap_or(Value::Null),
                "description": property.get("description").cloned().unwrap_or(Value::Null),
            });
            match groups.iter_mut().find(|(_, g, _)| *g == group) {
                Some((_, _, blocks)) => blocks.push(entry),
                None => groups.push((order, group, vec![entry])),
            }
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    Value::Array(
        groups
            .into_iter()
            .map(|(order, group, blocks)| {
                serde_json::json!({"group": group, "group_order": order, "blocks": blocks})
            })
            .collect(),
    )
}

/// One schema violation.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaViolation {
    /// JSON pointer into the instance.
    pub path: String,
    /// The keyword that failed (`minimum`, `maxItems`, ...).
    pub keyword: &'static str,
    pub message: String,
}

/// Checks `instance` against `schema` for the keywords schemars emits:
/// `$ref`, `anyOf`, `oneOf`, `allOf`, `type`, `const`, `enum`,
/// `properties`, `required`, `additionalProperties`, `items`, `minimum`,
/// `maximum`, `minItems`, `maxItems`, `minLength`, `maxLength`.
pub fn check(schema: &Value, instance: &Value) -> Vec<SchemaViolation> {
    let mut out = Vec::new();
    let root = schema;
    check_at(root, schema, instance, "", &mut out, 0);
    out
}

fn type_matches(kind: &str, instance: &Value) -> bool {
    match kind {
        "null" => instance.is_null(),
        "boolean" => instance.is_boolean(),
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "number" => instance.is_number(),
        "integer" => {
            instance.is_i64()
                || instance.is_u64()
                || instance.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        _ => true,
    }
}

fn check_at(
    root: &Value,
    schema: &Value,
    instance: &Value,
    path: &str,
    out: &mut Vec<SchemaViolation>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let Some(object) = schema.as_object() else {
        return;
    };
    if let Some(target) = object
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer))
    {
        check_at(root, target, instance, path, out, depth + 1);
    }
    let mut push = |keyword: &'static str, message: String| {
        out.push(SchemaViolation {
            path: if path.is_empty() {
                "/".into()
            } else {
                path.into()
            },
            keyword,
            message,
        })
    };

    if let Some(kind) = object.get("type") {
        let ok = match kind {
            Value::String(k) => type_matches(k, instance),
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|k| type_matches(k, instance)),
            _ => true,
        };
        if !ok {
            push("type", format!("expected {kind}"));
            return;
        }
    }
    if let Some(expected) = object.get("const")
        && expected != instance
    {
        push("const", format!("expected {expected}"));
        return;
    }
    if let Some(Value::Array(options)) = object.get("enum")
        && !options.contains(instance)
    {
        push(
            "enum",
            format!("expected one of {}", Value::Array(options.clone())),
        );
        return;
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = object.get(key) {
            let mut best: Option<Vec<SchemaViolation>> = None;
            for branch in branches {
                let mut trial = Vec::new();
                check_at(root, branch, instance, path, &mut trial, depth + 1);
                if trial.is_empty() {
                    best = Some(Vec::new());
                    break;
                }
                // Prefer the branch whose tag matched (errors deeper than
                // the branch root), so messages point at the real field.
                let deeper = trial.iter().all(|v| v.path != path && v.keyword != "const");
                if best.is_none() || deeper {
                    best = Some(trial);
                }
            }
            if let Some(errors) = best {
                out.extend(errors);
            }
        }
    }
    if let Some(Value::Array(all)) = object.get("allOf") {
        for branch in all {
            check_at(root, branch, instance, path, out, depth + 1);
        }
    }
    if let Some(number) = instance.as_f64() {
        if let Some(min) = object.get("minimum").and_then(Value::as_f64)
            && number < min
        {
            out.push(violation(
                path,
                "minimum",
                format!("{number} is below the minimum {min}"),
            ));
        }
        if let Some(max) = object.get("maximum").and_then(Value::as_f64)
            && number > max
        {
            out.push(violation(
                path,
                "maximum",
                format!("{number} is above the maximum {max}"),
            ));
        }
    }
    if let Some(text) = instance.as_str() {
        let len = text.chars().count() as u64;
        if let Some(min) = object.get("minLength").and_then(Value::as_u64)
            && len < min
        {
            out.push(violation(
                path,
                "minLength",
                format!("needs at least {min} characters"),
            ));
        }
        if let Some(max) = object.get("maxLength").and_then(Value::as_u64)
            && len > max
        {
            out.push(violation(
                path,
                "maxLength",
                format!("allows at most {max} characters"),
            ));
        }
    }
    if let Some(items) = instance.as_array() {
        let len = items.len() as u64;
        if let Some(min) = object.get("minItems").and_then(Value::as_u64)
            && len < min
        {
            out.push(violation(
                path,
                "minItems",
                format!("needs at least {min} entries"),
            ));
        }
        if let Some(max) = object.get("maxItems").and_then(Value::as_u64)
            && len > max
        {
            out.push(violation(
                path,
                "maxItems",
                format!("allows at most {max} entries"),
            ));
        }
        if let Some(item_schema) = object.get("items") {
            for (index, item) in items.iter().enumerate() {
                check_at(
                    root,
                    item_schema,
                    item,
                    &format!("{path}/{index}"),
                    out,
                    depth + 1,
                );
            }
        }
    }
    if let Some(map) = instance.as_object() {
        check_object(root, object, map, path, out, depth);
    }
}

fn check_object(
    root: &Value,
    schema: &Map<String, Value>,
    map: &Map<String, Value>,
    path: &str,
    out: &mut Vec<SchemaViolation>,
    depth: usize,
) {
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(Value::Array(required)) = schema.get("required") {
        for name in required.iter().filter_map(Value::as_str) {
            if !map.contains_key(name) {
                out.push(violation(path, "required", format!("`{name}` is required")));
            }
        }
    }
    for (key, value) in map {
        let child = format!("{path}/{}", crate::scan::escape_pointer(key));
        match properties.and_then(|p| p.get(key)) {
            Some(property) => check_at(root, property, value, &child, out, depth + 1),
            None => match schema.get("additionalProperties") {
                Some(Value::Bool(false)) => {
                    // Internally tagged enums list their tag in a sibling
                    // branch; the serde layer already rejects real unknowns.
                    if !(key == "type" || key == "kind") || properties.is_none() {
                        out.push(violation(
                            &child,
                            "additionalProperties",
                            format!("unknown field `{key}`"),
                        ));
                    }
                }
                Some(additional @ Value::Object(_)) => {
                    check_at(root, additional, value, &child, out, depth + 1)
                }
                _ => {}
            },
        }
    }
}

fn violation(path: &str, keyword: &'static str, message: String) -> SchemaViolation {
    SchemaViolation {
        path: if path.is_empty() {
            "/".into()
        } else {
            path.into()
        },
        keyword,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schema_carries_hints_and_limits() {
        let schema = experiment_schema();
        let text = schema.to_string();
        assert!(text.contains("float_parameter_sweep"));
        assert!(text.contains("\"units\":\"nA\""));
        assert!(text.contains("reference_types"));
        assert_eq!(
            schema["$id"],
            json!("https://neuralmimicry.ai/schemas/aarnn/experiment/v1.json")
        );
        let layout = form_layout();
        assert_eq!(layout[0]["group"], json!("Setup"));
    }

    #[test]
    fn checker_reports_ranges_inside_scan_lists() {
        let schema = experiment_schema();
        let spec = json!({
            "info": {"title": "t"},
            "initialise": {
                "network": {"kind": "template", "template": "single_cell"},
                "duration_ms": [100, 0]
            },
            "stimuli": {
                "step": {
                    "type": "constant_current",
                    "delivery": {"targeted": "all", "timestamps": "t0", "duration_ms": 10},
                    "amplitude_na": 500
                }
            }
        });
        let violations = check(schema, &spec);
        let paths: Vec<_> = violations.iter().map(|v| v.path.as_str()).collect();
        assert!(
            paths.contains(&"/initialise/duration_ms/1"),
            "{violations:?}"
        );
        assert!(
            paths.contains(&"/stimuli/step/amplitude_na"),
            "{violations:?}"
        );
    }
}
