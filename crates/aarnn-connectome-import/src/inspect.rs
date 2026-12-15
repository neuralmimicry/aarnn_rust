// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Read-only inspection of a feather table: schema, row count and the most
//! frequent values of chosen columns, optionally filtered by one column's
//! value. Used to learn a release's annotation vocabulary before writing a
//! selection rule.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use arrow_array::Array;
use arrow_array::cast::AsArray;
use arrow_schema::DataType;

use crate::feather;

/// Render one cell of any column as text (`None` for null).
pub fn cell_text(a: &dyn Array, i: usize) -> Option<String> {
    if a.is_null(i) {
        return None;
    }
    use arrow_array::types::*;
    Some(match a.data_type() {
        DataType::Utf8 => a.as_string::<i32>().value(i).to_string(),
        DataType::LargeUtf8 => a.as_string::<i64>().value(i).to_string(),
        DataType::Utf8View => a.as_string_view().value(i).to_string(),
        DataType::Boolean => a.as_boolean().value(i).to_string(),
        DataType::Int64 => a.as_primitive::<Int64Type>().value(i).to_string(),
        DataType::Int32 => a.as_primitive::<Int32Type>().value(i).to_string(),
        DataType::Int16 => a.as_primitive::<Int16Type>().value(i).to_string(),
        DataType::Int8 => a.as_primitive::<Int8Type>().value(i).to_string(),
        DataType::UInt64 => a.as_primitive::<UInt64Type>().value(i).to_string(),
        DataType::UInt32 => a.as_primitive::<UInt32Type>().value(i).to_string(),
        DataType::UInt16 => a.as_primitive::<UInt16Type>().value(i).to_string(),
        DataType::UInt8 => a.as_primitive::<UInt8Type>().value(i).to_string(),
        DataType::Float64 => a.as_primitive::<Float64Type>().value(i).to_string(),
        DataType::Float32 => a.as_primitive::<Float32Type>().value(i).to_string(),
        DataType::Dictionary(k, v) if **k == DataType::Int32 && **v == DataType::Utf8 => {
            let d = a.as_dictionary::<Int32Type>();
            let key = d.keys().value(i) as usize;
            d.values().as_string::<i32>().value(key).to_string()
        }
        DataType::Dictionary(k, v) if **k == DataType::Int8 && **v == DataType::Utf8 => {
            let d = a.as_dictionary::<Int8Type>();
            let key = d.keys().value(i) as usize;
            d.values().as_string::<i32>().value(key).to_string()
        }
        DataType::Dictionary(k, v) if **k == DataType::Int16 && **v == DataType::Utf8 => {
            let d = a.as_dictionary::<Int16Type>();
            let key = d.keys().value(i) as usize;
            d.values().as_string::<i32>().value(key).to_string()
        }
        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(_, _) => {
            let v = match a.data_type() {
                DataType::List(_) => a.as_list::<i32>().value(i),
                DataType::LargeList(_) => a.as_list::<i64>().value(i),
                _ => a.as_fixed_size_list().value(i),
            };
            let parts: Vec<String> = (0..v.len())
                .map(|j| cell_text(v.as_ref(), j).unwrap_or_else(|| "null".into()))
                .collect();
            format!("[{}]", parts.join(","))
        }
        t => format!("<{t}>"),
    })
}

/// Schema, rows and value counts. `filter` is `(column, value)`.
pub fn inspect(
    path: &Path,
    columns: &[String],
    filter: Option<(&str, &str)>,
    top: usize,
    joint: bool,
) -> Result<String> {
    let reader = feather::open(path)?;
    let schema = reader.schema();
    let mut out = String::new();
    writeln!(out, "file {}", path.display())?;
    for f in schema.fields() {
        writeln!(out, "  column {:?}: {}", f.name(), f.data_type())?;
    }
    let n_keys = if joint { 1 } else { columns.len() };
    let mut counts: Vec<HashMap<String, u64>> = vec![HashMap::new(); n_keys];
    let mut rows = 0u64;
    let mut kept = 0u64;
    for b in reader {
        let b = b?;
        rows += b.num_rows() as u64;
        let fcol = match filter {
            Some((c, _)) => Some(
                b.column_by_name(c)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("filter column {c:?} missing"))?,
            ),
            None => None,
        };
        let cols: Vec<_> = columns
            .iter()
            .map(|c| {
                b.column_by_name(c)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("column {c:?} missing"))
            })
            .collect::<Result<_>>()?;
        for i in 0..b.num_rows() {
            if let (Some(fc), Some((_, want))) = (&fcol, filter)
                && cell_text(fc.as_ref(), i).as_deref() != Some(want)
            {
                continue;
            }
            kept += 1;
            if joint {
                let v: Vec<String> = cols
                    .iter()
                    .map(|c| cell_text(c.as_ref(), i).unwrap_or_else(|| "<null>".into()))
                    .collect();
                *counts[0].entry(v.join(" | ")).or_default() += 1;
                continue;
            }
            for (k, c) in cols.iter().enumerate() {
                let v = cell_text(c.as_ref(), i).unwrap_or_else(|| "<null>".into());
                *counts[k].entry(v).or_default() += 1;
            }
        }
    }
    writeln!(out, "rows {rows}, matching filter {kept}")?;
    let names: Vec<String> = if joint {
        vec![columns.join(" | ")]
    } else {
        columns.to_vec()
    };
    for (k, c) in names.iter().enumerate() {
        let mut v: Vec<_> = counts[k].iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        writeln!(out, "column {c:?}: {} distinct", v.len())?;
        for (val, n) in v.into_iter().take(top) {
            writeln!(out, "  {n:>8}  {val}")?;
        }
    }
    Ok(out)
}
