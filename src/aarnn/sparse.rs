// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Row-sparse weight storage for connectome-sized matrices.
//!
//! A dense `H x H` recurrent matrix of a complete fly brain (H about
//! 200,000) takes hundreds of GB while its synapses (about 14-26 M) fit in
//! a few hundred MB. [`SparseRows`] keeps, per postsynaptic row, the
//! presynaptic columns in strictly ascending order with their weights.
//!
//! Every kernel that walks a sparse row visits its synapses in ascending
//! column order, which is the order a dense row walk visits them, and the
//! dense code adds nothing for an absent synapse (it skips zero weights or
//! adds `+0.0`, which is exact). So a network small enough for both forms
//! gives bit-identical results in either.
//!
//! A weight that a rule drives to exactly zero (signed plasticity bounds,
//! a Dale blend at strictness 0.5) stays stored as an explicit zero: the
//! dense code reads a zero weight as an absent synapse, and so does every
//! sparse kernel. [`SparseRows::to_csr`] drops such entries, so a snapshot
//! never holds a zero.

use ndarray::{Array2, ArrayView1, ArrayViewMut1};
use serde::{Deserialize, Serialize};

/// Compressed sparse rows as written in a snapshot `Matrix2`:
/// `indptr` has `rows + 1` offsets (`indptr[0] = 0`, `indptr[rows] = nnz`),
/// `indices` the strictly ascending columns of each row and `values` their
/// values (no zeros, nothing non-finite).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Csr<T> {
    pub indptr: Vec<u64>,
    pub indices: Vec<u32>,
    pub values: Vec<T>,
}

/// A CSR value: what counts as an absent (zero) or invalid entry.
pub trait CsrValue: Copy {
    fn is_zero(&self) -> bool;
    fn is_valid(&self) -> bool;
}

impl CsrValue for f64 {
    fn is_zero(&self) -> bool {
        *self == 0.0
    }
    fn is_valid(&self) -> bool {
        self.is_finite()
    }
}

impl CsrValue for u32 {
    fn is_zero(&self) -> bool {
        *self == 0
    }
    fn is_valid(&self) -> bool {
        true
    }
}

impl<T: CsrValue> Csr<T> {
    /// A `rows`-row matrix without entries.
    pub fn empty(rows: usize) -> Self {
        Self {
            indptr: vec![0; rows + 1],
            indices: Vec::new(),
            values: Vec::new(),
        }
    }

    /// Check the invariants for a `rows x cols` matrix.
    pub fn validate(&self, rows: usize, cols: usize) -> Result<(), String> {
        if rows.checked_add(1) != Some(self.indptr.len()) {
            return Err(format!(
                "csr indptr has {} offsets, expected rows + 1 for {rows} rows",
                self.indptr.len()
            ));
        }
        if self.indptr[0] != 0 {
            return Err(format!("csr indptr[0] = {}, expected 0", self.indptr[0]));
        }
        let nnz = self.indptr[rows];
        if usize::try_from(nnz).ok() != Some(self.indices.len())
            || self.indices.len() != self.values.len()
        {
            return Err(format!(
                "csr indptr[rows] = {nnz}, {} indices and {} values",
                self.indices.len(),
                self.values.len()
            ));
        }
        if cols > u32::MAX as usize + 1 {
            return Err(format!(
                "csr matrix has {cols} columns, more than u32 indexes"
            ));
        }
        // Every offset in order and within nnz before any slice (a file with
        // indptr [0, 5, 3] and three entries must be refused, not panic).
        for r in 0..rows {
            let (a, b) = (self.indptr[r], self.indptr[r + 1]);
            if b < a {
                return Err(format!("csr indptr decreases at row {r} ({a} -> {b})"));
            }
            if b > nnz {
                return Err(format!("csr indptr[{}] = {b} exceeds nnz {nnz}", r + 1));
            }
        }
        for r in 0..rows {
            let (a, b) = (self.indptr[r] as usize, self.indptr[r + 1] as usize);
            let mut prev: Option<u32> = None;
            for k in a..b {
                let c = self.indices[k];
                if c as usize >= cols {
                    return Err(format!("csr row {r}: column {c} >= cols {cols}"));
                }
                if prev.is_some_and(|p| c <= p) {
                    return Err(format!(
                        "csr row {r}: columns not strictly ascending at {c}"
                    ));
                }
                prev = Some(c);
                let v = self.values[k];
                if v.is_zero() || !v.is_valid() {
                    return Err(format!("csr row {r} column {c}: zero or non-finite value"));
                }
            }
        }
        Ok(())
    }

    /// Number of stored entries.
    pub fn nnz(&self) -> usize {
        self.indices.len()
    }

    /// Row `r`'s `(columns, values)`.
    pub fn row(&self, r: usize) -> (&[u32], &[T]) {
        let (a, b) = (self.indptr[r] as usize, self.indptr[r + 1] as usize);
        (&self.indices[a..b], &self.values[a..b])
    }
}

/// The synapses onto one postsynaptic cell: presynaptic columns strictly
/// ascending and their weights.
///
/// The per-edge fields are private: callers read through [`Self::cols`],
/// [`Self::iter`], [`Self::stored`] and [`Self::get`] and write through
/// [`Self::with_weights_mut`], [`Self::set`], [`Self::push`] and the
/// structural methods, so the value encoding can change underneath (the
/// compact computed-weight tier, phase 5 of the ExecPlan).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SparseRow {
    idx: Vec<u32>,
    w: Vec<f64>,
}

impl SparseRow {
    /// A row without synapses (usable in a `static`).
    pub const EMPTY: SparseRow = SparseRow {
        idx: Vec::new(),
        w: Vec::new(),
    };

    /// A row from its presynaptic columns (strictly ascending) and their
    /// weights.
    pub fn from_parts(idx: Vec<u32>, w: Vec<f64>) -> Result<Self, String> {
        if idx.len() != w.len() {
            return Err(format!("{} columns but {} weights", idx.len(), w.len()));
        }
        if idx.windows(2).any(|p| p[0] >= p[1]) {
            return Err("columns are not strictly ascending".to_owned());
        }
        Ok(Self { idx, w })
    }

    /// A row holding the non-zero values of `vals` (column = index).
    pub fn from_dense(vals: &[f64]) -> Self {
        let mut row = Self::default();
        for (c, &w) in vals.iter().enumerate() {
            row.push(c, w);
        }
        row
    }

    /// The stored presynaptic columns, strictly ascending.
    #[inline]
    pub fn cols(&self) -> &[u32] {
        &self.idx
    }

    /// `(column, weight)` of every stored entry (explicit zeros included),
    /// columns ascending: the step's walk, which adds every stored term.
    #[inline]
    pub fn stored(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.idx.iter().zip(&self.w).map(|(&c, &w)| (c as usize, w))
    }

    /// Weight of the `k`-th stored entry.
    #[inline]
    pub fn weight_at(&self, k: usize) -> f64 {
        self.w[k]
    }

    /// Run `f` on the stored columns and a mutable slice of their weights
    /// (plasticity and maintenance kernels: they change existing synapses
    /// only, so the columns stay as they are).
    #[inline]
    pub fn with_weights_mut<R>(&mut self, f: impl FnOnce(&[u32], &mut [f64]) -> R) -> R {
        f(&self.idx, &mut self.w)
    }

    /// Stored entries (explicit zeros included).
    pub fn len(&self) -> usize {
        self.idx.len()
    }

    pub fn is_empty(&self) -> bool {
        self.idx.is_empty()
    }

    /// Position of column `col`, or where it would be inserted.
    #[inline]
    pub fn find(&self, col: usize) -> Result<usize, usize> {
        match u32::try_from(col) {
            Ok(c) => self.idx.binary_search(&c),
            Err(_) => Err(self.idx.len()),
        }
    }

    /// Weight of column `col` (0.0 when absent).
    #[inline]
    pub fn get(&self, col: usize) -> f64 {
        self.find(col).map_or(0.0, |k| self.w[k])
    }

    /// Write column `col`: a zero removes the entry, anything else inserts
    /// it in order or overwrites it.
    pub fn set(&mut self, col: usize, value: f64) {
        match self.find(col) {
            Ok(k) if value == 0.0 => {
                self.idx.remove(k);
                self.w.remove(k);
            }
            Ok(k) => self.w[k] = value,
            Err(_) if value == 0.0 => {}
            Err(k) => {
                self.idx.insert(k, col as u32);
                self.w.insert(k, value);
            }
        }
    }

    /// Append column `col`, which must exceed every stored column (a
    /// newborn presynaptic cell). Zeros are not stored.
    pub fn push(&mut self, col: usize, value: f64) {
        debug_assert!(self.idx.last().is_none_or(|&c| (c as usize) < col));
        if value != 0.0 {
            self.idx.push(col as u32);
            self.w.push(value);
        }
    }

    /// `(column, weight)` of every non-zero synapse, columns ascending.
    pub fn iter(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.idx
            .iter()
            .zip(&self.w)
            .filter(|(_, w)| **w != 0.0)
            .map(|(&c, &w)| (c as usize, w))
    }

    /// Remove column `col` and shift the columns above it down by one.
    pub fn remove_col(&mut self, col: usize) {
        let k = match self.find(col) {
            Ok(k) => {
                self.idx.remove(k);
                self.w.remove(k);
                k
            }
            Err(k) => k,
        };
        for c in &mut self.idx[k..] {
            *c -= 1;
        }
    }

    /// Drop every column at or above `cols`.
    pub fn truncate_cols(&mut self, cols: usize) {
        let k = self.find(cols).unwrap_or_else(|k| k);
        self.idx.truncate(k);
        self.w.truncate(k);
    }

    fn heap_bytes(&self) -> usize {
        self.idx.capacity() * std::mem::size_of::<u32>()
            + self.w.capacity() * std::mem::size_of::<f64>()
    }
}

/// Accumulates the synaptic drive of one row walk. `f64` keeps the net sum
/// (the default; the generic walk compiles to the plain `acc += x` loop),
/// [`SplitDrive`] keeps excitation and inhibition apart in the same pass.
pub trait DriveAccumulator: Copy {
    /// Add contribution `x` of a synapse of weight `w`.
    fn add_synapse(&mut self, w: f64, x: f64);
}

impl DriveAccumulator for f64 {
    #[inline(always)]
    fn add_synapse(&mut self, _w: f64, x: f64) {
        *self += x;
    }
}

/// Excitatory (`w > 0`) and inhibitory (`w < 0`, negative sum)
/// contributions of a row walk, each added in ascending presynaptic order.
/// `exc + inh` equals the net sum up to rounding (the net walk adds them
/// interleaved), so the net mode does not go through this type.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SplitDrive {
    pub exc: f64,
    pub inh: f64,
}

impl SplitDrive {
    #[inline]
    pub fn net(&self) -> f64 {
        self.exc + self.inh
    }
}

impl DriveAccumulator for SplitDrive {
    #[inline(always)]
    fn add_synapse(&mut self, w: f64, x: f64) {
        if w < 0.0 {
            self.inh += x;
        } else {
            self.exc += x;
        }
    }
}

/// Row-sparse matrix: rows are postsynaptic cells, columns presynaptic.
/// The column count changes only through [`Self::resize`] and the
/// structural methods.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SparseRows {
    cols: usize,
    pub rows: Vec<SparseRow>,
}

impl SparseRows {
    /// A `rows x cols` matrix without synapses.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self {
            cols,
            rows: vec![SparseRow::default(); rows],
        }
    }

    pub fn nrows(&self) -> usize {
        self.rows.len()
    }

    pub fn ncols(&self) -> usize {
        self.cols
    }

    pub fn dim(&self) -> (usize, usize) {
        (self.rows.len(), self.cols)
    }

    /// Stored entries (explicit zeros included).
    pub fn nnz(&self) -> usize {
        self.rows.iter().map(SparseRow::len).sum()
    }

    /// The non-zero weights of a dense matrix.
    pub fn from_dense(dense: &Array2<f64>) -> Self {
        let rows = dense
            .rows()
            .into_iter()
            .map(|row| {
                let mut out = SparseRow::default();
                for (c, &w) in row.iter().enumerate() {
                    if w != 0.0 {
                        out.idx.push(c as u32);
                        out.w.push(w);
                    }
                }
                out.idx.shrink_to_fit();
                out.w.shrink_to_fit();
                out
            })
            .collect();
        Self {
            cols: dense.ncols(),
            rows,
        }
    }

    /// The dense matrix (absent synapses and explicit zeros are `0.0`).
    pub fn to_dense(&self) -> Array2<f64> {
        let mut out = Array2::<f64>::zeros(self.dim());
        for (r, row) in self.rows.iter().enumerate() {
            for (&c, &w) in row.idx.iter().zip(&row.w) {
                out[(r, c as usize)] = w;
            }
        }
        out
    }

    /// Build from validated CSR; nothing is densified.
    pub fn from_csr(rows: usize, cols: usize, csr: Csr<f64>) -> Result<Self, String> {
        csr.validate(rows, cols)?;
        let out = (0..rows)
            .map(|r| {
                let (idx, w) = csr.row(r);
                SparseRow {
                    idx: idx.to_vec(),
                    w: w.to_vec(),
                }
            })
            .collect();
        Ok(Self { cols, rows: out })
    }

    /// Position of synapse `(row, col)` among its row's stored entries
    /// (`None` when absent). Entry order is row-major, columns ascending:
    /// appending a newborn's column or row keeps every existing position;
    /// inserting or removing an entry inside a row, or removing a cell,
    /// shifts the later positions of that row (and, for a removed row, the
    /// later rows).
    #[inline]
    pub fn entry_in_row(&self, row: usize, col: usize) -> Option<usize> {
        self.rows.get(row)?.find(col).ok()
    }

    /// First entry of each row in the row-major entry order (`nrows + 1`
    /// values, CSR `indptr`): synapse `(row, col)` is entry
    /// `offsets[row] + entry_in_row(row, col)`.
    pub fn row_offsets(&self) -> Vec<u64> {
        let mut offsets = Vec::with_capacity(self.rows.len() + 1);
        let mut n = 0u64;
        offsets.push(0);
        for row in &self.rows {
            n += row.len() as u64;
            offsets.push(n);
        }
        offsets
    }

    /// CSR of the non-zero synapses (explicit zeros dropped).
    pub fn to_csr(&self) -> Csr<f64> {
        let nnz = self.nnz();
        let mut csr = Csr {
            indptr: Vec::with_capacity(self.rows.len() + 1),
            indices: Vec::with_capacity(nnz),
            values: Vec::with_capacity(nnz),
        };
        csr.indptr.push(0);
        for row in &self.rows {
            for (c, w) in row.iter() {
                csr.indices.push(c as u32);
                csr.values.push(w);
            }
            csr.indptr.push(csr.indices.len() as u64);
        }
        csr
    }

    /// Weight at `(row, col)`: `None` outside the matrix, `Some(0.0)` for an
    /// absent synapse (as `Array2::get` on the dense form).
    #[inline]
    pub fn get(&self, row: usize, col: usize) -> Option<f64> {
        if col >= self.cols {
            return None;
        }
        self.rows.get(row).map(|r| r.get(col))
    }

    /// Write `(row, col)` (see [`SparseRow::set`]); outside the matrix is
    /// ignored.
    pub fn set(&mut self, row: usize, col: usize, value: f64) {
        if col < self.cols
            && let Some(r) = self.rows.get_mut(row)
        {
            r.set(col, value);
        }
    }

    /// Follow a resize to `rows x cols`, keeping the overlapping synapses.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.rows.resize_with(rows, SparseRow::default);
        if cols < self.cols {
            for row in &mut self.rows {
                row.truncate_cols(cols);
            }
        }
        self.cols = cols;
    }

    /// Remove row `row` (a removed postsynaptic cell).
    pub fn remove_row(&mut self, row: usize) {
        if row < self.rows.len() {
            self.rows.remove(row);
        }
    }

    /// Remove column `col` (a removed presynaptic cell) from every row:
    /// one binary search per row.
    pub fn remove_col(&mut self, col: usize) {
        if col >= self.cols {
            return;
        }
        for row in &mut self.rows {
            row.remove_col(col);
        }
        self.cols -= 1;
    }

    /// Rows `range` as their own matrix (a neuron-range shard's rows).
    pub fn slice_rows(&self, range: std::ops::Range<usize>) -> Self {
        let end = range.end.min(self.rows.len());
        let start = range.start.min(end);
        Self {
            cols: self.cols,
            rows: self.rows[start..end].to_vec(),
        }
    }

    /// Synapses with `|w| > eps`.
    pub fn count_above(&self, eps: f64) -> usize {
        self.rows
            .iter()
            .map(|r| r.w.iter().filter(|w| w.abs() > eps).count())
            .sum()
    }

    /// `(row, col, w)` of every non-zero synapse, row-major.
    pub fn iter(&self) -> impl Iterator<Item = (usize, usize, f64)> + '_ {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(r, row)| row.iter().map(move |(c, w)| (r, c, w)))
    }

    /// Heap bytes held.
    pub fn heap_bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<SparseRow>()
            + self.rows.iter().map(SparseRow::heap_bytes).sum::<usize>()
    }

    /// Bytes the dense form of a `rows x cols` f64 matrix takes.
    pub fn dense_bytes(rows: usize, cols: usize) -> u128 {
        rows as u128 * cols as u128 * std::mem::size_of::<f64>() as u128
    }
}

/// One postsynaptic row of either storage. Iteration yields the non-zero
/// synapses in ascending presynaptic order, which is the dense row order.
#[derive(Clone, Copy, Debug)]
pub enum RowView<'a> {
    Dense(ArrayView1<'a, f64>),
    Sparse(&'a SparseRow),
}

impl<'a> RowView<'a> {
    /// Weight from presynaptic cell `pre` (0.0 when absent).
    #[inline]
    pub fn get(&self, pre: usize) -> f64 {
        match self {
            Self::Dense(row) => row.get(pre).copied().unwrap_or(0.0),
            Self::Sparse(row) => row.get(pre),
        }
    }

    /// `(pre, w)` of every non-zero synapse, `pre` ascending.
    pub fn iter(&self) -> RowIter<'a> {
        match *self {
            Self::Dense(row) => RowIter::Dense(row.into_iter().enumerate()),
            Self::Sparse(row) => RowIter::Sparse(row.idx.iter().zip(row.w.iter())),
        }
    }
}

/// Iterator of [`RowView::iter`].
pub enum RowIter<'a> {
    Dense(std::iter::Enumerate<ndarray::iter::Iter<'a, f64, ndarray::Ix1>>),
    Sparse(std::iter::Zip<std::slice::Iter<'a, u32>, std::slice::Iter<'a, f64>>),
}

impl Iterator for RowIter<'_> {
    type Item = (usize, f64);

    #[inline]
    fn next(&mut self) -> Option<(usize, f64)> {
        match self {
            Self::Dense(it) => it.by_ref().find(|(_, w)| **w != 0.0).map(|(c, &w)| (c, w)),
            Self::Sparse(it) => it
                .by_ref()
                .find(|(_, w)| **w != 0.0)
                .map(|(&c, &w)| (c as usize, w)),
        }
    }
}

/// One postsynaptic row of either storage, writable in place. Only
/// existing (non-zero) synapses are visited: plasticity never creates one.
pub enum RowViewMut<'a> {
    Dense(ArrayViewMut1<'a, f64>),
    Sparse(&'a mut SparseRow),
}

impl RowViewMut<'_> {
    /// `f(pre, &mut w)` for every non-zero synapse, `pre` ascending.
    pub fn for_each_synapse(&mut self, mut f: impl FnMut(usize, &mut f64)) {
        match self {
            Self::Dense(row) => {
                for (c, w) in row.iter_mut().enumerate() {
                    if *w != 0.0 {
                        f(c, w);
                    }
                }
            }
            Self::Sparse(row) => {
                for (&c, w) in row.idx.iter().zip(row.w.iter_mut()) {
                    if *w != 0.0 {
                        f(c as usize, w);
                    }
                }
            }
        }
    }
}

/// A weight matrix of either storage, read by row.
#[derive(Clone, Copy, Debug)]
pub enum RowsRef<'a> {
    Dense(&'a Array2<f64>),
    Sparse(&'a SparseRows),
}

impl<'a> RowsRef<'a> {
    /// The matrix whose storage is `sparse` when that is set (a sparse
    /// matrix's dense slot is a placeholder), else `dense`.
    pub fn of(dense: &'a Array2<f64>, sparse: Option<&'a SparseRows>) -> Self {
        match sparse {
            Some(m) => Self::Sparse(m),
            None => Self::Dense(dense),
        }
    }

    /// An owned copy, in the same storage and shape, holding only the
    /// synapses `(post, pre)` for which `keep` is true.
    pub fn filtered(&self, keep: impl Fn(usize, usize) -> bool) -> OwnedRows {
        match *self {
            Self::Dense(m) => {
                let mut out = Array2::zeros(m.raw_dim());
                for ((post, pre), w) in m.indexed_iter() {
                    if keep(post, pre) {
                        out[(post, pre)] = *w;
                    }
                }
                OwnedRows::Dense(out)
            }
            Self::Sparse(m) => {
                let mut out = SparseRows::zeros(m.nrows(), m.ncols());
                for (post, pre, w) in m.iter() {
                    if keep(post, pre) {
                        out.rows[post].push(pre, w);
                    }
                }
                OwnedRows::Sparse(out)
            }
        }
    }

    pub fn nrows(&self) -> usize {
        match self {
            Self::Dense(m) => m.nrows(),
            Self::Sparse(m) => m.nrows(),
        }
    }

    pub fn ncols(&self) -> usize {
        match self {
            Self::Dense(m) => m.ncols(),
            Self::Sparse(m) => m.ncols(),
        }
    }

    /// Row `post` (an empty sparse row outside the matrix).
    pub fn row(&self, post: usize) -> RowView<'a> {
        static EMPTY: SparseRow = SparseRow {
            idx: Vec::new(),
            w: Vec::new(),
        };
        match *self {
            Self::Dense(m) if post < m.nrows() => RowView::Dense(m.row(post)),
            Self::Sparse(m) if post < m.nrows() => RowView::Sparse(&m.rows[post]),
            _ => RowView::Sparse(&EMPTY),
        }
    }

    /// `(post, pre, w)` of every non-zero synapse, row-major (the order of
    /// `indexed_iter` over the dense form, zeros skipped).
    pub fn entries(&self) -> Box<dyn Iterator<Item = (usize, usize, f64)> + 'a> {
        match *self {
            Self::Dense(m) => Box::new(
                m.indexed_iter()
                    .filter(|(_, w)| **w != 0.0)
                    .map(|((j, i), &w)| (j, i, w)),
            ),
            Self::Sparse(m) => Box::new(m.iter()),
        }
    }

    /// `f(post, row)` for every row, on the Rayon pool when `parallel`
    /// (rows are independent, so the result does not depend on it).
    pub fn map_rows<T, F>(&self, parallel: bool, f: F) -> Vec<T>
    where
        T: Send,
        F: Fn(usize, RowView<'a>) -> T + Sync + Send,
    {
        let n = self.nrows();
        #[cfg(feature = "parallel")]
        if parallel {
            use rayon::prelude::*;
            return (0..n).into_par_iter().map(|j| f(j, self.row(j))).collect();
        }
        let _ = parallel;
        (0..n).map(|j| f(j, self.row(j))).collect()
    }

    /// `f(post, row)` for every row (see [`Self::map_rows`]).
    pub fn for_each_row<F>(&self, parallel: bool, f: F)
    where
        F: Fn(usize, RowView<'a>) + Sync + Send,
    {
        let _ = self.map_rows(parallel, f);
    }
}

/// A weight matrix (or some of its rows) in either storage, owned.
#[derive(Clone, Debug)]
pub enum OwnedRows {
    Dense(Array2<f64>),
    Sparse(SparseRows),
}

impl OwnedRows {
    pub fn dim(&self) -> (usize, usize) {
        match self {
            Self::Dense(m) => m.dim(),
            Self::Sparse(m) => m.dim(),
        }
    }

    /// Read by row.
    pub fn rows(&self) -> RowsRef<'_> {
        match self {
            Self::Dense(m) => RowsRef::Dense(m),
            Self::Sparse(m) => RowsRef::Sparse(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csr(indptr: &[u64], indices: &[u32], values: &[f64]) -> Csr<f64> {
        Csr {
            indptr: indptr.to_vec(),
            indices: indices.to_vec(),
            values: values.to_vec(),
        }
    }

    #[test]
    fn csr_validation_accepts_good_and_rejects_bad_files() {
        let good = csr(&[0, 2, 2, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]);
        assert!(good.validate(3, 3).is_ok());
        let m = SparseRows::from_csr(3, 3, good.clone()).unwrap();
        assert_eq!(m.get(0, 2), Some(-1.0));
        assert_eq!(m.get(1, 1), Some(0.0));
        assert_eq!(m.get(0, 3), None);
        assert_eq!(m.to_csr(), good);
        let bad = [
            (
                "short indptr",
                csr(&[0, 2, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]),
            ),
            (
                "indptr[0]",
                csr(&[1, 2, 2, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]),
            ),
            ("nnz", csr(&[0, 2, 2, 4], &[0, 2, 1], &[0.5, -1.0, 2.0])),
            (
                "decreasing",
                csr(&[0, 2, 1, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]),
            ),
            (
                "unsorted",
                csr(&[0, 2, 2, 3], &[2, 0, 1], &[0.5, -1.0, 2.0]),
            ),
            (
                "duplicate",
                csr(&[0, 2, 2, 3], &[1, 1, 1], &[0.5, -1.0, 2.0]),
            ),
            ("column", csr(&[0, 2, 2, 3], &[0, 3, 1], &[0.5, -1.0, 2.0])),
            ("zero", csr(&[0, 2, 2, 3], &[0, 2, 1], &[0.0, -1.0, 2.0])),
            (
                "nan",
                csr(&[0, 2, 2, 3], &[0, 2, 1], &[f64::NAN, -1.0, 2.0]),
            ),
            (
                "inf",
                csr(&[0, 2, 2, 3], &[0, 2, 1], &[f64::INFINITY, -1.0, 2.0]),
            ),
            // An offset past nnz before a decrease: refused, not a slice panic.
            (
                "past nnz",
                csr(&[0, 5, 3, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]),
            ),
            (
                "past nnz last row",
                csr(&[0, 2, 4, 3], &[0, 2, 1], &[0.5, -1.0, 2.0]),
            ),
        ];
        for (what, c) in bad {
            assert!(c.validate(3, 3).is_err(), "{what} accepted");
            assert!(SparseRows::from_csr(3, 3, c).is_err(), "{what} built");
        }
        // The reported case: two rows, indptr [0, 5, 3], three entries.
        let short = csr(&[0, 5, 3], &[0, 1, 2], &[0.5, -1.0, 2.0]);
        assert!(short.validate(2, 3).is_err());
        assert!(SparseRows::from_csr(2, 3, short).is_err());
        // Presence counters load through the same check.
        let counts = Csr::<u32> {
            indptr: vec![0, 5, 3],
            indices: vec![0, 1, 2],
            values: vec![1, 2, 3],
        };
        assert!(crate::aarnn::maintenance::PresenceCounts::from_csr(2, 3, counts).is_err());
        // A row count whose rows + 1 overflows is refused, not an overflow.
        assert!(Csr::<f64>::empty(0).validate(usize::MAX, 3).is_err());
    }

    #[test]
    fn insertion_keeps_order_and_zero_removes() {
        let mut m = SparseRows::zeros(2, 10);
        for &c in &[7usize, 1, 4, 9, 0] {
            m.set(0, c, c as f64 + 0.5);
        }
        assert_eq!(m.rows[0].idx, vec![0, 1, 4, 7, 9]);
        m.set(0, 4, 0.0);
        assert_eq!(m.rows[0].idx, vec![0, 1, 7, 9]);
        m.set(0, 7, -3.0);
        assert_eq!(m.get(0, 7), Some(-3.0));
        m.rows[1].push(3, 1.0);
        m.rows[1].push(5, 0.0);
        assert_eq!(m.rows[1].idx, vec![3]);
    }

    #[test]
    fn removal_shifts_columns_and_resize_truncates() {
        let dense = ndarray::arr2(&[
            [1.0, 0.0, 2.0, 3.0],
            [0.0, 4.0, 0.0, 5.0],
            [6.0, 7.0, 8.0, 0.0],
        ]);
        let mut m = SparseRows::from_dense(&dense);
        assert_eq!(m.to_dense(), dense);
        m.remove_col(1);
        m.remove_row(0);
        let mut d = dense.clone();
        d = d.select(ndarray::Axis(1), &[0, 2, 3]);
        d = d.select(ndarray::Axis(0), &[1, 2]);
        assert_eq!(m.to_dense(), d);
        m.resize(3, 2);
        assert_eq!(m.dim(), (3, 2));
        assert_eq!(
            m.to_dense(),
            ndarray::arr2(&[[0.0, 0.0], [6.0, 8.0], [0.0, 0.0]])
        );
    }

    #[test]
    fn row_views_agree_across_storages() {
        let dense = ndarray::arr2(&[[0.0, 1.5, 0.0, -2.0], [3.0, 0.0, 0.0, 0.0]]);
        let sparse = SparseRows::from_dense(&dense);
        for j in 0..2 {
            let a: Vec<_> = RowsRef::Dense(&dense).row(j).iter().collect();
            let b: Vec<_> = RowsRef::Sparse(&sparse).row(j).iter().collect();
            assert_eq!(a, b);
            for i in 0..4 {
                assert_eq!(
                    RowsRef::Dense(&dense).row(j).get(i).to_bits(),
                    RowsRef::Sparse(&sparse).row(j).get(i).to_bits()
                );
            }
        }
        let sums =
            RowsRef::Sparse(&sparse).map_rows(true, |_, r| r.iter().map(|(_, w)| w).sum::<f64>());
        assert_eq!(sums, vec![-0.5, 3.0]);
    }
}
