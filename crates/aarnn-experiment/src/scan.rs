// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Scan values and campaign expansion.
//!
//! Any field typed [`Scan<T>`] holds either one value or a list. Each list is
//! an axis. A `grid` campaign runs the Cartesian product of all axes; a
//! `coupled` campaign zips them (all lists must have the same length). This
//! is the same model as OBI's grid and coupled scan generation, applied to
//! AARNN's own spec.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// One value, or a list of values that makes this field a scan axis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scan<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> Scan<T> {
    /// The first value: the value of a run after expansion, when every
    /// scan holds one value. `None` only for an empty list, which
    /// validation rejects.
    pub fn first(&self) -> Option<&T> {
        match self {
            Self::One(value) => Some(value),
            Self::Many(values) => values.first(),
        }
    }

    pub fn values(&self) -> Vec<&T> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values.iter().collect(),
        }
    }

    pub fn is_axis(&self) -> bool {
        matches!(self, Self::Many(_))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Copy + Default> Scan<T> {
    /// The run value of a numeric scan (the default for an empty list).
    pub fn get(&self) -> T {
        self.first().copied().unwrap_or_default()
    }
}

impl<T: Default> Default for Scan<T> {
    fn default() -> Self {
        Self::One(T::default())
    }
}

impl<T> From<T> for Scan<T> {
    fn from(value: T) -> Self {
        Self::One(value)
    }
}

impl<T: JsonSchema> JsonSchema for Scan<T> {
    fn schema_name() -> Cow<'static, str> {
        format!("Scan_{}", T::schema_name()).into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let item = generator.subschema_for::<T>();
        json_schema!({
            "anyOf": [
                item,
                {
                    "type": "array",
                    "items": item,
                    "minItems": 1,
                    "maxItems": crate::limits::MAX_SCAN_VALUES,
                }
            ]
        })
    }
}

/// How axes combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanType {
    /// Every combination of the listed values (Cartesian product).
    #[default]
    Grid,
    /// The n-th value of every list together; all lists have one length.
    Coupled,
}

/// A slot a scan expansion can read and collapse to one value.
pub trait ScanSlot {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn is_axis(&self) -> bool;
    fn value_json(&self, index: usize) -> Value;
    fn select(&mut self, index: usize);
}

impl<T: Clone + Serialize> ScanSlot for Scan<T> {
    fn len(&self) -> usize {
        Scan::len(self)
    }

    fn is_axis(&self) -> bool {
        Scan::is_axis(self)
    }

    fn value_json(&self, index: usize) -> Value {
        match self {
            Self::One(value) => serde_json::to_value(value).unwrap_or(Value::Null),
            Self::Many(values) => values
                .get(index)
                .and_then(|value| serde_json::to_value(value).ok())
                .unwrap_or(Value::Null),
        }
    }

    fn select(&mut self, index: usize) {
        if let Self::Many(values) = self
            && let Some(value) = values.get(index).cloned()
        {
            *self = Self::One(value);
        }
    }
}

/// A scan field found while walking a spec, with its JSON-pointer-like path.
pub struct ScanRef<'a> {
    pub path: String,
    pub slot: &'a mut dyn ScanSlot,
}

/// Walks a value and collects its scan fields in a fixed order.
pub trait CollectScans {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>);
}

impl<T: Clone + Serialize> CollectScans for Scan<T> {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        out.push(ScanRef {
            path: path.to_string(),
            slot: self,
        });
    }
}

impl<T: CollectScans> CollectScans for Option<T> {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        if let Some(value) = self {
            value.collect_scans(path, out);
        }
    }
}

impl<T: CollectScans> CollectScans for BTreeMap<String, T> {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        for (key, value) in self.iter_mut() {
            value.collect_scans(&format!("{path}/{}", escape_pointer(key)), out);
        }
    }
}

impl<T: CollectScans> CollectScans for Vec<T> {
    fn collect_scans<'a>(&'a mut self, path: &str, out: &mut Vec<ScanRef<'a>>) {
        for (index, value) in self.iter_mut().enumerate() {
            value.collect_scans(&format!("{path}/{index}"), out);
        }
    }
}

/// RFC 6901 escaping of one pointer segment.
pub fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// Implements [`CollectScans`] for a struct by listing its fields that are,
/// or contain, scans.
#[macro_export]
macro_rules! collect_scans_struct {
    ($ty:ty { $($field:ident),* $(,)? }) => {
        impl $crate::scan::CollectScans for $ty {
            #[allow(unused_variables)]
            fn collect_scans<'a>(
                &'a mut self,
                path: &str,
                out: &mut Vec<$crate::scan::ScanRef<'a>>,
            ) {
                $(
                    $crate::scan::CollectScans::collect_scans(
                        &mut self.$field,
                        &format!("{}/{}", path, stringify!($field)),
                        out,
                    );
                )*
            }
        }
    };
}

/// Implements [`CollectScans`] for a newtype-variant enum.
#[macro_export]
macro_rules! collect_scans_enum {
    ($ty:ty { $($variant:ident),* $(,)? }) => {
        impl $crate::scan::CollectScans for $ty {
            fn collect_scans<'a>(
                &'a mut self,
                path: &str,
                out: &mut Vec<$crate::scan::ScanRef<'a>>,
            ) {
                match self {
                    $( Self::$variant(inner) => $crate::scan::CollectScans::collect_scans(inner, path, out), )*
                }
            }
        }
    };
}

/// One scan axis of a campaign.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScanAxis {
    /// JSON pointer of the field, e.g. `/stimuli/sugar_drive/rate_hz`.
    pub path: String,
    pub values: Vec<Value>,
}

/// Errors expanding a campaign.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
pub enum ExpansionError {
    #[error("the campaign expands to {runs} runs, more than the limit of {max}")]
    TooManyRuns { runs: u128, max: usize },
    #[error("a coupled scan needs lists of one length; found {lengths:?}")]
    CoupledLengthMismatch { lengths: BTreeMap<String, usize> },
    #[error("the scan list at {path} is empty")]
    EmptyAxis { path: String },
}

/// The axes of `value`, in walk order.
pub fn axes<T: CollectScans + Clone>(value: &T) -> Vec<ScanAxis> {
    let mut copy = value.clone();
    let mut refs = Vec::new();
    copy.collect_scans("", &mut refs);
    refs.into_iter()
        .filter(|scan| scan.slot.is_axis())
        .map(|scan| ScanAxis {
            values: (0..scan.slot.len())
                .map(|index| scan.slot.value_json(index))
                .collect(),
            path: scan.path,
        })
        .collect()
}

/// Number of runs a campaign expands to (`u128` so an overflowing product
/// is reported, not wrapped).
pub fn run_count(axes: &[ScanAxis], scan_type: ScanType) -> Result<u128, ExpansionError> {
    if let Some(empty) = axes.iter().find(|axis| axis.values.is_empty()) {
        return Err(ExpansionError::EmptyAxis {
            path: empty.path.clone(),
        });
    }
    match scan_type {
        ScanType::Grid => Ok(axes.iter().fold(1u128, |product, axis| {
            product.saturating_mul(axis.values.len() as u128)
        })),
        ScanType::Coupled => {
            let lengths: BTreeMap<String, usize> = axes
                .iter()
                .map(|axis| (axis.path.clone(), axis.values.len()))
                .collect();
            let mut distinct = lengths.values().copied().collect::<Vec<_>>();
            distinct.sort_unstable();
            distinct.dedup();
            match distinct.as_slice() {
                [] => Ok(1),
                [one] => Ok(*one as u128),
                _ => Err(ExpansionError::CoupledLengthMismatch { lengths }),
            }
        }
    }
}

/// The index each axis takes in run `run` (row-major: the last axis varies
/// fastest, as in OBI's grid generation).
pub fn axis_indices(axes: &[ScanAxis], scan_type: ScanType, run: usize) -> Vec<usize> {
    match scan_type {
        ScanType::Coupled => vec![run; axes.len()],
        ScanType::Grid => {
            let mut indices = vec![0; axes.len()];
            let mut rest = run;
            for (slot, axis) in indices.iter_mut().zip(axes.iter()).rev() {
                let len = axis.values.len().max(1);
                *slot = rest % len;
                rest /= len;
            }
            indices
        }
    }
}

/// Collapses every axis of `value` to the indices given (one per axis, in
/// [`axes`] order) and returns the chosen coordinates.
pub fn select<T: CollectScans>(value: &mut T, indices: &[usize]) -> BTreeMap<String, Value> {
    let mut refs = Vec::new();
    value.collect_scans("", &mut refs);
    let mut coordinates = BTreeMap::new();
    let mut axis = 0usize;
    for scan in refs {
        if !scan.slot.is_axis() {
            continue;
        }
        let index = indices.get(axis).copied().unwrap_or(0);
        coordinates.insert(scan.path.clone(), scan.slot.value_json(index));
        scan.slot.select(index);
        axis += 1;
    }
    coordinates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Default, Serialize)]
    struct Probe {
        a: Scan<f64>,
        b: Scan<u32>,
        c: Option<Scan<f64>>,
    }
    crate::collect_scans_struct!(Probe { a, b, c });

    #[test]
    fn grid_is_row_major_with_last_axis_fastest() {
        let probe = Probe {
            a: Scan::Many(vec![1.0, 2.0]),
            b: Scan::Many(vec![10, 20, 30]),
            c: None,
        };
        let axes = axes(&probe);
        assert_eq!(axes.len(), 2);
        assert_eq!(run_count(&axes, ScanType::Grid).unwrap(), 6);
        assert_eq!(axis_indices(&axes, ScanType::Grid, 0), vec![0, 0]);
        assert_eq!(axis_indices(&axes, ScanType::Grid, 1), vec![0, 1]);
        assert_eq!(axis_indices(&axes, ScanType::Grid, 3), vec![1, 0]);
        let mut run = probe.clone();
        let coordinates = select(&mut run, &axis_indices(&axes, ScanType::Grid, 5));
        assert_eq!(run.a, Scan::One(2.0));
        assert_eq!(run.b, Scan::One(30));
        assert_eq!(coordinates["/a"], serde_json::json!(2.0));
        assert_eq!(coordinates["/b"], serde_json::json!(30));
    }

    #[test]
    fn coupled_requires_equal_lengths() {
        let probe = Probe {
            a: Scan::Many(vec![1.0, 2.0]),
            b: Scan::Many(vec![10, 20, 30]),
            c: Some(Scan::One(5.0)),
        };
        assert!(matches!(
            run_count(&axes(&probe), ScanType::Coupled),
            Err(ExpansionError::CoupledLengthMismatch { .. })
        ));
        let probe = Probe {
            a: Scan::Many(vec![1.0, 2.0]),
            b: Scan::Many(vec![10, 20]),
            c: Some(Scan::Many(vec![7.0, 8.0])),
        };
        let axes = axes(&probe);
        assert_eq!(run_count(&axes, ScanType::Coupled).unwrap(), 2);
        let mut run = probe.clone();
        select(&mut run, &axis_indices(&axes, ScanType::Coupled, 1));
        assert_eq!(
            (run.a, run.b, run.c),
            (Scan::One(2.0), Scan::One(20), Some(Scan::One(8.0)))
        );
    }

    #[test]
    fn no_axes_is_one_run() {
        let probe = Probe::default();
        assert_eq!(run_count(&axes(&probe), ScanType::Grid).unwrap(), 1);
        assert_eq!(run_count(&axes(&probe), ScanType::Coupled).unwrap(), 1);
    }

    #[test]
    fn scan_serialises_untagged() {
        let one: Scan<f64> = serde_json::from_str("2.5").unwrap();
        let many: Scan<f64> = serde_json::from_str("[1, 2]").unwrap();
        assert_eq!(one, Scan::One(2.5));
        assert_eq!(many, Scan::Many(vec![1.0, 2.0]));
        assert_eq!(serde_json::to_string(&many).unwrap(), "[1.0,2.0]");
    }
}
