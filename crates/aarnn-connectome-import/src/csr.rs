// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Sparse weight matrices for runner snapshots (`Matrix2` with `csr`).
//!
//! A complete connectome cannot be written densely: BANC's 188,508 neurons
//! make a 188,508 x 188,508 recurrent matrix (284 GB as f64) holding 13.6 M
//! synaptic connections. Snapshot matrices therefore come in two forms:
//!
//! - dense (unchanged): `{"rows":R,"cols":C,"data":[R*C values]}`;
//! - CSR: `{"rows":R,"cols":C,"data":[],"csr":{"indptr":[R+1],"indices":[nnz],
//!   "values":[nnz]}}`.
//!
//! Rows are postsynaptic and columns presynaptic. In CSR, `indptr[0] = 0`,
//! `indptr[R] = nnz`, the indices of a row are strictly ascending and below
//! C, and every value is finite and non-zero. The runner validates the same
//! invariants on load (handoff agreed with the runner's sparse storage, 18
//! Dec 2026). Values are exactly what the dense form would hold, so an
//! import small enough for both forms has bit-identical weights.

use std::io::Write;

use anyhow::{Result, bail};

/// Which form [`Csr::write_json`] emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixFormat {
    Dense,
    Csr,
    /// Dense while rows x cols stays at or below the bound, else CSR.
    Auto(u64),
}

impl MatrixFormat {
    /// 16 M entries (128 MB as f64): the largest dense matrix written by
    /// default.
    pub const AUTO_DENSE_MAX: u64 = 16 << 20;

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "dense" => MatrixFormat::Dense,
            "csr" => MatrixFormat::Csr,
            "auto" => MatrixFormat::Auto(Self::AUTO_DENSE_MAX),
            other => bail!("matrix format {other:?}: dense, csr or auto"),
        })
    }

    fn dense_for(self, rows: usize, cols: usize) -> bool {
        match self {
            MatrixFormat::Dense => true,
            MatrixFormat::Csr => false,
            MatrixFormat::Auto(max) => (rows as u64).saturating_mul(cols as u64) <= max,
        }
    }
}

/// A validated CSR matrix (rows = post, columns = pre).
#[derive(Debug, Clone, PartialEq)]
pub struct Csr {
    pub rows: usize,
    pub cols: usize,
    pub indptr: Vec<u64>,
    pub indices: Vec<u32>,
    pub values: Vec<f64>,
}

impl Csr {
    /// Build from (row, col, value) entries. Entries of one (row, col) are
    /// summed. A non-finite value, an index out of range or a sum of zero is
    /// an error: a zero entry would be a synapse the file cannot hold.
    pub fn from_entries(rows: usize, cols: usize, mut e: Vec<(u32, u32, f64)>) -> Result<Self> {
        e.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut indptr = Vec::with_capacity(rows + 1);
        let mut indices: Vec<u32> = Vec::with_capacity(e.len());
        let mut values: Vec<f64> = Vec::with_capacity(e.len());
        indptr.push(0u64);
        let mut row = 0usize;
        let mut last: Option<(u32, u32)> = None;
        for (r, c, v) in e {
            if r as usize >= rows || c as usize >= cols {
                bail!("csr entry ({r}, {c}) outside {rows} x {cols}");
            }
            if !v.is_finite() {
                bail!("csr entry ({r}, {c}) is not finite ({v})");
            }
            if last == Some((r, c)) {
                *values.last_mut().expect("entry") += v;
                continue;
            }
            while row < r as usize {
                indptr.push(indices.len() as u64);
                row += 1;
            }
            indices.push(c);
            values.push(v);
            last = Some((r, c));
        }
        while row < rows {
            indptr.push(indices.len() as u64);
            row += 1;
        }
        let m = Csr {
            rows,
            cols,
            indptr,
            indices,
            values,
        };
        m.validate()?;
        Ok(m)
    }

    pub fn nnz(&self) -> usize {
        self.indices.len()
    }

    /// The invariants the runner checks on load.
    pub fn validate(&self) -> Result<()> {
        if self.indptr.len() != self.rows + 1 {
            bail!(
                "csr indptr has {} entries for {} rows",
                self.indptr.len(),
                self.rows
            );
        }
        if self.indptr[0] != 0 || *self.indptr.last().expect("indptr") != self.nnz() as u64 {
            bail!("csr indptr must start at 0 and end at nnz {}", self.nnz());
        }
        if self.values.len() != self.indices.len() {
            bail!(
                "csr has {} values for {} indices",
                self.values.len(),
                self.nnz()
            );
        }
        for r in 0..self.rows {
            let (a, b) = (self.indptr[r] as usize, self.indptr[r + 1] as usize);
            if a > b {
                bail!("csr indptr decreases at row {r}");
            }
            for k in a..b {
                let c = self.indices[k];
                if c as usize >= self.cols {
                    bail!("csr row {r}: column {c} >= {}", self.cols);
                }
                if k > a && self.indices[k - 1] >= c {
                    bail!("csr row {r}: columns not strictly ascending at {c}");
                }
                let v = self.values[k];
                if !v.is_finite() || v == 0.0 {
                    bail!("csr ({r}, {c}): value {v} (finite, non-zero required)");
                }
            }
        }
        Ok(())
    }

    /// (row, col, value) for every stored entry, in row order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32, f64)> + '_ {
        (0..self.rows).flat_map(move |r| {
            let (a, b) = (self.indptr[r] as usize, self.indptr[r + 1] as usize);
            (a..b).map(move |k| (r as u32, self.indices[k], self.values[k]))
        })
    }

    /// One snapshot `Matrix2` object, dense or CSR as `fmt` says.
    pub fn write_json<W: Write>(&self, w: &mut W, fmt: MatrixFormat) -> Result<()> {
        if fmt.dense_for(self.rows, self.cols) {
            self.write_dense(w)
        } else {
            self.write_csr(w)
        }
    }

    fn write_csr<W: Write>(&self, w: &mut W) -> Result<()> {
        write!(
            w,
            "{{\"rows\":{},\"cols\":{},\"data\":[],\"csr\":{{\"indptr\":[",
            self.rows, self.cols
        )?;
        write_list(w, self.indptr.iter(), |w, x| Ok(write!(w, "{x}")?))?;
        w.write_all(b"],\"indices\":[")?;
        write_list(w, self.indices.iter(), |w, x| Ok(write!(w, "{x}")?))?;
        w.write_all(b"],\"values\":[")?;
        // Shortest round-trip form, as the dense writer.
        write_list(w, self.values.iter(), |w, x| Ok(write!(w, "{x}")?))?;
        w.write_all(b"]}}")?;
        Ok(())
    }

    fn write_dense<W: Write>(&self, w: &mut W) -> Result<()> {
        write!(
            w,
            "{{\"rows\":{},\"cols\":{},\"data\":[",
            self.rows, self.cols
        )?;
        let mut first = true;
        for r in 0..self.rows {
            let (a, b) = (self.indptr[r] as usize, self.indptr[r + 1] as usize);
            let mut k = a;
            for c in 0..self.cols {
                if !first {
                    w.write_all(b",")?;
                }
                first = false;
                if k < b && self.indices[k] as usize == c {
                    write!(w, "{}", self.values[k])?;
                    k += 1;
                } else {
                    w.write_all(b"0")?;
                }
            }
        }
        w.write_all(b"]}")?;
        Ok(())
    }
}

fn write_list<W: Write, T>(
    w: &mut W,
    it: impl Iterator<Item = T>,
    mut f: impl FnMut(&mut W, T) -> Result<()>,
) -> Result<()> {
    let mut first = true;
    for x in it {
        if !first {
            w.write_all(b",")?;
        }
        first = false;
        f(w, x)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn sample() -> Csr {
        Csr::from_entries(
            3,
            4,
            vec![
                (2, 0, 1.5),
                (0, 3, -0.25),
                (0, 1, 2.0),
                (2, 0, 0.5),
                (0, 3, 1.0),
            ],
        )
        .unwrap()
    }

    #[test]
    fn entries_sort_and_merge() {
        let m = sample();
        assert_eq!(m.indptr, vec![0, 2, 2, 3]);
        assert_eq!(m.indices, vec![1, 3, 0]);
        assert_eq!(m.values, vec![2.0, 0.75, 2.0]);
    }

    #[test]
    fn zero_sum_and_bad_index_are_errors() {
        assert!(Csr::from_entries(2, 2, vec![(0, 0, 1.0), (0, 0, -1.0)]).is_err());
        assert!(Csr::from_entries(2, 2, vec![(2, 0, 1.0)]).is_err());
        assert!(Csr::from_entries(2, 2, vec![(0, 0, f64::NAN)]).is_err());
    }

    #[test]
    fn dense_and_csr_forms_hold_the_same_weights() {
        let m = sample();
        let mut d = Vec::new();
        m.write_json(&mut d, MatrixFormat::Dense).unwrap();
        let d: Value = serde_json::from_slice(&d).unwrap();
        let data: Vec<f64> = d["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap())
            .collect();
        assert_eq!(data.len(), 12);
        let mut s = Vec::new();
        m.write_json(&mut s, MatrixFormat::Csr).unwrap();
        let s: Value = serde_json::from_slice(&s).unwrap();
        assert_eq!(s["data"], serde_json::json!([]));
        let c = &s["csr"];
        let indptr: Vec<u64> = serde_json::from_value(c["indptr"].clone()).unwrap();
        let indices: Vec<u32> = serde_json::from_value(c["indices"].clone()).unwrap();
        let values: Vec<f64> = serde_json::from_value(c["values"].clone()).unwrap();
        let back = Csr {
            rows: 3,
            cols: 4,
            indptr,
            indices,
            values,
        };
        back.validate().unwrap();
        for (r, col, v) in back.iter() {
            assert_eq!(data[r as usize * 4 + col as usize].to_bits(), v.to_bits());
        }
        assert_eq!(data.iter().filter(|x| **x != 0.0).count(), back.nnz());
    }

    #[test]
    fn auto_switches_on_size() {
        assert!(MatrixFormat::Auto(12).dense_for(3, 4));
        assert!(!MatrixFormat::Auto(11).dense_for(3, 4));
    }
}
