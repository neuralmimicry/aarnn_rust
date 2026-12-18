// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Row-sparse recurrent weights in the runner (sidecar storage).
//!
//! A recurrent layer `l` is sparse when `sparse_rec[l]` holds its
//! [`SparseRows`]; its dense slot `w_hh_rec[l]` then holds an `(H, 0)`
//! placeholder, so `nrows()` stays the layer size and any unported dense
//! access finds no column (`get` returns `None`, indexing panics) instead of
//! reading a wrong weight. Dense layers never enter a sparse branch, so a
//! network that selects no sparse storage runs exactly the code it ran
//! before. See `docs/execplans/sparse-recurrent-weights.md`.

use super::*;
use crate::aarnn::sparse::{
    Csr, DriveAccumulator, RowView, RowViewMut, RowsRef, SparseRow, SparseRows,
};
use crate::config::WeightStorage;

/// Dense slot of a sparse layer: `rows` rows and no columns.
pub(super) fn sparse_placeholder(rows: usize) -> Array2<f64> {
    Array2::zeros((rows, 0))
}

/// Recurrent spike drive of one sparse row, added to `acc` in ascending
/// presynaptic order: the additions of the dense loop over every
/// presynaptic cell, without the `+0.0` of the absent synapses (exact).
/// `stp`: the release fraction per presynaptic cell when short-term
/// plasticity is on (a missing entry reads 0, as in the dense loop).
/// Generic over the accumulator: `f64` is the net sum, `SplitDrive` keeps
/// excitation and inhibition apart in the same pass.
#[inline]
pub(super) fn sparse_spike_drive<A: DriveAccumulator>(
    row: &SparseRow,
    mut acc: A,
    spikes: Option<&Array1<i8>>,
    stp: Option<&[f64]>,
) -> A {
    let Some(spikes) = spikes else {
        return acc;
    };
    for (&c, &w) in row.idx.iter().zip(&row.w) {
        let i = c as usize;
        if spikes.get(i).copied().unwrap_or(0) != 0 {
            let stp_scale = match stp {
                Some(release) => release.get(i).copied().unwrap_or(0.0),
                None => 1.0,
            };
            acc.add_synapse(w, w * stp_scale);
        }
    }
    acc
}

/// Bytes of the dense form above which a CSR matrix that must be dense
/// (one without sparse support yet) is refused at import
/// (`NM_WEIGHT_DENSIFY_MAX_BYTES`, default 32 GiB).
fn densify_max_bytes() -> u128 {
    static VALUE: OnceLock<u128> = OnceLock::new();
    *VALUE.get_or_init(|| {
        std::env::var("NM_WEIGHT_DENSIFY_MAX_BYTES")
            .ok()
            .and_then(|v| v.trim().parse::<u128>().ok())
            .unwrap_or(32u128 << 30)
    })
}

/// A snapshot matrix as a dense array: CSR is densified (within the
/// densify budget), dense data is taken as it is.
pub(super) fn dense_from_snapshot_matrix(matrix: Matrix2) -> anyhow::Result<Array2<f64>> {
    let Some(csr) = matrix.csr else {
        return nd_from_mat_owned(matrix);
    };
    let bytes = SparseRows::dense_bytes(matrix.rows, matrix.cols);
    anyhow::ensure!(
        bytes <= densify_max_bytes(),
        "snapshot CSR matrix {}x{} would take {} bytes dense (limit {}, \
         NM_WEIGHT_DENSIFY_MAX_BYTES); this matrix has no sparse storage yet",
        matrix.rows,
        matrix.cols,
        bytes,
        densify_max_bytes()
    );
    let sparse = SparseRows::from_csr(matrix.rows, matrix.cols, csr)
        .map_err(|e| anyhow::anyhow!("invalid snapshot CSR matrix: {e}"))?;
    Ok(sparse.to_dense())
}

/// A snapshot presence matrix as counters (dense data or CSR).
pub(super) fn presence_from_snapshot_matrix(m: Matrix2U32) -> anyhow::Result<PresenceCounts> {
    match m.csr {
        Some(csr) => PresenceCounts::from_csr(m.rows, m.cols, csr)
            .map_err(|e| anyhow::anyhow!("invalid snapshot CSR presence matrix: {e}")),
        None => nd_from_mat_u32_owned(m).map(PresenceCounts::from_dense),
    }
}

/// Snapshot form of a sparse matrix.
pub(super) fn snapshot_matrix_of_sparse(m: &SparseRows) -> Matrix2 {
    Matrix2 {
        rows: m.nrows(),
        cols: m.ncols(),
        data: Vec::new(),
        csr: Some(m.to_csr()),
    }
}

/// Load the snapshot's recurrent matrices under `storage`: CSR is built
/// straight into [`SparseRows`] (never densified) unless the network asks
/// for dense storage.
pub(super) fn load_recurrent_matrices(
    matrices: Vec<Matrix2>,
    storage: WeightStorage,
    dense_max_bytes: u64,
) -> anyhow::Result<(Vec<Array2<f64>>, Vec<Option<SparseRows>>)> {
    let mut dense = Vec::with_capacity(matrices.len());
    let mut sparse = Vec::with_capacity(matrices.len());
    for (l, m) in matrices.into_iter().enumerate() {
        let (rows, cols) = (m.rows, m.cols);
        let too_big = SparseRows::dense_bytes(rows, cols) > u128::from(dense_max_bytes);
        let to_sparse = match storage {
            WeightStorage::Dense => false,
            WeightStorage::Sparse => true,
            WeightStorage::Auto => m.csr.is_some() || too_big,
        };
        if !to_sparse {
            dense.push(dense_from_snapshot_matrix(m)?);
            sparse.push(None);
            continue;
        }
        let rows_sparse = match m.csr {
            Some(csr) => SparseRows::from_csr(rows, cols, csr)
                .map_err(|e| anyhow::anyhow!("invalid CSR in w_hh_rec[{l}]: {e}"))?,
            // Shape-only (a neuron-shard skeleton): no synapses.
            None if m.data.is_empty() => SparseRows::zeros(rows, cols),
            None => SparseRows::from_dense(&nd_from_mat_owned(m)?),
        };
        dense.push(sparse_placeholder(rows_sparse.nrows()));
        sparse.push(Some(rows_sparse));
    }
    Ok((dense, sparse))
}

impl Runner {
    /// Sparse storage of recurrent layer `l`, if it is sparse.
    #[inline]
    pub fn rec_sparse(&self, l: usize) -> Option<&SparseRows> {
        self.sparse_rec.get(l).and_then(Option::as_ref)
    }

    #[inline]
    pub fn rec_sparse_mut(&mut self, l: usize) -> Option<&mut SparseRows> {
        self.sparse_rec.get_mut(l).and_then(Option::as_mut)
    }

    /// Whether recurrent layer `l` is stored sparse.
    #[inline]
    pub fn rec_is_sparse(&self, l: usize) -> bool {
        self.rec_sparse(l).is_some()
    }

    /// Whether any weight matrix is stored sparse.
    #[inline]
    pub fn any_sparse_weights(&self) -> bool {
        self.sparse_rec.iter().any(Option::is_some)
    }

    /// Shape of recurrent layer `l` in either storage.
    pub fn rec_dim(&self, l: usize) -> (usize, usize) {
        match self.rec_sparse(l) {
            Some(m) => m.dim(),
            None => self.w_hh_rec.get(l).map_or((0, 0), |m| m.dim()),
        }
    }

    /// Recurrent layer `l` read by row, in either storage.
    pub fn rec_rows(&self, l: usize) -> Option<RowsRef<'_>> {
        match self.rec_sparse(l) {
            Some(m) => Some(RowsRef::Sparse(m)),
            None => self.w_hh_rec.get(l).map(RowsRef::Dense),
        }
    }

    /// Stored row `post` of recurrent layer `l` (`(pre, w)` ascending).
    pub fn rec_row(&self, l: usize, post: usize) -> RowView<'_> {
        static EMPTY: SparseRow = SparseRow {
            idx: Vec::new(),
            w: Vec::new(),
        };
        self.rec_rows(l)
            .map_or(RowView::Sparse(&EMPTY), |rows| rows.row(post))
    }

    /// Stored row `post` of recurrent layer `l`, writable in place (only
    /// existing synapses are visited).
    pub fn rec_row_mut(&mut self, l: usize, post: usize) -> Option<RowViewMut<'_>> {
        if self.rec_is_sparse(l) {
            return self
                .rec_sparse_mut(l)
                .and_then(|m| m.rows.get_mut(post))
                .map(RowViewMut::Sparse);
        }
        let m = self.w_hh_rec.get_mut(l)?;
        (post < m.nrows()).then(|| RowViewMut::Dense(m.row_mut(post)))
    }

    /// `f(post, row)` for every stored row of recurrent layer `l`.
    pub fn for_each_rec_row<F>(&self, l: usize, parallel: bool, f: F)
    where
        F: Fn(usize, RowView<'_>) + Sync + Send,
    {
        if let Some(rows) = self.rec_rows(l) {
            rows.for_each_row(parallel, |j, row| f(j, row));
        }
    }

    /// Recurrent weight at stored row `post`, column `pre` (`None` outside
    /// the matrix), as `w_hh_rec[l].get((post, pre))` on the dense form.
    #[inline]
    pub fn rec_weight(&self, l: usize, post: usize, pre: usize) -> Option<f64> {
        match self.rec_sparse(l) {
            Some(m) => m.get(post, pre),
            None => self.w_hh_rec.get(l)?.get((post, pre)).copied(),
        }
    }

    /// Stored sparse row `jw` of layer `l` for the step's accumulation
    /// (`None` for a dense layer).
    #[inline]
    pub(super) fn sparse_rec_row(&self, l: usize, jw: usize) -> Option<&SparseRow> {
        self.rec_sparse(l).map(|m| {
            static EMPTY: SparseRow = SparseRow {
                idx: Vec::new(),
                w: Vec::new(),
            };
            m.rows.get(jw).unwrap_or(&EMPTY)
        })
    }

    /// Store recurrent layer `l` sparse (a no-op when it already is). The
    /// presence ledger restarts from the current weights.
    pub fn rec_to_sparse(&mut self, l: usize) {
        if l >= self.w_hh_rec.len() || self.rec_is_sparse(l) {
            return;
        }
        // Credit the pending presence in the old form first.
        self.flush_connection_presence();
        let rows = SparseRows::from_dense(&self.w_hh_rec[l]);
        self.w_hh_rec[l] = sparse_placeholder(rows.nrows());
        if self.sparse_rec.len() <= l {
            self.sparse_rec.resize(l + 1, None);
        }
        self.sparse_rec[l] = Some(rows);
        self.after_storage_change();
    }

    /// Store recurrent layer `l` dense again.
    pub fn rec_to_dense(&mut self, l: usize) {
        if !self.rec_is_sparse(l) {
            return;
        }
        self.flush_connection_presence();
        let Some(rows) = self.sparse_rec.get_mut(l).and_then(Option::take) else {
            return;
        };
        self.w_hh_rec[l] = rows.to_dense();
        self.after_storage_change();
    }

    /// The presence tracks of a converted layer were taken in its other
    /// form: restart the ledger from the (flushed) counters.
    fn after_storage_change(&mut self) {
        self.reset_presence_ledger();
        #[cfg(feature = "opencl")]
        self.mark_cl_weight_matrices_dirty();
    }

    /// Apply `net.weight_storage` to a network built in memory (not
    /// imported): `Sparse` stores every recurrent layer sparse, `Auto` those
    /// whose dense form exceeds `weight_storage_dense_max_bytes`. A network
    /// with routed morphology stays dense (sparse layers do not support it
    /// yet) and says so.
    pub(super) fn apply_built_weight_storage(&mut self) {
        let storage = self.net.weight_storage;
        if storage.is_dense() {
            return;
        }
        if self.net.use_morphology {
            nm_log!(
                "[weights] weight_storage={:?} ignored: routed morphology (use_morphology) \
                 needs dense recurrent weights; keeping them dense",
                storage
            );
            return;
        }
        let max = u128::from(self.net.weight_storage_dense_max_bytes);
        for l in 0..self.w_hh_rec.len() {
            let (r, c) = self.w_hh_rec[l].dim();
            if matches!(storage, WeightStorage::Sparse) || SparseRows::dense_bytes(r, c) > max {
                self.rec_to_sparse(l);
            }
        }
    }

    /// Check an imported network's sparse layers against the features they
    /// support.
    pub(super) fn check_sparse_import(&self) -> anyhow::Result<()> {
        if self.any_sparse_weights() && self.net.use_morphology {
            anyhow::bail!(
                "sparse recurrent weights do not support routed morphology yet \
                 (use_morphology = true); import with weight_storage = \"dense\" \
                 or use_morphology = false"
            );
        }
        Ok(())
    }

    /// Bytes held by the sparse matrices.
    pub(super) fn sparse_weight_bytes(&self) -> usize {
        self.sparse_rec
            .iter()
            .flatten()
            .map(SparseRows::heap_bytes)
            .sum()
    }

    /// Sparse matrices as `(layer, rows)` (for presence and snapshots).
    pub(super) fn sparse_rec_layers(&self) -> Vec<usize> {
        (0..self.sparse_rec.len())
            .filter(|&l| self.rec_is_sparse(l))
            .collect()
    }

    /// Snapshot of sparse layer `l`'s presence counters, pending steps
    /// included, as CSR.
    pub(super) fn sparse_presence_snapshot(&self, l: usize) -> Option<Matrix2U32> {
        let weights = self.rec_sparse(l)?;
        let counters = self.conn_presence_rec.get(l)?;
        let ledger = &self.slow_maintenance.presence;
        let csr: Csr<u32> = match ledger.track(WeightMatrix::Rec(l)) {
            Some(track) => track.effective_sparse_csr(weights, counters, ledger.clock),
            None => counters.to_csr(),
        };
        Some(Matrix2U32 {
            rows: counters.nrows(),
            cols: counters.ncols(),
            data: Vec::new(),
            csr: Some(csr),
        })
    }

    /// Credit the presence of sparse layer `l` (`rows`: those rows only).
    pub(super) fn flush_sparse_presence(
        ledger: &mut PresenceLedger,
        l: usize,
        weights: &SparseRows,
        counters: &mut PresenceCounts,
        rows: Option<&[usize]>,
        credit: bool,
        parallel: bool,
    ) {
        let clock = ledger.clock;
        let initialised = ledger.initialised;
        let track = ledger.slot(WeightMatrix::Rec(l)).get_or_insert_with(|| {
            if initialised {
                PresenceTrack::default()
            } else {
                PresenceTrack::from_sparse(weights, 0)
            }
        });
        if credit {
            track.flush_sparse(weights, counters, clock, rows, parallel);
        }
    }

    /// Synapses (`|w| > 1e-8`) of recurrent layer `l`.
    pub(super) fn rec_nonzero_count(&self, l: usize) -> usize {
        match self.rec_sparse(l) {
            Some(m) => m.count_above(1e-8),
            None => self
                .w_hh_rec
                .get(l)
                .map_or(0, |m| Self::count_nonzero_matrix(m)),
        }
    }
}

impl Runner {
    /// Recurrent spike drive of stored row `jw` of layer `l`, added to
    /// `acc`, when the layer is sparse (`None` for a dense layer): the
    /// step's dense recurrent loop for the same row, in the same order.
    /// Generic over the accumulator (see [`sparse_spike_drive`]).
    #[inline]
    pub(super) fn sparse_rec_drive<A: DriveAccumulator>(
        &self,
        l: usize,
        jw: usize,
        acc: A,
        use_stp: bool,
        stp_release_h: &[Vec<f64>],
    ) -> Option<A> {
        let row = self.sparse_rec_row(l, jw)?;
        let stp = use_stp.then(|| stp_release_h.get(l).map_or(&[][..], Vec::as_slice));
        Some(sparse_spike_drive(row, acc, self.last_spk_h.get(l), stp))
    }
}

/// Graded drive `w (post x pre) * events` of a sparse matrix added to
/// `out` (`row0`: first stored row on a partition-stored shard); true if
/// anything was added. Each row adds its synapses' contributions in
/// ascending presynaptic order, which is the event order of the dense
/// column walk, so the result is bit-identical to it. With `inh`, the
/// contributions of negative-weight synapses go there instead of `out`
/// (separate excitatory/inhibitory integration).
pub(super) fn add_graded_drive_sparse(
    w: &SparseRows,
    row0: Option<usize>,
    events: &[(usize, f64)],
    out: &mut Array1<f64>,
    inh: Option<&mut Array1<f64>>,
) -> bool {
    let row0 = match row0 {
        None if w.nrows() != out.len() => return false,
        None => 0,
        Some(r0) if r0 + w.nrows() > out.len() => return false,
        Some(r0) => r0,
    };
    if inh.as_ref().is_some_and(|a| a.len() != out.len()) {
        return false;
    }
    // Releasing graded cells have e > 0, so 0 marks "no event".
    let mut e_of = vec![0.0f64; w.ncols()];
    let mut any_event = false;
    for &(i, e) in events {
        if let Some(slot) = e_of.get_mut(i) {
            *slot = e;
            any_event = true;
        }
    }
    if !any_event || w.nrows() == 0 {
        return false;
    }
    let rows = row0..row0 + w.nrows();
    let row_add = |o: &mut f64, mut oi: Option<&mut f64>, row: &SparseRow| -> bool {
        let mut any = false;
        for (&c, &wv) in row.idx.iter().zip(&row.w) {
            let e = e_of[c as usize];
            if e != 0.0 && wv != 0.0 {
                match oi.as_deref_mut() {
                    Some(dst) if wv < 0.0 => *dst += wv * e,
                    _ => *o += wv * e,
                }
                any = true;
            }
        }
        any
    };
    let mut dst = out.slice_mut(s![rows.clone()]);
    let dst = dst.as_slice_mut().expect("drive vector is contiguous");
    let mut inh_view = inh.map(|a| a.slice_mut(s![rows]));
    let inh_dst: Option<&mut [f64]> = inh_view
        .as_mut()
        .map(|v| v.as_slice_mut().expect("drive vector is contiguous"));
    #[cfg(feature = "parallel")]
    if w.nnz() >= 65_536 {
        use rayon::prelude::*;
        return match inh_dst {
            None => dst
                .par_iter_mut()
                .zip(w.rows.par_iter())
                .map(|(o, row)| row_add(o, None, row))
                .reduce(|| false, |a, b| a | b),
            Some(inh_dst) => dst
                .par_iter_mut()
                .zip(inh_dst.par_iter_mut())
                .zip(w.rows.par_iter())
                .map(|((o, oi), row)| row_add(o, Some(oi), row))
                .reduce(|| false, |a, b| a | b),
        };
    }
    match inh_dst {
        None => dst
            .iter_mut()
            .zip(&w.rows)
            .fold(false, |any, (o, row)| row_add(o, None, row) | any),
        Some(inh_dst) => dst
            .iter_mut()
            .zip(inh_dst.iter_mut())
            .zip(&w.rows)
            .fold(false, |any, ((o, oi), row)| row_add(o, Some(oi), row) | any),
    }
}

impl Runner {
    /// Grow sparse recurrent layer `l` by one cell appended as the last row
    /// and column, wired from `parent` as the dense growth code wires it,
    /// with the same random draws in the same order: for every older cell
    /// `i`, the newborn's synapse from `i` (`w[parent][i] * scale_in`), then
    /// `i`'s synapse from the newborn (`w[i][parent] * scale_out`), each
    /// kept unless `draw` and a draw is at or above `keep_p`; last the
    /// newborn's self-synapse (`w[parent][parent] * scale_out`).
    /// O(H log d): the newborn column is appended to each row (it exceeds
    /// every stored column), and the parent column is a binary search.
    pub(super) fn grow_sparse_rec(
        &mut self,
        l: usize,
        parent: usize,
        scale_in: f64,
        scale_out: f64,
        draw: bool,
        keep_p: f32,
    ) {
        let Some(m) = self.sparse_rec.get_mut(l).and_then(Option::as_mut) else {
            return;
        };
        let old = m.nrows();
        let j_new = old;
        let parent_row = m.rows.get(parent).cloned().unwrap_or_default();
        let parent_self = parent_row.get(parent);
        let mut newborn = SparseRow::default();
        for i in 0..old {
            let v1 = parent_row.get(i) * scale_in;
            let v2 = m.rows[i].get(parent) * scale_out;
            let v1 = if draw && fastrand::f32() >= keep_p {
                0.0
            } else {
                v1
            };
            let v2 = if draw && fastrand::f32() >= keep_p {
                0.0
            } else {
                v2
            };
            newborn.push(i, v1);
            m.rows[i].push(j_new, v2);
        }
        let v3 = parent_self * scale_out;
        let v3 = if draw && fastrand::f32() >= keep_p {
            0.0
        } else {
            v3
        };
        newborn.push(j_new, v3);
        m.rows.push(newborn);
        m.cols = old + 1;
        self.w_hh_rec[l] = sparse_placeholder(old + 1);
    }

    /// Remove cell `j` of sparse recurrent layer `l`: its row, and its
    /// column from every row (one binary search per row).
    pub(super) fn remove_sparse_rec_cell(&mut self, l: usize, j: usize) {
        if let Some(m) = self.sparse_rec.get_mut(l).and_then(Option::as_mut) {
            m.remove_row(j);
            m.remove_col(j);
            let n = m.nrows();
            self.w_hh_rec[l] = sparse_placeholder(n);
        }
    }
}

/// One shard's incoming rows of a recurrent layer, in the layer's storage
/// (partitioned neuron-shard storage, see `install_shard_rows_with`).
#[derive(Clone, Debug)]
pub enum RecShardRows {
    Dense(Array2<f64>),
    Sparse(SparseRows),
}

impl RecShardRows {
    pub fn dim(&self) -> (usize, usize) {
        match self {
            Self::Dense(m) => m.dim(),
            Self::Sparse(m) => m.dim(),
        }
    }
}

impl Runner {
    /// Rows `range` of recurrent layer `l` in its storage (clamped to the
    /// stored rows). A sparse layer copies only those rows' synapses.
    pub fn rec_shard_rows(&self, l: usize, range: &std::ops::Range<usize>) -> RecShardRows {
        if let Some(m) = self.rec_sparse(l) {
            let rows = range.start.min(m.nrows())..range.end.min(m.nrows());
            return RecShardRows::Sparse(m.slice_rows(rows));
        }
        let m = &self.w_hh_rec[l];
        let rows = range.start.min(m.nrows())..range.end.min(m.nrows());
        RecShardRows::Dense(m.slice(s![rows, ..]).to_owned())
    }

    /// Install recurrent layer `l`'s shard rows in their storage.
    pub(super) fn install_rec_shard_rows(&mut self, l: usize, rows: RecShardRows) {
        if self.sparse_rec.len() < self.w_hh_rec.len() {
            self.sparse_rec.resize(self.w_hh_rec.len(), None);
        }
        match rows {
            RecShardRows::Dense(m) => {
                self.w_hh_rec[l] = m;
                self.sparse_rec[l] = None;
            }
            RecShardRows::Sparse(m) => {
                self.w_hh_rec[l] = sparse_placeholder(m.nrows());
                self.sparse_rec[l] = Some(m);
            }
        }
    }
}
