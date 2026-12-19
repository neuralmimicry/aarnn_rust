// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Per-edge plasticity bounds and dopamine-gated plasticity sites.
//!
//! The runtime's default clamp bounds every learning synapse to one global
//! `[w_min, w_max]`. That suits designed circuits; an imported connectome's
//! efficacy is a synapse count times a per-synapse charge, so its strong
//! connections sit far above any single bound and the clamp can only wear
//! them down. With `PlasticityBound::mode = "per_edge"` each synapse is
//! instead bounded relative to its own reference efficacy, kept here
//! sparsely (only existing synapses, one `(column, w0)` pair each), and
//! steps are soft-bounded inside that window (see
//! [`crate::config::PlasticityBound`]).
//!
//! [`apply_dopamine_site_rows`] is the mushroom-body rule of
//! [`crate::config::DopamineGatedSite`]: the order of presynaptic activity and
//! the dopamine released onto the postsynaptic cell sets the sign.
//!
//! Every kernel works one weight-matrix row (the synapses onto one cell) at a
//! time with sequential code per row, so running rows on the Rayon pool
//! never changes a result. Each has a dense and a sparse ([`SparseRows`])
//! form sharing one row kernel over the row's synapses in column order, so
//! the two storages give bit-identical weights and references.

use ndarray::{Array2, ArrayViewMut1, Axis};
use serde::{Deserialize, Serialize};

use super::maintenance::{PlasticityTerms, map_sparse_rows_mut};
use super::plasticity::{PlasticityRule, SILENT_SYNAPSE_FLOOR, apply_weight_delta, weight_delta};
use super::sparse::{SparseRow, SparseRows};
use crate::config::PlasticityBound;

/// Reference efficacies of one weight matrix's existing synapses: per row
/// (the synapses onto one cell) the `(column, w0)` pairs, sorted by column.
/// A synapse absent from its row has no reference and keeps the global
/// clamp (see [`crate::config::PlasticityBound`]).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EdgeReferences {
    /// Matrix columns the references were taken over (grows with the matrix).
    pub cols: usize,
    pub rows: Vec<Vec<(u32, f32)>>,
}

impl EdgeReferences {
    /// The references of every existing (non-zero) synapse of `mat`.
    pub fn capture(mat: &Array2<f64>) -> Self {
        let rows = mat
            .axis_iter(Axis(0))
            .map(|row| {
                let mut refs: Vec<(u32, f32)> = row
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| **w != 0.0 && w.is_finite())
                    .map(|(c, w)| (c as u32, *w as f32))
                    .collect();
                // A filtered collect over-allocates by up to 2x; the
                // references live as long as the network.
                refs.shrink_to_fit();
                refs
            })
            .collect();
        Self {
            cols: mat.ncols(),
            rows,
        }
    }

    /// [`Self::capture`] of a sparse matrix (its stored non-zero synapses).
    pub fn capture_sparse(mat: &SparseRows) -> Self {
        let rows = mat
            .rows
            .iter()
            .map(|row| {
                let mut refs: Vec<(u32, f32)> = row
                    .iter()
                    .filter(|(_, w)| w.is_finite())
                    .map(|(c, w)| (c as u32, w as f32))
                    .collect();
                refs.shrink_to_fit();
                refs
            })
            .collect();
        Self {
            cols: mat.ncols(),
            rows,
        }
    }

    /// Bring the references to a matrix of `rows x cols` after growth, which
    /// only appends cells (new rows and columns have no references). Returns
    /// false when the matrix is smaller than the references, i.e. it was cut
    /// by a path that did not update them; the caller must then drop them.
    pub fn fit(&mut self, rows: usize, cols: usize) -> bool {
        if self.rows.len() > rows || self.cols > cols {
            return false;
        }
        self.rows.resize_with(rows, Vec::new);
        self.cols = cols;
        true
    }

    /// The cell of row `row` was removed: later rows move up one.
    pub fn remove_row(&mut self, row: usize) {
        if row < self.rows.len() {
            self.rows.remove(row);
        }
    }

    /// The cell of column `col` was removed: its synapses go and later
    /// columns move down one.
    pub fn remove_col(&mut self, col: usize) {
        if col >= self.cols {
            return;
        }
        let c = col as u32;
        for row in &mut self.rows {
            row.retain(|(k, _)| *k != c);
            for (k, _) in row.iter_mut() {
                if *k > c {
                    *k -= 1;
                }
            }
        }
        self.cols -= 1;
    }

    /// The reference efficacy of synapse `(row, col)`, if it has one.
    pub fn get(&self, row: usize, col: usize) -> Option<f64> {
        let r = self.rows.get(row)?;
        r.binary_search_by_key(&(col as u32), |(c, _)| *c)
            .ok()
            .map(|i| r[i].1 as f64)
    }

    /// Synapses with a reference.
    pub fn entries(&self) -> usize {
        self.rows.iter().map(Vec::len).sum()
    }

    /// Heap bytes the references take.
    pub fn heap_bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<Vec<(u32, f32)>>()
            + self
                .rows
                .iter()
                .map(|r| r.capacity() * std::mem::size_of::<(u32, f32)>())
                .sum::<usize>()
    }
}

/// Reference efficacies of every learning matrix of a runner.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlasticReferences {
    pub w_in: EdgeReferences,
    pub w_hh_fwd: Vec<EdgeReferences>,
    pub w_hh_bwd: Vec<EdgeReferences>,
    pub w_hh_rec: Vec<EdgeReferences>,
    pub w_out: EdgeReferences,
}

impl PlasticReferences {
    pub fn capture(
        w_in: &Array2<f64>,
        w_hh_fwd: &[Array2<f64>],
        w_hh_bwd: &[Array2<f64>],
        w_hh_rec: &[Array2<f64>],
        w_out: &Array2<f64>,
    ) -> Self {
        Self {
            w_in: EdgeReferences::capture(w_in),
            w_hh_fwd: w_hh_fwd.iter().map(EdgeReferences::capture).collect(),
            w_hh_bwd: w_hh_bwd.iter().map(EdgeReferences::capture).collect(),
            w_hh_rec: w_hh_rec.iter().map(EdgeReferences::capture).collect(),
            w_out: EdgeReferences::capture(w_out),
        }
    }

    /// Bring every reference set to its matrix's shape; false if any matrix
    /// shrank behind the references' back (see [`EdgeReferences::fit`]).
    pub fn fit(
        &mut self,
        w_in: &Array2<f64>,
        w_hh_fwd: &[Array2<f64>],
        w_hh_bwd: &[Array2<f64>],
        w_hh_rec: &[Array2<f64>],
        w_out: &Array2<f64>,
    ) -> bool {
        let dims = |m: &[Array2<f64>]| m.iter().map(Array2::dim).collect::<Vec<_>>();
        self.fit_dims(
            w_in.dim(),
            &dims(w_hh_fwd),
            &dims(w_hh_bwd),
            &dims(w_hh_rec),
            w_out.dim(),
        )
    }

    /// [`Self::fit`] from the matrices' `(rows, cols)`, whatever their
    /// storage (a sparse matrix's dense slot is a placeholder).
    pub fn fit_dims(
        &mut self,
        w_in: (usize, usize),
        w_hh_fwd: &[(usize, usize)],
        w_hh_bwd: &[(usize, usize)],
        w_hh_rec: &[(usize, usize)],
        w_out: (usize, usize),
    ) -> bool {
        fn fit_all(refs: &mut Vec<EdgeReferences>, dims: &[(usize, usize)]) -> bool {
            if refs.len() > dims.len() {
                return false;
            }
            refs.resize_with(dims.len(), EdgeReferences::default);
            refs.iter_mut().zip(dims).all(|(r, &(n, m))| r.fit(n, m))
        }
        self.w_in.fit(w_in.0, w_in.1)
            && self.w_out.fit(w_out.0, w_out.1)
            && fit_all(&mut self.w_hh_fwd, w_hh_fwd)
            && fit_all(&mut self.w_hh_bwd, w_hh_bwd)
            && fit_all(&mut self.w_hh_rec, w_hh_rec)
    }

    pub fn entries(&self) -> usize {
        self.w_in.entries()
            + self.w_out.entries()
            + self
                .w_hh_fwd
                .iter()
                .chain(&self.w_hh_bwd)
                .chain(&self.w_hh_rec)
                .map(EdgeReferences::entries)
                .sum::<usize>()
    }

    pub fn heap_bytes(&self) -> usize {
        self.w_in.heap_bytes()
            + self.w_out.heap_bytes()
            + self
                .w_hh_fwd
                .iter()
                .chain(&self.w_hh_bwd)
                .chain(&self.w_hh_rec)
                .map(EdgeReferences::heap_bytes)
                .sum::<usize>()
    }
}

#[inline]
fn soft_gain(y: f64, mu: f64) -> f64 {
    if mu <= 0.0 {
        1.0
    } else if mu == 1.0 {
        y
    } else {
        libm::pow(y, mu)
    }
}

/// One step of a synapse bounded relative to its reference efficacy `w0`.
///
/// `delta` is the rule's change in efficacy magnitude (positive potentiates,
/// for an inhibitory synapse too: it becomes more inhibitory, as in
/// [`apply_weight_delta`]). The step is `|w0| x delta`, soft-bounded by the
/// position in `[lo, hi] x |w0|`; the sign never changes and an absent
/// (zero) synapse stays absent. A magnitude already outside the window is
/// never truncated: it can only move back toward it.
#[inline]
pub fn apply_per_edge_delta(current: f64, delta: f64, w0: f64, bound: &PlasticityBound) -> f64 {
    if current == 0.0 {
        return current;
    }
    let r = w0.abs();
    if !(r > 0.0 && r.is_finite()) {
        return current;
    }
    let lo = (bound.lo.max(0.0) * r).max(SILENT_SYNAPSE_FLOOR);
    let hi = (bound.hi * r).max(lo);
    let m = current.abs();
    let d = delta * r;
    let span = hi - lo;
    let x = if span > 0.0 {
        ((m - lo) / span).clamp(0.0, 1.0)
    } else {
        0.5
    };
    let mu = bound.mu;
    let step = if d > 0.0 {
        d * soft_gain(1.0 - x, mu)
    } else {
        d * soft_gain(x, mu)
    };
    (m + step).clamp(lo.min(m), hi.max(m)).copysign(current)
}

/// Bounded step of one synapse in per-edge mode, given the row's reference
/// list and a cursor into it (the row is walked in column order). A synapse
/// without a reference keeps the global clamp, unless its magnitude already
/// exceeds it: then that magnitude becomes its reference (an inherited share
/// of a strong connection), so the global clamp cannot wear it down.
#[inline]
#[allow(clippy::too_many_arguments)]
fn step_with_reference(
    refs: &mut Vec<(u32, f32)>,
    cursor: &mut usize,
    col: usize,
    current: f64,
    delta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
) -> f64 {
    let c = col as u32;
    while *cursor < refs.len() && refs[*cursor].0 < c {
        *cursor += 1;
    }
    if *cursor < refs.len() && refs[*cursor].0 == c {
        return apply_per_edge_delta(current, delta, refs[*cursor].1 as f64, bound);
    }
    let global_hi = w_max.max(w_min);
    if current.abs() > global_hi {
        refs.insert(*cursor, (c, current as f32));
        return apply_per_edge_delta(current, delta, current, bound);
    }
    apply_weight_delta(current, delta, w_min, w_max)
}

/// `f(row_index, row, row_references)` over every row, on the Rayon pool
/// when `parallel`, returning one value per row in order.
fn map_rows_with_refs<F, T>(
    mat: &mut Array2<f64>,
    refs: &mut EdgeReferences,
    parallel: bool,
    f: F,
) -> Vec<T>
where
    F: Fn(usize, ArrayViewMut1<'_, f64>, &mut Vec<(u32, f32)>) -> T + Sync + Send,
    T: Send,
{
    debug_assert_eq!(mat.nrows(), refs.rows.len());
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        return mat
            .axis_iter_mut(Axis(0))
            .into_par_iter()
            .zip(refs.rows.par_iter_mut())
            .enumerate()
            .map(|(j, (row, r))| f(j, row, r))
            .collect();
    }
    let _ = parallel;
    mat.axis_iter_mut(Axis(0))
        .zip(refs.rows.iter_mut())
        .enumerate()
        .map(|(j, (row, r))| f(j, row, r))
        .collect()
}

/// [`map_rows_with_refs`] over the stored rows of a sparse matrix.
fn map_sparse_rows_with_refs<F, T>(
    mat: &mut SparseRows,
    refs: &mut EdgeReferences,
    parallel: bool,
    f: F,
) -> Vec<T>
where
    F: Fn(usize, &mut SparseRow, &mut Vec<(u32, f32)>) -> T + Sync + Send,
    T: Send,
{
    debug_assert_eq!(mat.nrows(), refs.rows.len());
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        return mat
            .rows
            .par_iter_mut()
            .zip(refs.rows.par_iter_mut())
            .enumerate()
            .map(|(j, (row, r))| f(j, row, r))
            .collect();
    }
    let _ = parallel;
    mat.rows
        .iter_mut()
        .zip(refs.rows.iter_mut())
        .enumerate()
        .map(|(j, (row, r))| f(j, row, r))
        .collect()
}

/// The synapses of one stored sparse row as `(column, &mut weight)`,
/// columns ascending (a dense row's `iter_mut().enumerate()`).
fn with_sparse_synapses<R>(
    row: &mut SparseRow,
    f: impl FnOnce(&mut dyn Iterator<Item = (usize, &mut f64)>) -> R,
) -> R {
    row.with_weights_mut(|cols, ws| {
        let mut it = cols.iter().map(|&c| c as usize).zip(ws.iter_mut());
        f(&mut it)
    })
}

/// One row of the per-edge long-term rule: `synapses` are the row's
/// `(column, weight)` in column order. Returns the synapses visited.
#[allow(clippy::too_many_arguments)]
fn plasticity_row_per_edge<'a>(
    synapses: &mut dyn Iterator<Item = (usize, &'a mut f64)>,
    row_refs: &mut Vec<(u32, f32)>,
    terms: &PlasticityTerms,
    row: usize,
    rule: PlasticityRule,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
) -> usize {
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
    if terms
        .row_learns
        .as_deref()
        .is_some_and(|learns| !learns.get(row).copied().unwrap_or(false))
    {
        return 0;
    }
    let col_learns = terms.col_learns.as_deref();
    let post = at(&terms.post, row);
    let post_trace = at(&terms.post_trace, row);
    let mut cursor = 0usize;
    let mut visited = 0usize;
    for (col, w) in synapses {
        let current = *w;
        if current == 0.0
            || col_learns.is_some_and(|learns| !learns.get(col).copied().unwrap_or(false))
        {
            continue;
        }
        visited += 1;
        let delta = weight_delta(
            rule,
            eta,
            at(&terms.pre, col),
            post,
            at(&terms.pre_trace, col),
            post_trace,
            current,
        );
        if current.is_finite() && delta.is_finite() {
            *w = step_with_reference(
                row_refs,
                &mut cursor,
                col,
                current,
                delta,
                w_min,
                w_max,
                bound,
            );
        }
    }
    visited
}

/// [`super::maintenance::apply_matrix_plasticity`] with per-edge bounds:
/// the same rule and the same visited synapses, each bounded by its own
/// reference ([`apply_per_edge_delta`]). `refs` must already fit `mat`
/// ([`EdgeReferences::fit`]). Returns the number of synapses visited.
#[allow(clippy::too_many_arguments)]
pub fn apply_matrix_plasticity_per_edge(
    mat: &mut Array2<f64>,
    refs: &mut EdgeReferences,
    terms: &PlasticityTerms,
    rule: PlasticityRule,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
    parallel: bool,
) -> usize {
    if refs.rows.len() != mat.nrows() {
        return 0;
    }
    let visited = map_rows_with_refs(mat, refs, parallel, |row, mut weights, row_refs| {
        plasticity_row_per_edge(
            &mut weights.iter_mut().enumerate(),
            row_refs,
            terms,
            row,
            rule,
            eta,
            w_min,
            w_max,
            bound,
        )
    });
    visited.into_iter().sum()
}

/// [`apply_matrix_plasticity_per_edge`] on a sparse matrix (its stored
/// synapses; bit-identical to the dense form of the same matrix).
#[allow(clippy::too_many_arguments)]
pub fn apply_sparse_plasticity_per_edge(
    mat: &mut SparseRows,
    refs: &mut EdgeReferences,
    terms: &PlasticityTerms,
    rule: PlasticityRule,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
    parallel: bool,
) -> usize {
    if refs.rows.len() != mat.nrows() {
        return 0;
    }
    let visited = map_sparse_rows_with_refs(mat, refs, parallel, |row, weights, row_refs| {
        with_sparse_synapses(weights, |syn| {
            plasticity_row_per_edge(syn, row_refs, terms, row, rule, eta, w_min, w_max, bound)
        })
    });
    visited.into_iter().sum()
}

/// One row of the per-edge homeostat: returns the row's summed magnitude
/// before and after, or `None` when its cell has no rate error.
fn homeostat_row_per_edge<'a>(
    synapses: &mut dyn Iterator<Item = (usize, &'a mut f64)>,
    row_refs: &[(u32, f32)],
    rate_error: Option<&f64>,
    k: f64,
    w_max: f64,
    bound: &PlasticityBound,
) -> Option<(f64, f64)> {
    let e = match rate_error {
        Some(e) if e.is_finite() && *e != 0.0 => e.clamp(-1.0, 1.0),
        _ => return None,
    };
    let up = libm::exp(k * e);
    let down = libm::exp(-k * e);
    let mut before = 0.0;
    let mut after = 0.0;
    let mut cursor = 0usize;
    for (col, w) in synapses {
        if *w == 0.0 {
            continue;
        }
        let magnitude = w.abs();
        let scaled = magnitude * if *w > 0.0 { up } else { down };
        let c = col as u32;
        while cursor < row_refs.len() && row_refs[cursor].0 < c {
            cursor += 1;
        }
        let (lo, hi) = if cursor < row_refs.len() && row_refs[cursor].0 == c {
            let r = (row_refs[cursor].1 as f64).abs();
            let lo = (bound.lo.max(0.0) * r).max(SILENT_SYNAPSE_FLOOR);
            let hi = (bound.hi * r).max(lo);
            (lo.min(magnitude), hi.max(magnitude))
        } else {
            let hi = w_max.abs().max(magnitude);
            (SILENT_SYNAPSE_FLOOR.min(hi), hi)
        };
        *w = scaled.clamp(lo, hi).copysign(*w);
        before += magnitude;
        after += w.abs();
    }
    Some((before, after))
}

fn add_row_totals(sums: Vec<Option<(f64, f64)>>, totals: Option<&mut [(f64, f64)]>) {
    if let Some(t) = totals {
        for (j, s) in sums.into_iter().enumerate() {
            if let (Some((before, after)), Some(t)) = (s, t.get_mut(j)) {
                t.0 += before;
                t.1 += after;
            }
        }
    }
}

/// [`super::maintenance::homeostatic_scale_rows_tracked_par`] with per-edge
/// bounds: a synapse with a reference is scaled within `[lo, hi] x |w0|`
/// (never truncated if already outside), one without keeps the original
/// bound `[SILENT_SYNAPSE_FLOOR, max(w_max, |w|)]`. Per-row totals as there.
#[allow(clippy::too_many_arguments)]
pub fn homeostatic_scale_rows_per_edge(
    mat: &mut Array2<f64>,
    refs: &mut EdgeReferences,
    rate_error: &[f64],
    k: f64,
    w_max: f64,
    bound: &PlasticityBound,
    totals: Option<&mut [(f64, f64)]>,
    parallel: bool,
) {
    if k <= 0.0 || mat.is_empty() || refs.rows.len() != mat.nrows() {
        return;
    }
    let sums = map_rows_with_refs(mat, refs, parallel, |j, mut row, row_refs| {
        homeostat_row_per_edge(
            &mut row.iter_mut().enumerate(),
            row_refs,
            rate_error.get(j),
            k,
            w_max,
            bound,
        )
    });
    add_row_totals(sums, totals);
}

/// [`homeostatic_scale_rows_per_edge`] on a sparse matrix.
#[allow(clippy::too_many_arguments)]
pub fn homeostatic_scale_sparse_rows_per_edge(
    mat: &mut SparseRows,
    refs: &mut EdgeReferences,
    rate_error: &[f64],
    k: f64,
    w_max: f64,
    bound: &PlasticityBound,
    totals: Option<&mut [(f64, f64)]>,
    parallel: bool,
) {
    if k <= 0.0 || mat.nrows() == 0 || mat.ncols() == 0 || refs.rows.len() != mat.nrows() {
        return;
    }
    let sums = map_sparse_rows_with_refs(mat, refs, parallel, |j, row, row_refs| {
        with_sparse_synapses(row, |syn| {
            homeostat_row_per_edge(syn, row_refs, rate_error.get(j), k, w_max, bound)
        })
    });
    add_row_totals(sums, totals);
}

/// Per-cell signals of one dopamine-gated site over one matrix (rows are
/// postsynaptic cells, columns presynaptic).
#[derive(Clone, Copy, Debug)]
pub struct DopamineSiteSignals<'a> {
    /// Rows that are the site's postsynaptic cells.
    pub row_post: &'a [bool],
    /// Columns that are the site's presynaptic cells.
    pub col_pre: &'a [bool],
    /// Presynaptic activity this step per column (spike flag or graded).
    pub pre_spike: &'a [f64],
    /// Presynaptic eligibility trace per column (before this step's spike).
    pub pre_eligibility: &'a [f64],
    /// Dopamine released onto each postsynaptic row this step.
    pub dopamine_now: &'a [f64],
    /// Dopamine trace per row (before this step's release).
    pub dopamine_trace: &'a [f64],
}

/// One postsynaptic row of the mushroom-body rule. Returns (synapses
/// changed, summed |change in efficacy|).
#[allow(clippy::too_many_arguments)]
fn dopamine_site_row<'a>(
    synapses: &mut dyn Iterator<Item = (usize, &'a mut f64)>,
    mut row_refs: Option<&mut Vec<(u32, f32)>>,
    sig: &DopamineSiteSignals<'_>,
    row: usize,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
) -> (usize, f64) {
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
    let flag = |v: &[bool], i: usize| v.get(i).copied().unwrap_or(false);
    if !flag(sig.row_post, row) {
        return (0, 0.0);
    }
    let da = at(sig.dopamine_now, row);
    let d_trace = at(sig.dopamine_trace, row);
    if da == 0.0 && d_trace == 0.0 {
        return (0, 0.0);
    }
    let mut cursor = 0usize;
    let mut changed = 0usize;
    let mut moved = 0.0;
    for (col, w) in synapses {
        let current = *w;
        if current == 0.0 || !flag(sig.col_pre, col) {
            continue;
        }
        let term = da * at(sig.pre_eligibility, col) - at(sig.pre_spike, col) * d_trace;
        if term == 0.0 {
            continue;
        }
        let delta = -eta * term;
        if !(current.is_finite() && delta.is_finite()) {
            continue;
        }
        let next = match row_refs.as_deref_mut() {
            Some(r) => {
                step_with_reference(r, &mut cursor, col, current, delta, w_min, w_max, bound)
            }
            None => apply_weight_delta(current, delta, w_min, w_max),
        };
        if next != current {
            changed += 1;
            moved += (next - current).abs();
        }
        *w = next;
    }
    (changed, moved)
}

fn sum_site_rows(per_row: Vec<(usize, f64)>) -> (usize, f64) {
    per_row
        .into_iter()
        .fold((0, 0.0), |(n, s), (dn, ds)| (n + dn, s + ds))
}

/// The mushroom-body rule of [`crate::config::DopamineGatedSite`] on one
/// matrix: for every existing synapse from a presynaptic site cell onto a
/// postsynaptic one, `delta = -eta x (dopamine_now_j x e_i - s_i x
/// dopamine_trace_j)`, bounded per edge when `refs` is given and by the
/// global clamp otherwise. Presynaptic activity followed by dopamine
/// depresses; dopamine followed by presynaptic activity potentiates.
/// Returns (synapses changed, summed |change in efficacy|).
#[allow(clippy::too_many_arguments)]
pub fn apply_dopamine_site_rows(
    mat: &mut Array2<f64>,
    refs: Option<&mut EdgeReferences>,
    sig: &DopamineSiteSignals<'_>,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
    parallel: bool,
) -> (usize, f64) {
    let per_row: Vec<(usize, f64)> = match refs {
        Some(r) if r.rows.len() == mat.nrows() => {
            map_rows_with_refs(mat, r, parallel, |j, mut row, rr| {
                dopamine_site_row(
                    &mut row.iter_mut().enumerate(),
                    Some(rr),
                    sig,
                    j,
                    eta,
                    w_min,
                    w_max,
                    bound,
                )
            })
        }
        _ => super::maintenance::map_rows_mut(mat, parallel, |j, mut row| {
            dopamine_site_row(
                &mut row.iter_mut().enumerate(),
                None,
                sig,
                j,
                eta,
                w_min,
                w_max,
                bound,
            )
        }),
    };
    sum_site_rows(per_row)
}

/// [`apply_dopamine_site_rows`] on a sparse matrix (its stored synapses).
#[allow(clippy::too_many_arguments)]
pub fn apply_dopamine_site_sparse_rows(
    mat: &mut SparseRows,
    refs: Option<&mut EdgeReferences>,
    sig: &DopamineSiteSignals<'_>,
    eta: f64,
    w_min: f64,
    w_max: f64,
    bound: &PlasticityBound,
    parallel: bool,
) -> (usize, f64) {
    let per_row: Vec<(usize, f64)> = match refs {
        Some(r) if r.rows.len() == mat.nrows() => {
            map_sparse_rows_with_refs(mat, r, parallel, |j, row, rr| {
                with_sparse_synapses(row, |syn| {
                    dopamine_site_row(syn, Some(rr), sig, j, eta, w_min, w_max, bound)
                })
            })
        }
        _ => map_sparse_rows_mut(mat, parallel, |j, row| {
            with_sparse_synapses(row, |syn| {
                dopamine_site_row(syn, None, sig, j, eta, w_min, w_max, bound)
            })
        }),
    };
    sum_site_rows(per_row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::array;

    fn per_edge() -> PlasticityBound {
        PlasticityBound {
            mode: "per_edge".into(),
            ..PlasticityBound::default()
        }
    }

    #[test]
    fn default_bound_is_global() {
        assert!(!PlasticityBound::default().per_edge());
        assert!(per_edge().per_edge());
    }

    #[test]
    fn per_edge_keeps_sign_scale_and_window() {
        let b = per_edge();
        // A strong imported excitatory edge (w0 = 10) potentiates and
        // depresses around 10, never toward the global clamp of 1.
        let up = apply_per_edge_delta(10.0, 0.01, 10.0, &b);
        assert!(up > 10.0 && up < 18.0);
        let down = apply_per_edge_delta(10.0, -0.01, 10.0, &b);
        assert!(down < 10.0 && down > 2.0);
        // Steps are relative: the same delta moves w0 = 0.05 by the same fraction.
        let small = apply_per_edge_delta(0.05, 0.01, 0.05, &b);
        assert!(((up - 10.0) / 10.0 - (small - 0.05) / 0.05).abs() < 1e-6);
        // Inhibitory: potentiation makes it more negative, sign never flips.
        let inh = apply_per_edge_delta(-4.0, 0.02, -4.0, &b);
        assert!(inh < -4.0);
        let inh_down = apply_per_edge_delta(-4.0, -1e6, -4.0, &b);
        assert!(inh_down < 0.0 && (inh_down + 0.8).abs() < 1e-9); // lo = 0.2 x 4
        // Hard window edges.
        assert!((apply_per_edge_delta(10.0, 1e6, 10.0, &b) - 18.0).abs() < 1e-9);
        assert!((apply_per_edge_delta(10.0, -1e6, 10.0, &b) - 2.0).abs() < 1e-9);
        // Absent synapses stay absent.
        assert_eq!(apply_per_edge_delta(0.0, 1.0, 3.0, &b), 0.0);
    }

    #[test]
    fn balanced_soft_bounded_steps_settle_at_the_reference() {
        // lo + hi = 2 with mu = 1: equal potentiation and depression keep a
        // synapse at w0, and pull a displaced one back toward it.
        let b = per_edge();
        let mut w = 10.0;
        for _ in 0..10_000 {
            w = apply_per_edge_delta(w, 0.003, 10.0, &b);
            w = apply_per_edge_delta(w, -0.003, 10.0, &b);
        }
        assert!((w - 10.0).abs() < 0.05, "settled at {w}");
        let mut displaced = 16.0;
        for _ in 0..10_000 {
            displaced = apply_per_edge_delta(displaced, 0.003, 10.0, &b);
            displaced = apply_per_edge_delta(displaced, -0.003, 10.0, &b);
        }
        assert!(
            (displaced - 10.0).abs() < 0.1,
            "displaced settled at {displaced}"
        );
    }

    #[test]
    fn out_of_window_magnitude_is_not_truncated() {
        let b = per_edge();
        // 25 against a window of [2, 18]: a zero step keeps it, potentiation
        // cannot raise it, depression moves it back.
        assert_eq!(apply_per_edge_delta(25.0, 0.0, 10.0, &b), 25.0);
        assert_eq!(apply_per_edge_delta(25.0, 0.5, 10.0, &b), 25.0);
        assert!(apply_per_edge_delta(25.0, -0.01, 10.0, &b) < 25.0);
    }

    #[test]
    fn references_capture_fit_and_follow_removals() {
        let m = array![[0.0, 2.0, 0.0], [5.0, 0.0, -1.5], [0.0, 0.0, 0.0]];
        let mut r = EdgeReferences::capture(&m);
        assert_eq!(r.entries(), 3);
        assert_eq!(r.get(0, 1), Some(2.0));
        assert_eq!(r.get(1, 2), Some(-1.5));
        assert_eq!(r.get(2, 0), None);
        // Growth appends a row and a column.
        assert!(r.fit(4, 4));
        assert_eq!(r.rows.len(), 4);
        // Removing column 1 drops (0,1) and shifts (1,2) to (1,1).
        r.remove_col(1);
        assert_eq!(r.get(0, 1), None);
        assert_eq!(r.get(1, 1), Some(-1.5));
        assert_eq!(r.cols, 3);
        r.remove_row(0);
        assert_eq!(r.get(0, 0), Some(5.0));
        // A matrix cut behind the references' back is detected.
        assert!(!r.fit(2, 3));
    }

    fn terms_for(m: &Array2<f64>, pre: f64, post: f64, pt: f64, qt: f64) -> PlasticityTerms {
        PlasticityTerms {
            pre: vec![pre; m.ncols()],
            pre_trace: vec![pt; m.ncols()],
            post: vec![post; m.nrows()],
            post_trace: vec![qt; m.nrows()],
            row_learns: None,
            col_learns: None,
        }
    }

    #[test]
    fn matrix_plasticity_per_edge_keeps_strong_edges() {
        // A strong edge (8.0) and a weak one (0.1) under net depression:
        // the global clamp ratchets the strong edge toward 1, per-edge keeps
        // it within [0.2, 1.8] x 8 and moving at the weak edge's rate.
        let base = array![[8.0, 0.1], [0.0, -3.0]];
        let terms = terms_for(&base, 1.0, 1.0, 0.0, 0.5); // pre spike after post: LTD
        let mut global = base.clone();
        let mut edge = base.clone();
        let mut refs = EdgeReferences::capture(&base);
        let b = per_edge();
        for _ in 0..2000 {
            crate::aarnn::maintenance::apply_matrix_plasticity(
                &mut global,
                &terms,
                PlasticityRule::Stdp,
                0.01,
                0.0,
                1.0,
                false,
            );
            apply_matrix_plasticity_per_edge(
                &mut edge,
                &mut refs,
                &terms,
                PlasticityRule::Stdp,
                0.01,
                0.0,
                1.0,
                &b,
                false,
            );
        }
        assert!(
            global[(0, 0)] <= 1.0 + 1e-9,
            "global ratchet {}",
            global[(0, 0)]
        );
        assert!(
            edge[(0, 0)] >= 1.6 - 1e-9,
            "per-edge floor 0.2 x 8: {}",
            edge[(0, 0)]
        );
        let rel_strong = edge[(0, 0)] / 8.0;
        let rel_weak = edge[(0, 1)] / 0.1;
        assert!((rel_strong - rel_weak).abs() < 1e-6);
        assert!(edge[(1, 1)] < 0.0);
        assert_eq!(edge[(1, 0)], 0.0);
    }

    #[test]
    fn matrix_plasticity_per_edge_is_parallel_invariant() {
        let mut m = Array2::<f64>::zeros((64, 48));
        for ((r, c), w) in m.indexed_iter_mut() {
            if (r * 7 + c * 3) % 5 == 0 {
                *w = ((r + 2 * c) % 11) as f64 * 0.7 - 3.0;
            }
        }
        let mut terms = terms_for(&m, 0.0, 0.0, 0.0, 0.0);
        for (i, v) in terms.pre.iter_mut().enumerate() {
            *v = (i % 3 == 0) as u8 as f64;
        }
        for (i, v) in terms.pre_trace.iter_mut().enumerate() {
            *v = (i % 4) as f64 * 0.2;
        }
        for (j, v) in terms.post.iter_mut().enumerate() {
            *v = (j % 2) as f64;
        }
        for (j, v) in terms.post_trace.iter_mut().enumerate() {
            *v = (j % 5) as f64 * 0.1;
        }
        let b = per_edge();
        let (mut a, mut b2) = (m.clone(), m.clone());
        let (mut ra, mut rb) = (EdgeReferences::capture(&m), EdgeReferences::capture(&m));
        for _ in 0..50 {
            apply_matrix_plasticity_per_edge(
                &mut a,
                &mut ra,
                &terms,
                PlasticityRule::Stdp,
                0.02,
                0.0,
                1.0,
                &b,
                false,
            );
            apply_matrix_plasticity_per_edge(
                &mut b2,
                &mut rb,
                &terms,
                PlasticityRule::Stdp,
                0.02,
                0.0,
                1.0,
                &b,
                true,
            );
        }
        assert!(
            a.iter()
                .zip(b2.iter())
                .all(|(x, y)| x.to_bits() == y.to_bits())
        );
        assert_eq!(ra, rb);
    }

    #[test]
    fn unreferenced_strong_synapse_takes_its_own_reference() {
        // A synapse born after the references (an inherited share of a strong
        // connection, 4.0) is not worn down to the global clamp.
        let mut m = array![[4.0, 0.3]];
        let mut refs = EdgeReferences {
            cols: 2,
            rows: vec![vec![]],
        };
        let terms = terms_for(&m, 1.0, 1.0, 0.0, 0.5);
        let b = per_edge();
        for _ in 0..3000 {
            apply_matrix_plasticity_per_edge(
                &mut m,
                &mut refs,
                &terms,
                PlasticityRule::Stdp,
                0.01,
                0.0,
                1.0,
                &b,
                false,
            );
        }
        assert_eq!(refs.get(0, 0), Some(4.0));
        assert!(m[(0, 0)] >= 0.8 - 1e-9);
        // The weak newborn (0.3 <= w_max) keeps the global rule (floor, no reference).
        assert_eq!(refs.get(0, 1), None);
        assert!(m[(0, 1)] < 0.3);
    }

    #[test]
    fn homeostat_per_edge_scales_strong_edges_both_ways() {
        let base = array![[6.0, -2.0, 0.0]];
        let mut refs = EdgeReferences::capture(&base);
        let b = per_edge();
        // Too quiet (positive error): excitation up, inhibition down.
        let mut m = base.clone();
        for _ in 0..200 {
            homeostatic_scale_rows_per_edge(&mut m, &mut refs, &[1.0], 0.01, 1.0, &b, None, false);
        }
        assert!(m[(0, 0)] > 6.0 && m[(0, 0)] <= 1.8 * 6.0 + 1e-9);
        assert!(m[(0, 1)] > -2.0 && m[(0, 1)] < 0.0);
        assert_eq!(m[(0, 2)], 0.0);
        // The global homeostat could not raise the 6.0 edge above itself.
        let mut g = base.clone();
        crate::aarnn::maintenance::homeostatic_scale_rows_tracked_par(
            &mut g,
            &[1.0],
            0.01,
            1.0,
            None,
            false,
        );
        assert_eq!(g[(0, 0)], 6.0);
    }

    fn site_signals<'a>(
        row_post: &'a [bool],
        col_pre: &'a [bool],
        pre_spike: &'a [f64],
        pre_elig: &'a [f64],
        da_now: &'a [f64],
        da_trace: &'a [f64],
    ) -> DopamineSiteSignals<'a> {
        DopamineSiteSignals {
            row_post,
            col_pre,
            pre_spike,
            pre_eligibility: pre_elig,
            dopamine_now: da_now,
            dopamine_trace: da_trace,
        }
    }

    #[test]
    fn dopamine_site_timing_sets_the_sign() {
        // Row 0 is an MBON, columns 0..2 are KCs, column 2 is not in the site.
        let base = array![[2.0, 2.0, 2.0], [2.0, 2.0, 2.0]];
        let post = [true, false];
        let pre = [true, true, false];
        let b = per_edge();
        // Forward pairing: KC 0 active earlier (eligibility), dopamine now -> LTD.
        let mut m = base.clone();
        let mut refs = EdgeReferences::capture(&base);
        let (n, moved) = apply_dopamine_site_rows(
            &mut m,
            Some(&mut refs),
            &site_signals(
                &post,
                &pre,
                &[0.0, 0.0, 0.0],
                &[1.0, 0.0, 1.0],
                &[1.0, 0.0],
                &[0.0, 0.0],
            ),
            0.05,
            0.0,
            1.0,
            &b,
            false,
        );
        assert_eq!(n, 1);
        assert!(moved > 0.0);
        assert!(m[(0, 0)] < 2.0, "forward pairing depresses");
        assert_eq!(m[(0, 1)], 2.0, "inactive KC unchanged");
        assert_eq!(m[(0, 2)], 2.0, "non-site input unchanged");
        assert_eq!(m.row(1), base.row(1), "non-MBON row unchanged");
        // Backward pairing: dopamine earlier (trace), KC 1 spikes now -> LTP.
        let mut m2 = base.clone();
        let mut refs2 = EdgeReferences::capture(&base);
        apply_dopamine_site_rows(
            &mut m2,
            Some(&mut refs2),
            &site_signals(
                &post,
                &pre,
                &[0.0, 1.0, 0.0],
                &[0.0, 0.0, 0.0],
                &[0.0, 0.0],
                &[1.0, 0.0],
            ),
            0.05,
            0.0,
            1.0,
            &b,
            false,
        );
        assert!(m2[(0, 1)] > 2.0, "backward pairing potentiates");
        assert_eq!(m2[(0, 0)], 2.0);
        // No dopamine: nothing learns, however active the KCs.
        let mut m3 = base.clone();
        let (n3, _) = apply_dopamine_site_rows(
            &mut m3,
            None,
            &site_signals(
                &post,
                &pre,
                &[1.0, 1.0, 1.0],
                &[3.0, 3.0, 3.0],
                &[0.0, 0.0],
                &[0.0, 0.0],
            ),
            0.05,
            0.0,
            1.0,
            &b,
            false,
        );
        assert_eq!(n3, 0);
        assert_eq!(m3, base);
    }

    /// A matrix with strong, weak, inhibitory and absent synapses, its
    /// learning terms and a dopamine site over it.
    fn mixed_matrix() -> Array2<f64> {
        let mut m = Array2::<f64>::zeros((40, 36));
        for ((r, c), w) in m.indexed_iter_mut() {
            if (r * 5 + c * 7) % 4 == 0 {
                *w = ((r * 3 + c) % 13) as f64 * 0.9 - 4.0;
            }
        }
        m
    }

    fn bits(m: &Array2<f64>) -> Vec<u64> {
        m.iter().map(|x| x.to_bits()).collect()
    }

    #[test]
    fn sparse_references_match_dense() {
        let m = mixed_matrix();
        let sp = SparseRows::from_dense(&m);
        assert_eq!(
            EdgeReferences::capture_sparse(&sp),
            EdgeReferences::capture(&m)
        );
        let mut a = PlasticReferences::capture(&m, &[], &[], std::slice::from_ref(&m), &m);
        let mut b = a.clone();
        assert!(a.fit(&m, &[], &[], std::slice::from_ref(&m), &m));
        assert!(b.fit_dims(m.dim(), &[], &[], &[m.dim()], m.dim()));
        assert_eq!(a, b);
        assert!(!b.fit_dims((m.nrows() - 1, m.ncols()), &[], &[], &[m.dim()], m.dim()));
    }

    #[test]
    fn sparse_per_edge_kernels_are_bit_identical_to_dense() {
        let base = mixed_matrix();
        let b = per_edge();
        let mut terms = terms_for(&base, 0.0, 0.0, 0.0, 0.0);
        for (i, v) in terms.pre.iter_mut().enumerate() {
            *v = (i % 3 == 0) as u8 as f64;
        }
        for (i, v) in terms.pre_trace.iter_mut().enumerate() {
            *v = (i % 4) as f64 * 0.2;
        }
        for (j, v) in terms.post.iter_mut().enumerate() {
            *v = (j % 2) as f64;
        }
        for (j, v) in terms.post_trace.iter_mut().enumerate() {
            *v = (j % 5) as f64 * 0.1;
        }
        // References taken before a newborn strong synapse appears, so the
        // "takes its own reference" path runs in both forms.
        let mut dense = base.clone();
        let mut refs_d = EdgeReferences::capture(&base);
        dense[(3, 1)] = 6.5;
        let mut sparse = SparseRows::from_dense(&dense);
        let mut refs_s = refs_d.clone();
        for parallel in [false, true] {
            for _ in 0..20 {
                let vd = apply_matrix_plasticity_per_edge(
                    &mut dense,
                    &mut refs_d,
                    &terms,
                    PlasticityRule::Stdp,
                    0.02,
                    0.0,
                    1.0,
                    &b,
                    parallel,
                );
                let vs = apply_sparse_plasticity_per_edge(
                    &mut sparse,
                    &mut refs_s,
                    &terms,
                    PlasticityRule::Stdp,
                    0.02,
                    0.0,
                    1.0,
                    &b,
                    parallel,
                );
                assert_eq!(vd, vs);
            }
            let err: Vec<f64> = (0..base.nrows())
                .map(|j| (j as f64 - 20.0) / 20.0)
                .collect();
            let mut td = vec![(0.0, 0.0); base.nrows()];
            let mut ts = td.clone();
            homeostatic_scale_rows_per_edge(
                &mut dense,
                &mut refs_d,
                &err,
                0.05,
                1.0,
                &b,
                Some(&mut td),
                parallel,
            );
            homeostatic_scale_sparse_rows_per_edge(
                &mut sparse,
                &mut refs_s,
                &err,
                0.05,
                1.0,
                &b,
                Some(&mut ts),
                parallel,
            );
            assert_eq!(td, ts);
            let post: Vec<bool> = (0..base.nrows()).map(|j| j % 3 == 0).collect();
            let pre: Vec<bool> = (0..base.ncols()).map(|i| i % 2 == 0).collect();
            let spike: Vec<f64> = (0..base.ncols())
                .map(|i| (i % 5 == 0) as u8 as f64)
                .collect();
            let elig: Vec<f64> = (0..base.ncols()).map(|i| (i % 7) as f64 * 0.1).collect();
            let da: Vec<f64> = (0..base.nrows()).map(|j| (j % 4) as f64 * 0.3).collect();
            let da_tr: Vec<f64> = (0..base.nrows()).map(|j| (j % 3) as f64 * 0.2).collect();
            let sig = site_signals(&post, &pre, &spike, &elig, &da, &da_tr);
            for with_refs in [true, false] {
                let (rd, rs) = if with_refs {
                    (Some(&mut refs_d), Some(&mut refs_s))
                } else {
                    (None, None)
                };
                let d =
                    apply_dopamine_site_rows(&mut dense, rd, &sig, 0.05, 0.0, 1.0, &b, parallel);
                let s = apply_dopamine_site_sparse_rows(
                    &mut sparse,
                    rs,
                    &sig,
                    0.05,
                    0.0,
                    1.0,
                    &b,
                    parallel,
                );
                assert_eq!(d.0, s.0);
                assert_eq!(d.1.to_bits(), s.1.to_bits());
            }
        }
        assert_eq!(bits(&sparse.to_dense()), bits(&dense));
        assert_eq!(refs_s, refs_d);
        assert_eq!(refs_d.get(3, 1), Some(6.5));
    }
}
