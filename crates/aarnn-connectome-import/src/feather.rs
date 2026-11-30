// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Arrow feather (IPC file format, v2) reading.
//!
//! Feather v2 is the Arrow IPC file format, optionally with LZ4-frame or ZSTD
//! buffer compression (both decoders are enabled). Batches are read one at a
//! time so a 13.6 M-row edge list is never held as Arrow buffers all at once.
//!
//! String columns are accepted as `Utf8`, `LargeUtf8`, `Utf8View` or a
//! dictionary of `Utf8` with `Int32` keys (how R writes factors). A null or
//! empty string is a missing value. Numeric columns are accepted as any
//! integer or float type and read as `f64` (or `i64` for exact integers).

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use arrow_array::cast::AsArray;
use arrow_array::types::{
    Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type,
    UInt32Type, UInt64Type,
};
use arrow_array::{Array, ArrayRef, RecordBatch};
use arrow_ipc::reader::FileReader;
use arrow_schema::DataType;
use sha2::{Digest, Sha256};

/// Open a feather v2 / Arrow IPC file for batch-wise reading.
pub fn open(path: &Path) -> Result<FileReader<BufReader<File>>> {
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    FileReader::try_new(BufReader::new(f), None)
        .with_context(|| format!("{} is not an Arrow IPC (feather v2) file", path.display()))
}

/// Visit every record batch of a feather file in order.
pub fn for_each_batch(path: &Path, mut f: impl FnMut(&RecordBatch) -> Result<()>) -> Result<u64> {
    let reader = open(path)?;
    let mut rows = 0u64;
    for b in reader {
        let b = b.with_context(|| format!("read batch of {}", path.display()))?;
        rows += b.num_rows() as u64;
        f(&b)?;
    }
    Ok(rows)
}

fn column<'a>(batch: &'a RecordBatch, name: &str) -> Result<&'a ArrayRef> {
    batch.column_by_name(name).with_context(|| {
        let have: Vec<String> = batch
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect();
        format!("column {name:?} missing (columns: {})", have.join(", "))
    })
}

/// A string column of one batch, decoded to owned optional strings.
pub fn strings(batch: &RecordBatch, name: &str) -> Result<Vec<Option<String>>> {
    let a = column(batch, name)?;
    let norm = |s: Option<&str>| s.filter(|x| !x.is_empty()).map(str::to_string);
    Ok(match a.data_type() {
        DataType::Utf8 => a.as_string::<i32>().iter().map(norm).collect(),
        DataType::LargeUtf8 => a.as_string::<i64>().iter().map(norm).collect(),
        DataType::Utf8View => a.as_string_view().iter().map(norm).collect(),
        DataType::Dictionary(k, v) if **k == DataType::Int32 && **v == DataType::Utf8 => {
            let d = a.as_dictionary::<Int32Type>();
            let values = d.values().as_string::<i32>();
            d.keys()
                .iter()
                .map(|k| k.and_then(|k| norm(Some(values.value(k as usize)))))
                .collect()
        }
        t => bail!("column {name:?} has type {t}; a string column was expected"),
    })
}

/// A string column of one batch, visited without allocation per value.
pub fn visit_strings(
    batch: &RecordBatch,
    name: &str,
    mut f: impl FnMut(usize, Option<&str>) -> Result<()>,
) -> Result<()> {
    let a = column(batch, name)?;
    match a.data_type() {
        DataType::Utf8 => {
            for (i, s) in a.as_string::<i32>().iter().enumerate() {
                f(i, s)?;
            }
        }
        DataType::LargeUtf8 => {
            for (i, s) in a.as_string::<i64>().iter().enumerate() {
                f(i, s)?;
            }
        }
        DataType::Utf8View => {
            for (i, s) in a.as_string_view().iter().enumerate() {
                f(i, s)?;
            }
        }
        t => bail!("column {name:?} has type {t}; a string column was expected"),
    }
    Ok(())
}

macro_rules! numeric {
    ($a:expr, $out:ty, $($dt:pat => $t:ty),* $(,)?) => {
        match $a.data_type() {
            $($dt => $a.as_primitive::<$t>().iter().map(|x| x.map(|v| v as $out)).collect(),)*
            t => bail!("column has type {t}; a numeric column was expected"),
        }
    };
}

/// A numeric column of one batch as `f64` (nulls stay `None`).
pub fn floats(batch: &RecordBatch, name: &str) -> Result<Vec<Option<f64>>> {
    let a = column(batch, name)?;
    let v: Vec<Option<f64>> = numeric!(a, f64,
        DataType::Float64 => Float64Type, DataType::Float32 => Float32Type,
        DataType::Int64 => Int64Type, DataType::Int32 => Int32Type,
        DataType::Int16 => Int16Type, DataType::Int8 => Int8Type,
        DataType::UInt64 => UInt64Type, DataType::UInt32 => UInt32Type,
        DataType::UInt16 => UInt16Type, DataType::UInt8 => UInt8Type,
    );
    Ok(v)
}

/// An integer column of one batch as `i64`. Floats are refused, so a count
/// never passes through a lossy conversion.
pub fn integers(batch: &RecordBatch, name: &str) -> Result<Vec<Option<i64>>> {
    let a = column(batch, name)?;
    let v: Vec<Option<i64>> = numeric!(a, i64,
        DataType::Int64 => Int64Type, DataType::Int32 => Int32Type,
        DataType::Int16 => Int16Type, DataType::Int8 => Int8Type,
        DataType::UInt32 => UInt32Type, DataType::UInt16 => UInt16Type,
        DataType::UInt8 => UInt8Type,
    );
    Ok(v)
}

/// Parse a dataset ID string exactly as an unsigned 64-bit integer. Large
/// connectome IDs (about 7.2e17) never pass through a float.
pub fn parse_id(s: &str) -> Result<u64> {
    let t = s.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        bail!("ID {s:?} is not an unsigned decimal integer");
    }
    t.parse::<u64>()
        .with_context(|| format!("ID {s:?} does not fit in u64"))
}

/// SHA-256 of a file, streamed.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_exact() {
        assert_eq!(
            parse_id("720575941626500746").unwrap(),
            720_575_941_626_500_746
        );
        // Not representable exactly as f64: the parse must keep every digit.
        let id = parse_id("720575941626500747").unwrap();
        assert_eq!(id.to_string(), "720575941626500747");
        assert!(parse_id("7.2e17").is_err());
        assert!(parse_id("-1").is_err());
        assert!(parse_id("").is_err());
        assert!(parse_id("99999999999999999999").is_err());
    }
}
