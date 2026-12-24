// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Expanding a campaign into runs, and stable digests.

use crate::scan::{self, ExpansionError, ScanAxis};
use crate::spec::ExperimentSpec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// One run of a campaign: every scan collapsed to one value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExpandedRun {
    pub index: u32,
    /// Scan axis pointer -> the value this run takes.
    pub coordinates: BTreeMap<String, Value>,
    pub spec: ExperimentSpec,
    /// SHA-256 of the run's canonical spec.
    pub digest: String,
}

/// All runs of a campaign, in grid (row-major) or coupled order.
pub fn expand(spec: &ExperimentSpec, max_runs: usize) -> Result<Vec<ExpandedRun>, ExpansionError> {
    let axes: Vec<ScanAxis> = scan::axes(spec);
    let count = scan::run_count(&axes, spec.scan_type)?;
    if count > max_runs as u128 {
        return Err(ExpansionError::TooManyRuns {
            runs: count,
            max: max_runs,
        });
    }
    let mut runs = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let mut run = spec.clone();
        let coordinates = scan::select(&mut run, &scan::axis_indices(&axes, spec.scan_type, index));
        let digest = digest_of(&run);
        runs.push(ExpandedRun {
            index: index as u32,
            coordinates,
            spec: run,
            digest,
        });
    }
    Ok(runs)
}

/// Bytes of a value's JSON without building the text. Stops counting (and
/// reports `limit + 1`) once `limit` is passed, so a huge value costs no
/// more than the limit.
pub fn json_len_capped(value: &Value, limit: usize) -> usize {
    struct Counter {
        bytes: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.bytes += buf.len();
            if self.bytes > self.limit {
                // Abort serialisation: the caller only needs "too large".
                return Err(std::io::Error::other("limit"));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { bytes: 0, limit };
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.bytes,
        Err(_) => limit.saturating_add(1),
    }
}

/// JSON with object keys sorted at every level, so equal values give equal
/// bytes whatever the map implementation.
pub fn canonical_json(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                let mut out = serde_json::Map::new();
                for (key, value) in entries {
                    out.insert(key.clone(), sorted(value));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    // With serde_json's `preserve_order` feature the map keeps insertion
    // order, which `sorted` made canonical; without it, maps sort anyway.
    serde_json::to_string(&sorted(value)).unwrap_or_default()
}

/// `sha256:<hex>` of a value's canonical JSON.
pub fn digest_value(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json(value).as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// `sha256:<hex>` of a serialisable value's canonical JSON.
pub fn digest_of<T: Serialize>(value: &T) -> String {
    digest_value(&serde_json::to_value(value).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_ignores_key_order() {
        let a = json!({"b": 1, "a": {"y": 2, "x": [1, {"q": 1, "p": 2}]}});
        let b = json!({"a": {"x": [1, {"p": 2, "q": 1}], "y": 2}, "b": 1});
        assert_eq!(digest_value(&a), digest_value(&b));
    }

    #[test]
    fn expansion_collapses_every_scan() {
        let example = crate::library::examples()
            .into_iter()
            .find(|e| e.id == "fly_sugar_mn9")
            .unwrap();
        let runs = expand(&example.spec, 16).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(
            runs[1].coordinates["/stimuli/sugar_drive/rate_hz"],
            json!(150.0)
        );
        assert!(crate::scan::axes(&runs[1].spec).is_empty());
        assert_ne!(runs[0].digest, runs[1].digest);
    }
}
