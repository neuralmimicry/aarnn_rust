// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! UI hints written into the JSON Schema.
//!
//! The keywords follow the ones OBI's public schemas use (`ui_element`,
//! `units`, `group`, `group_order`, `parameter_order_priority`,
//! `reference_types`), so a single schema-driven form renderer can draw both
//! OBI-derived and AARNN forms. Every numeric field also carries standard
//! JSON Schema `minimum` / `maximum` taken from [`crate::limits`].
//!
//! Element names used here:
//!
//! | `ui_element` | Value shape |
//! |---|---|
//! | `block_info`, `block_single`, `block_dictionary`, `block_list` | block containers |
//! | `float_parameter_sweep`, `int_parameter_sweep` | a number, or a list of numbers (a scan axis) |
//! | `float_input`, `int_input`, `boolean_input`, `string_input`, `text_area` | one value |
//! | `string_selection` | one of an enum |
//! | `string_list_input`, `float_list_input`, `neuron_ids` | lists |
//! | `reference` | the name of an element in another block (`reference_types` says which) |
//! | `network_selector` | an AARNN network reference |
//! | `property_filter`, `neuron_set_combination`, `spike_train_list` | composite editors |

use crate::limits::Limit;
use schemars::Schema;
use serde_json::{Value, json};

fn is_numeric(value: &Value) -> bool {
    match value.get("type") {
        Some(Value::String(kind)) => kind == "number" || kind == "integer",
        Some(Value::Array(kinds)) => kinds
            .iter()
            .any(|kind| kind == "number" || kind == "integer"),
        _ => false,
    }
}

/// Writes `minimum` / `maximum` into every numeric sub-schema reachable
/// through `anyOf`, `oneOf` and `items` (scan lists and optionals).
fn apply_range(value: &mut Value, limit: Limit) {
    if is_numeric(value)
        && let Some(object) = value.as_object_mut()
    {
        object.insert("minimum".into(), json!(limit.min));
        object.insert("maximum".into(), json!(limit.max));
    }
    if let Some(object) = value.as_object_mut() {
        for key in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get_mut(key) {
                for branch in branches {
                    apply_range(branch, limit);
                }
            }
        }
        if let Some(items) = object.get_mut("items") {
            apply_range(items, limit);
        }
    }
}

fn hint(schema: &mut Schema, entries: &[(&str, Value)]) {
    if let Some(object) = schema.as_object_mut() {
        for (key, value) in entries {
            object.insert((*key).to_string(), value.clone());
        }
    }
}

fn ranged(schema: &mut Schema, limit: Limit) {
    if let Some(object) = schema.as_object_mut() {
        let mut value = Value::Object(std::mem::take(object));
        apply_range(&mut value, limit);
        if let Value::Object(map) = value {
            *object = map;
        }
    }
}

/// A float scan axis (`Scan<f64>`, optionally inside `Option`).
pub fn sweep(schema: &mut Schema, limit: Limit, units: &str) {
    ranged(schema, limit);
    hint(
        schema,
        &[
            ("ui_element", json!("float_parameter_sweep")),
            ("units", json!(units)),
        ],
    );
}

/// An integer scan axis.
pub fn isweep(schema: &mut Schema, limit: Limit, units: &str) {
    ranged(schema, limit);
    hint(
        schema,
        &[
            ("ui_element", json!("int_parameter_sweep")),
            ("units", json!(units)),
        ],
    );
}

/// One float value (never scanned).
pub fn float(schema: &mut Schema, limit: Limit, units: &str) {
    ranged(schema, limit);
    hint(
        schema,
        &[
            ("ui_element", json!("float_input")),
            ("units", json!(units)),
        ],
    );
}

/// One integer value (never scanned).
pub fn int(schema: &mut Schema, limit: Limit, units: &str) {
    ranged(schema, limit);
    hint(
        schema,
        &[("ui_element", json!("int_input")), ("units", json!(units))],
    );
}

/// A list of floats (explicit times).
pub fn float_list(schema: &mut Schema, limit: Limit, units: &str) {
    ranged(schema, limit);
    hint(
        schema,
        &[
            ("ui_element", json!("float_list_input")),
            ("units", json!(units)),
        ],
    );
}

/// The name of an element in another block.
pub fn reference(schema: &mut Schema, block: &str) {
    hint(
        schema,
        &[
            ("ui_element", json!("reference")),
            ("reference_types", json!([block])),
        ],
    );
}

/// Any other element kind.
pub fn element(schema: &mut Schema, ui_element: &str) {
    hint(schema, &[("ui_element", json!(ui_element))]);
}

/// A block container: `block_single`, `block_dictionary`, `block_list` or
/// `block_info`, its group and the group's position in the form.
pub fn block(schema: &mut Schema, ui_element: &str, group: &str, group_order: u32) {
    hint(
        schema,
        &[
            ("ui_element", json!(ui_element)),
            ("group", json!(group)),
            ("group_order", json!(group_order)),
        ],
    );
}

/// Position of a parameter within its element (higher first, as in OBI).
pub fn priority(schema: &mut Schema, value: u32) {
    hint(schema, &[("parameter_order_priority", json!(value))]);
}

/// Schema transforms for `#[schemars(transform = ...)]`, so each field
/// states its limit, units and element in one short attribute.
macro_rules! h_sweep {
    ($limit:ident, $units:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::sweep(s, $crate::limits::$limit, $units)
    };
}
macro_rules! h_isweep {
    ($limit:ident, $units:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::isweep(s, $crate::limits::$limit, $units)
    };
}
macro_rules! h_float {
    ($limit:ident, $units:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::float(s, $crate::limits::$limit, $units)
    };
}
macro_rules! h_int {
    ($limit:ident, $units:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::int(s, $crate::limits::$limit, $units)
    };
}
macro_rules! h_floats {
    ($limit:ident, $units:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::float_list(s, $crate::limits::$limit, $units)
    };
}
macro_rules! h_ref {
    ($block:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::reference(s, $block)
    };
}
macro_rules! h_elem {
    ($element:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::element(s, $element)
    };
}
macro_rules! h_block {
    ($element:literal, $group:literal, $order:literal) => {
        |s: &mut ::schemars::Schema| $crate::ui::block(s, $element, $group, $order)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_reaches_scan_branches_and_optionals() {
        let mut schema: Schema = json!({
            "anyOf": [
                {"anyOf": [{"type": "number"}, {"type": "array", "items": {"type": "number"}}]},
                {"type": "null"}
            ]
        })
        .try_into()
        .unwrap();
        sweep(&mut schema, Limit::new(1.0, 2.0), "ms");
        let value = schema.as_value();
        assert_eq!(value["anyOf"][0]["anyOf"][0]["minimum"], json!(1.0));
        assert_eq!(
            value["anyOf"][0]["anyOf"][1]["items"]["maximum"],
            json!(2.0)
        );
        assert_eq!(value["units"], json!("ms"));
        assert!(value["anyOf"][1].get("minimum").is_none());
    }
}
