// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Row-parallel kernels for the dense per-matrix passes of a step.
//!
//! Every pass here works one weight-matrix row (the synapses onto one cell)
//! at a time, and a row is always processed by the same sequential code, so
//! running rows on the Rayon pool never changes a result: there is no
//! reduction across rows and no order-dependent floating-point sum.
//!
//! The slow homeostatic passes (row-sum synaptic scaling, the Dale pass)
//! also come in an `_over(steps)` form that applies `steps` per-step
//! applications at once with the same per-second effect:
//!
//! - synaptic scaling multiplies a row by a factor that depends only on the
//!   row's summed magnitude, so `steps` applications are one multiplication
//!   by the product of the per-step factors, found by iterating the scalar
//!   row-sum recursion (exact up to rounding while no synapse is held at the
//!   `w_max` bound; [`slow_maintenance_rows`] scales a row that reaches the
//!   bound step by step);
//! - the Dale pass is idempotent after one application when the strictness
//!   is at least 0.5 (a wrong-signed synapse is flipped, or silenced at
//!   exactly 0.5); a softer strictness relaxes a wrong sign geometrically,
//!   which the closed form `1 - (1 - 2s)^steps` reproduces.
//!
//! Connection-presence counters are credited lazily through
//! [`PresenceTrack`]: each row keeps the step it was credited up to and the
//! presence of its synapses then (one bit each), so a flush credits the
//! pending steps exactly, and a structural write flushes only the rows it
//! touched.

use ndarray::{Array1, Array2, ArrayView1, ArrayViewMut1, Axis, Zip, s};

use super::plasticity::{PlasticityRule, SILENT_SYNAPSE_FLOOR, apply_weight_delta, weight_delta};
use super::sparse::{Csr, SparseRow, SparseRows};

/// Magnitude above which a stored weight counts as a present synapse
/// (the connection-presence and synapse-count convention).
pub const PRESENCE_EPSILON: f64 = 1.0e-8;

/// Whether (and above which size) a dense matrix pass runs on Rayon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowParallelism {
    pub enabled: bool,
    /// Smallest `rows * cols` worth parallelising
    /// (`NM_SIM_PAR_MATRIX_COLD`/`_HOT`).
    pub min_cells: usize,
}

impl RowParallelism {
    pub const SERIAL: Self = Self {
        enabled: false,
        min_cells: usize::MAX,
    };

    #[inline]
    pub fn for_matrix<T>(self, mat: &Array2<T>) -> bool {
        self.enabled && mat.nrows() > 1 && mat.len() >= self.min_cells
    }
}

/// Apply `f(row_index, row)` to every row of `mat`, on the Rayon pool when
/// `parallel` (and the `parallel` feature) is on.
pub fn for_each_row_mut<F>(mat: &mut Array2<f64>, parallel: bool, f: F)
where
    F: Fn(usize, ArrayViewMut1<'_, f64>) + Sync + Send,
{
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        mat.axis_iter_mut(Axis(0))
            .into_par_iter()
            .enumerate()
            .for_each(|(j, row)| f(j, row));
        return;
    }
    let _ = parallel;
    for (j, row) in mat.axis_iter_mut(Axis(0)).enumerate() {
        f(j, row);
    }
}

/// [`for_each_row_mut`] that also returns one value per row, in row order.
pub fn map_rows_mut<F, T>(mat: &mut Array2<f64>, parallel: bool, f: F) -> Vec<T>
where
    F: Fn(usize, ArrayViewMut1<'_, f64>) -> T + Sync + Send,
    T: Send,
{
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        return mat
            .axis_iter_mut(Axis(0))
            .into_par_iter()
            .enumerate()
            .map(|(j, row)| f(j, row))
            .collect();
    }
    let _ = parallel;
    mat.axis_iter_mut(Axis(0))
        .enumerate()
        .map(|(j, row)| f(j, row))
        .collect()
}

/// Per-cell terms of one matrix's long-term plasticity update. Every rule
/// reads a presynaptic value per column and a postsynaptic value per row,
/// so the terms are gathered once per matrix instead of once per synapse.
/// Missing entries read as zero, as before.
#[derive(Clone, Debug, Default)]
pub struct PlasticityTerms {
    /// Presynaptic activity per column (spike flag or graded activity).
    pub pre: Vec<f64>,
    /// Presynaptic trace per column.
    pub pre_trace: Vec<f64>,
    /// Postsynaptic activity per row.
    pub post: Vec<f64>,
    /// Postsynaptic trace per row.
    pub post_trace: Vec<f64>,
    /// Rows (cells) that learn; `None` = every row.
    pub row_learns: Option<Vec<bool>>,
    /// Presynaptic columns whose synapses learn; `None` = every column.
    pub col_learns: Option<Vec<bool>>,
}

/// Long-term plasticity applied in place to the existing synapses of one
/// matrix: the result of building every proposal
/// ([`WeightProposal`](super::plasticity::WeightProposal)) and committing
/// it, without the proposal list. A zero weight is an absent synapse and is
/// never touched; every other weight of a learning row and column gets
/// `apply_weight_delta(w, weight_delta(..))`, including a zero delta (which
/// still lifts a silenced synapse to the floor). A non-finite delta leaves
/// its synapse unchanged (the commit used to reject the whole batch).
/// Returns the number of synapses visited.
pub fn apply_matrix_plasticity(
    mat: &mut Array2<f64>,
    terms: &PlasticityTerms,
    rule: PlasticityRule,
    eta: f64,
    w_min: f64,
    w_max: f64,
    parallel: bool,
) -> usize {
    let cols = mat.ncols();
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
    let pre: Vec<f64> = (0..cols).map(|i| at(&terms.pre, i)).collect();
    let pre_trace: Vec<f64> = (0..cols).map(|i| at(&terms.pre_trace, i)).collect();
    let col_learns = terms.col_learns.as_deref();
    let visited = map_rows_mut(mat, parallel, |row, mut weights| {
        if terms
            .row_learns
            .as_deref()
            .is_some_and(|learns| !learns.get(row).copied().unwrap_or(false))
        {
            return 0usize;
        }
        let post = at(&terms.post, row);
        let post_trace = at(&terms.post_trace, row);
        let mut visited = 0usize;
        for (col, w) in weights.iter_mut().enumerate() {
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
                pre[col],
                post,
                pre_trace[col],
                post_trace,
                current,
            );
            if current.is_finite() && delta.is_finite() {
                *w = apply_weight_delta(current, delta, w_min, w_max);
            }
        }
        visited
    });
    visited.into_iter().sum()
}

/// Per-step decay of the adaptive-threshold offsets and the homeostatic
/// rate estimates: the runner's CPU path and the reference the gate holds
/// the `homeostasis_decay` kernel to.
pub fn homeostasis_decay_reference(
    threshold: &mut [f64],
    rates: &mut [f64],
    threshold_decay: f64,
    rate_decay: f64,
    update_threshold: bool,
    update_rate: bool,
) {
    if update_threshold {
        for value in threshold.iter_mut() {
            *value *= threshold_decay;
        }
    }
    if update_rate {
        for value in rates.iter_mut() {
            *value *= rate_decay;
        }
    }
}

/// The spike phase of homeostasis: a spike raises the cell's rate estimate
/// by `1 - rate_decay`, and the threshold offset moves by `gain` times the
/// rate error. The runner's CPU path and the reference the gate holds the
/// `homeostasis_spikes` kernel to.
pub fn homeostasis_spikes_reference(
    threshold: &mut [f64],
    rates: &mut [f64],
    spikes: &[i8],
    rate_decay: f64,
    target: f64,
    gain: f64,
    update_rate: bool,
) {
    if !update_rate {
        return;
    }
    let n = threshold.len().min(rates.len()).min(spikes.len());
    for index in 0..n {
        if spikes[index] != 0 {
            rates[index] += 1.0 - rate_decay;
        }
        let error = rates[index] - target;
        threshold[index] += gain * error;
    }
}

/// One row of per-cell multiplicative homeostatic scaling (see
/// [`super::plasticity::homeostatic_scale_rows`]); returns the row's summed
/// magnitude before and after.
#[inline]
pub fn homeostatic_scale_row(
    mut row: ArrayViewMut1<'_, f64>,
    rate_error: f64,
    k: f64,
    w_max: f64,
) -> (f64, f64) {
    let e = rate_error.clamp(-1.0, 1.0);
    let up = libm::exp(k * e);
    let down = libm::exp(-k * e);
    let mut before = 0.0;
    let mut after = 0.0;
    for w in row.iter_mut() {
        if *w == 0.0 {
            continue;
        }
        let magnitude = w.abs();
        let scaled = magnitude * if *w > 0.0 { up } else { down };
        let hi = w_max.abs().max(magnitude);
        *w = scaled.clamp(SILENT_SYNAPSE_FLOOR.min(hi), hi).copysign(*w);
        before += magnitude;
        after += w.abs();
    }
    (before, after)
}

/// Row-parallel [`super::plasticity::homeostatic_scale_rows_tracked`]:
/// identical weights and per-row totals.
pub fn homeostatic_scale_rows_tracked_par(
    mat: &mut Array2<f64>,
    rate_error: &[f64],
    k: f64,
    w_max: f64,
    totals: Option<&mut [(f64, f64)]>,
    parallel: bool,
) {
    if k <= 0.0 || mat.is_empty() {
        return;
    }
    let sums = map_rows_mut(mat, parallel, |j, row| match rate_error.get(j) {
        Some(e) if e.is_finite() && *e != 0.0 => Some(homeostatic_scale_row(row, *e, k, w_max)),
        _ => None,
    });
    if let Some(t) = totals {
        for (j, s) in sums.into_iter().enumerate() {
            if let (Some((before, after)), Some(t)) = (s, t.get_mut(j)) {
                t.0 += before;
                t.1 += after;
            }
        }
    }
}

/// Product of the per-step factors of `steps` row-sum scaling steps that
/// start from summed magnitude `sum_abs` and move it toward `desired`
/// (target x budget) with `strength` per step, each step's ratio clamped to
/// `[0.25, 4]` as in a single step. One step returns exactly the
/// single-step factor.
pub fn row_scaling_factor_over(sum_abs: f64, desired: f64, strength: f64, steps: u32) -> f64 {
    let mut sum = sum_abs;
    let mut factor = 1.0f64;
    for _ in 0..steps.max(1) {
        if sum <= 1.0e-9 {
            break;
        }
        let ratio = (desired / sum).clamp(0.25, 4.0);
        let scale = 1.0 + strength * (ratio - 1.0);
        factor *= scale;
        sum *= scale;
    }
    factor
}

/// Row-sum synaptic scaling toward a per-cell target, `steps` per-step
/// applications at once (see [`super::plasticity::apply_budgeted_synaptic_scaling_rows`],
/// which is `steps = 1`), with the closed-form factor for every row.
#[allow(clippy::too_many_arguments)]
pub fn apply_budgeted_synaptic_scaling_rows_over(
    mat: &mut Array2<f64>,
    strength: f64,
    target: f64,
    budgets: Option<&[f64]>,
    w_max: Option<f64>,
    steps: u32,
    parallel: bool,
) {
    if strength <= 0.0 || target <= 0.0 || mat.is_empty() {
        return;
    }
    for_each_row_mut(mat, parallel, |j, mut row| {
        let sum_abs = row.iter().map(|w| w.abs()).sum::<f64>();
        if sum_abs <= 1.0e-9 {
            return;
        }
        let budget = budgets
            .and_then(|b| b.get(j))
            .copied()
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(1.0);
        let scale = row_scaling_factor_over(sum_abs, target * budget, strength, steps);
        match w_max {
            Some(cap) if scale > 1.0 => {
                for w in row.iter_mut() {
                    let magnitude = w.abs();
                    let hi = cap.abs().max(magnitude);
                    *w = (magnitude * scale).min(hi).copysign(*w);
                }
            }
            _ => {
                for w in row.iter_mut() {
                    *w *= scale;
                }
            }
        }
    });
}

/// Row-sum synaptic scaling of one matrix (see
/// [`apply_budgeted_synaptic_scaling_rows_over`]).
#[derive(Clone, Copy, Debug)]
pub struct RowScaling<'a> {
    pub strength: f64,
    pub target: f64,
    /// Per-row budgets (target multiples); `None` = 1.
    pub budgets: Option<&'a [f64]>,
    /// Plastic `w_max` that scaling up never crosses; `None` = uncapped.
    pub w_max: Option<f64>,
}

/// The masked Dale blend of one matrix (see [`dale_blend_row`]).
#[derive(Clone, Copy, Debug)]
pub struct RowDale<'a> {
    pub inhibitory_mask: &'a [bool],
    pub strictness: f64,
    pub max_abs_w: f64,
}

/// One per-step row-sum scaling step of one row (the reference rule).
fn scale_row_once(
    row: &mut ArrayViewMut1<'_, f64>,
    desired: f64,
    strength: f64,
    w_max: Option<f64>,
) {
    let sum_abs = row.iter().map(|w| w.abs()).sum::<f64>();
    if sum_abs <= 1.0e-9 {
        return;
    }
    let scale = row_scaling_factor_over(sum_abs, desired, strength, 1);
    apply_row_scale(row, scale, w_max);
}

#[inline]
fn apply_row_scale(row: &mut ArrayViewMut1<'_, f64>, scale: f64, w_max: Option<f64>) {
    match w_max {
        Some(cap) if scale > 1.0 => {
            for w in row.iter_mut() {
                let magnitude = w.abs();
                let hi = cap.abs().max(magnitude);
                *w = (magnitude * scale).min(hi).copysign(*w);
            }
        }
        _ => {
            for w in row.iter_mut() {
                *w *= scale;
            }
        }
    }
}

/// One slow-maintenance pass over a matrix: `steps` per-step row-sum
/// scalings, then the Dale blend for `steps` passes, fused into one sweep
/// per row. Returns the rows in which a synapse appeared or vanished
/// (`|w| > PRESENCE_EPSILON` changed), for the presence ledger.
///
/// Scaling uses the closed form ([`row_scaling_factor_over`]) unless the
/// row grows and holds a synapse at the `w_max` cap or would carry one to
/// it within the pass; such a row is scaled step by step, as the per-step
/// schedule did, because a capped synapse stops contributing to the row's
/// growth. With `steps = 1` the result equals the separate scaling and Dale
/// passes.
pub fn slow_maintenance_rows(
    mat: &mut Array2<f64>,
    scaling: Option<RowScaling<'_>>,
    dale: Option<RowDale<'_>>,
    steps: u32,
    parallel: bool,
) -> Vec<usize> {
    let scaling = scaling.filter(|s| s.strength > 0.0 && s.target > 0.0);
    let dale = dale.filter(|d| d.strictness > 0.0);
    if mat.is_empty() || (scaling.is_none() && dale.is_none()) {
        return Vec::new();
    }
    let changed = map_rows_mut(mat, parallel, |j, row| {
        slow_maintenance_row(j, row, None, scaling, dale, steps)
    });
    changed
        .into_iter()
        .enumerate()
        .filter_map(|(j, c)| c.then_some(j))
        .collect()
}

/// One row of [`slow_maintenance_rows`]: `cols[k]` is the column of the
/// row's `k`-th value (`None`: a dense row, value `k` is column `k`).
/// Returns whether a synapse appeared or vanished.
#[inline]
fn slow_maintenance_row(
    j: usize,
    mut row: ArrayViewMut1<'_, f64>,
    cols: Option<&[u32]>,
    scaling: Option<RowScaling<'_>>,
    dale: Option<RowDale<'_>>,
    steps: u32,
) -> bool {
    let col = |i: usize| cols.map_or(i, |c| c[i] as usize);
    let mut factor = 1.0;
    let mut stepwise: Option<(f64, Vec<f64>)> = None;
    if let Some(sc) = scaling {
        let sum_abs = row.iter().map(|w| w.abs()).sum::<f64>();
        if sum_abs > 1.0e-9 {
            let budget = sc
                .budgets
                .and_then(|b| b.get(j))
                .copied()
                .filter(|b| b.is_finite() && *b > 0.0)
                .unwrap_or(1.0);
            let desired = sc.target * budget;
            factor = row_scaling_factor_over(sum_abs, desired, sc.strength, steps);
            let reaches_cap = steps > 1
                && factor > 1.0
                && sc.w_max.is_some_and(|cap| {
                    let cap = cap.abs();
                    // A synapse at or above the cap stops growing at
                    // once; one below it stops on reaching it.
                    row.iter().any(|w| {
                        let m = w.abs();
                        m > 0.0 && (m >= cap || m * factor > cap)
                    })
                });
            if reaches_cap {
                stepwise = Some((desired, row.to_vec()));
            }
        }
    }
    let mut row_changed = false;
    if let (Some((desired, before)), Some(sc)) = (stepwise, scaling) {
        for _ in 0..steps.max(1) {
            scale_row_once(&mut row, desired, sc.strength, sc.w_max);
        }
        for (i, w) in row.iter_mut().enumerate() {
            if let Some(d) = dale {
                *w = dale_blend_one(
                    *w,
                    d.inhibitory_mask.get(col(i)).copied().unwrap_or(false),
                    d,
                );
            }
            row_changed |= (before[i].abs() > PRESENCE_EPSILON) != (w.abs() > PRESENCE_EPSILON);
        }
        return row_changed;
    }
    let cap = scaling.and_then(|sc| sc.w_max).filter(|_| factor > 1.0);
    for (i, w) in row.iter_mut().enumerate() {
        let v0 = *w;
        let mut v = v0;
        if factor != 1.0 {
            v = match cap {
                Some(cap) => {
                    let magnitude = v.abs();
                    (magnitude * factor)
                        .min(cap.abs().max(magnitude))
                        .copysign(v)
                }
                None => v * factor,
            };
        }
        if let Some(d) = dale {
            v = dale_blend_one(
                v,
                d.inhibitory_mask.get(col(i)).copied().unwrap_or(false),
                d,
            );
        }
        if v.to_bits() != v0.to_bits() {
            *w = v;
            row_changed |= (v0.abs() > PRESENCE_EPSILON) != (v.abs() > PRESENCE_EPSILON);
        }
    }
    row_changed
}

#[inline]
fn dale_blend_one(v: f64, inhibitory: bool, d: RowDale<'_>) -> f64 {
    let target = if inhibitory { -v.abs() } else { v.abs() };
    let blended = v + d.strictness * (target - v);
    blended.clamp(-d.max_abs_w, d.max_abs_w)
}

/// Strictness of one Dale blend equivalent to `steps` blends of
/// `strictness`.
pub fn dale_strictness_over(strictness: f64, steps: u32) -> f64 {
    let s = strictness.clamp(0.0, 1.0);
    if steps <= 1 || s >= 0.5 {
        return s;
    }
    0.5 * (1.0 - portable_powi(1.0 - 2.0 * s, steps))
}

/// `base^exponent` by binary exponentiation, the sequence of roundings of
/// compiler-rt's `__powidf2` written out: `f64::powi` leaves the sequence
/// to the target and the compiler, so it is not reproducible across hosts.
fn portable_powi(mut base: f64, mut exponent: u32) -> f64 {
    let mut result = 1.0;
    loop {
        if exponent & 1 == 1 {
            result *= base;
        }
        exponent /= 2;
        if exponent == 0 {
            return result;
        }
        base *= base;
    }
}

/// One row of the masked Dale blend.
#[inline]
pub fn dale_blend_row(
    mut row: ArrayViewMut1<'_, f64>,
    inhibitory_mask: &[bool],
    strictness: f64,
    max_abs_w: f64,
) {
    for (i, w) in row.iter_mut().enumerate() {
        let v = *w;
        let inhibitory = inhibitory_mask.get(i).copied().unwrap_or(false);
        let target = if inhibitory { -v.abs() } else { v.abs() };
        let blended = v + strictness * (target - v);
        *w = blended.clamp(-max_abs_w, max_abs_w);
    }
}

/// Row-parallel [`super::plasticity::enforce_dale_matrix_cols_with_mask`].
pub fn enforce_dale_cols_with_mask_par(
    mat: &mut Array2<f64>,
    inhibitory_mask: &[bool],
    strictness: f64,
    max_abs_w: f64,
    parallel: bool,
) {
    if strictness <= 0.0 || mat.is_empty() {
        return;
    }
    for_each_row_mut(mat, parallel, |_, row| {
        dale_blend_row(row, inhibitory_mask, strictness, max_abs_w)
    });
}

/// Lazily credited connection presence of one weight matrix.
///
/// The presence counters count, per synapse, the steps that ended with the
/// synapse present. Instead of scanning the matrix every step, each row
/// keeps the presence clock it has been credited up to and the presence of
/// its synapses at that flush (one bit per synapse). Every step between two
/// flushes of a row ended with the presence of the earlier flush, because
/// only flagged structural writes can create or remove a synapse and those
/// flush the rows they touch at the end of their step; so a flush credits
/// `(pending - 1) * was + is` to each synapse, which is the per-step scan's
/// count exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceTrack {
    cols: usize,
    words: Array2<u64>,
    credited: Array1<u64>,
    /// Track of a sparse matrix ([`SparseRows`]): per row, the columns
    /// present at its last flush, ascending (`words` is then empty).
    sparse: Option<Vec<Vec<u32>>>,
}

impl Default for PresenceTrack {
    fn default() -> Self {
        Self {
            cols: 0,
            words: Array2::zeros((0, 0)),
            credited: Array1::zeros(0),
            sparse: None,
        }
    }
}

impl PresenceTrack {
    /// A track credited up to `clock` with the current presence of `weights`.
    pub fn from_weights(weights: &Array2<f64>, clock: u64) -> Self {
        let cols = weights.ncols();
        let mut words = Array2::<u64>::zeros((weights.nrows(), cols.div_ceil(64)));
        Zip::from(words.rows_mut())
            .and(weights.rows())
            .for_each(|mut bits, w| set_row_bits(&mut bits, w));
        Self {
            cols,
            words,
            credited: Array1::from_elem(weights.nrows(), clock),
            sparse: None,
        }
    }

    /// A track of a sparse matrix credited up to `clock` with its current
    /// presence.
    pub fn from_sparse(weights: &SparseRows, clock: u64) -> Self {
        let was = weights
            .rows
            .iter()
            .map(|row| {
                row.stored()
                    .filter(|(_, w)| w.abs() > PRESENCE_EPSILON)
                    .map(|(c, _)| c as u32)
                    .collect()
            })
            .collect();
        Self {
            cols: weights.ncols(),
            words: Array2::zeros((0, 0)),
            credited: Array1::from_elem(weights.nrows(), clock),
            sparse: Some(was),
        }
    }

    pub fn dim(&self) -> (usize, usize) {
        match &self.sparse {
            Some(was) => (was.len(), self.cols),
            None => (self.words.nrows(), self.cols),
        }
    }

    /// Heap bytes held (one bit per synapse slot plus a clock per row; a
    /// sparse track holds four bytes per present synapse instead).
    pub fn heap_bytes(&self) -> usize {
        (self.words.len() + self.credited.len()) * std::mem::size_of::<u64>()
            + self.sparse.as_ref().map_or(0, |was| {
                was.capacity() * std::mem::size_of::<Vec<u32>>()
                    + was
                        .iter()
                        .map(|r| r.capacity() * std::mem::size_of::<u32>())
                        .sum::<usize>()
            })
    }

    /// Presence of a synapse at its row's last flush.
    #[inline]
    pub fn was_present(&self, row: usize, col: usize) -> bool {
        if let Some(was) = &self.sparse {
            return col < self.cols
                && u32::try_from(col)
                    .is_ok_and(|c| was.get(row).is_some_and(|r| r.binary_search(&c).is_ok()));
        }
        row < self.words.nrows()
            && col < self.cols
            && (self.words[(row, col / 64)] >> (col % 64)) & 1 == 1
    }

    /// Steps not yet credited to `row` at presence clock `clock`.
    #[inline]
    pub fn pending(&self, row: usize, clock: u64) -> u32 {
        self.credited.get(row).map_or(0, |&c| {
            u32::try_from(clock.saturating_sub(c)).unwrap_or(u32::MAX)
        })
    }

    /// Counter value a flush at `clock` would leave (readers between
    /// flushes).
    #[inline]
    pub fn effective(&self, stored: u32, row: usize, col: usize, present: bool, clock: u64) -> u32 {
        effective_presence(
            stored,
            self.was_present(row, col),
            present,
            self.pending(row, clock),
        )
    }

    /// Follow a resize of the matrix to `dim`, keeping the overlapping rows
    /// and columns as `sync_presence_sizes` does for the counters. A new row
    /// or column is a new cell, credited up to the previous step with no
    /// synapses.
    pub fn resize(&mut self, dim: (usize, usize), clock: u64) {
        if self.dim() == dim {
            return;
        }
        let (rows, cols) = dim;
        if let Some(was) = self.sparse.as_mut() {
            // As the dense bits: the overlapping index region is kept.
            let keep_rows = rows.min(was.len());
            was.truncate(rows);
            was.resize_with(rows, Vec::new);
            if cols < self.cols {
                for r in was.iter_mut() {
                    let k = r.partition_point(|&c| (c as usize) < cols);
                    r.truncate(k);
                }
            }
            let born = clock.saturating_sub(1);
            let credited = Array1::from_shape_fn(rows, |j| {
                if j < keep_rows {
                    self.credited[j]
                } else {
                    born
                }
            });
            self.cols = cols;
            self.credited = credited;
            return;
        }
        let mut next = Array2::<u64>::zeros((rows, cols.div_ceil(64)));
        let keep_rows = rows.min(self.words.nrows());
        let keep_cols = cols.min(self.cols);
        for j in 0..keep_rows {
            for i in 0..keep_cols {
                if (self.words[(j, i / 64)] >> (i % 64)) & 1 == 1 {
                    next[(j, i / 64)] |= 1u64 << (i % 64);
                }
            }
        }
        let born = clock.saturating_sub(1);
        let credited = Array1::from_shape_fn(rows, |j| {
            if j < keep_rows {
                self.credited[j]
            } else {
                born
            }
        });
        self.cols = cols;
        self.words = next;
        self.credited = credited;
    }

    /// Credit every pending step of `rows` (all rows when `None`) up to
    /// `clock`. Only the cells shared by the weights and counters are
    /// counted, as the per-step scan did.
    pub fn flush(
        &mut self,
        weights: &Array2<f64>,
        counters: &mut PresenceCounts,
        clock: u64,
        rows: Option<&[usize]>,
        parallel: bool,
    ) {
        debug_assert!(self.sparse.is_none(), "dense flush of a sparse track");
        self.resize(weights.dim(), clock);
        let n_rows = weights.nrows().min(counters.nrows());
        let n_cols = weights.ncols().min(counters.ncols());
        let cols = counters.ncols();
        let credit = |counts: &mut PresenceRow,
                      mut row_bits: ArrayViewMut1<'_, u64>,
                      row_w: ArrayView1<'_, f64>,
                      credited: &mut u64| {
            let pending = u32::try_from(clock.saturating_sub(*credited)).unwrap_or(u32::MAX);
            if pending == 0 {
                return;
            }
            let earlier = pending - 1;
            // `add` of one cell: the steps it ended present since the row's
            // last flush; the presence bit follows the weight.
            let mut step = |i: usize, w: f64| -> u32 {
                let word = &mut row_bits[i / 64];
                let mask = 1u64 << (i % 64);
                let was = *word & mask != 0;
                let is = w.abs() > PRESENCE_EPSILON;
                if was != is {
                    *word ^= mask;
                }
                (if was { earlier } else { 0 }) + u32::from(is)
            };
            match counts {
                PresenceRow::Dense(values) => {
                    for (i, (&w, count)) in row_w.iter().zip(values.iter_mut()).enumerate() {
                        let add = step(i, w);
                        if add != 0 {
                            *count = count.saturating_add(add);
                        }
                    }
                }
                PresenceRow::Sparse(entries) => {
                    let mut at = 0usize;
                    let mut inserts: Vec<(u32, u32)> = Vec::new();
                    for (i, &w) in row_w.iter().enumerate() {
                        let add = step(i, w);
                        if add == 0 {
                            continue;
                        }
                        while at < entries.len() && (entries[at].0 as usize) < i {
                            at += 1;
                        }
                        match entries.get_mut(at) {
                            Some(entry) if entry.0 as usize == i => {
                                entry.1 = entry.1.saturating_add(add);
                            }
                            _ => inserts.push((i as u32, add)),
                        }
                    }
                    if !inserts.is_empty() {
                        merge_sorted(entries, inserts);
                    }
                }
            }
            counts.densify_if_smaller(cols);
            *credited = clock;
        };
        match rows {
            Some(rows) => {
                for &j in rows {
                    if j >= n_rows {
                        continue;
                    }
                    credit(
                        &mut counters.data[j],
                        self.words.row_mut(j),
                        weights.slice(s![j, ..n_cols]),
                        &mut self.credited[j],
                    );
                }
            }
            None => {
                let w = weights.slice(s![..n_rows, ..n_cols]);
                let c = ArrayViewMut1::from(&mut counters.data[..n_rows]);
                let mut b = self.words.slice_mut(s![..n_rows, ..]);
                let mut credited = self.credited.slice_mut(s![..n_rows]);
                let zip = Zip::from(c)
                    .and(b.rows_mut())
                    .and(w.rows())
                    .and(&mut credited);
                #[cfg(feature = "parallel")]
                if parallel {
                    zip.par_for_each(|c, b, w, cr| credit(c, b, w, cr));
                    return;
                }
                let _ = parallel;
                zip.for_each(|c, b, w, cr| credit(c, b, w, cr));
            }
        }
    }
}

impl PresenceTrack {
    /// [`Self::flush`] of a sparse matrix: every column that was or is
    /// present gains `(pending - 1) * was + is`, exactly as the dense walk
    /// credits it (every other column gains nothing there either).
    pub fn flush_sparse(
        &mut self,
        weights: &SparseRows,
        counters: &mut PresenceCounts,
        clock: u64,
        rows: Option<&[usize]>,
        parallel: bool,
    ) {
        if self.sparse.is_none() {
            // A new (default) track, or one taken while the matrix was dense.
            let was = (0..self.words.nrows())
                .map(|j| {
                    (0..self.cols)
                        .filter(|&i| (self.words[(j, i / 64)] >> (i % 64)) & 1 == 1)
                        .map(|i| i as u32)
                        .collect()
                })
                .collect();
            self.sparse = Some(was);
            self.words = Array2::zeros((0, 0));
        }
        self.resize(weights.dim(), clock);
        let n_rows = weights.nrows().min(counters.nrows());
        let n_cols = weights.ncols().min(counters.ncols());
        let cols = counters.ncols();
        let Self {
            sparse, credited, ..
        } = self;
        let was = sparse.as_mut().expect("sparse presence track");
        let credit =
            |counts: &mut PresenceRow, was: &mut Vec<u32>, row: &SparseRow, credited: &mut u64| {
                let pending = u32::try_from(clock.saturating_sub(*credited)).unwrap_or(u32::MAX);
                if pending == 0 {
                    return;
                }
                let (adds, next) = sparse_presence_adds(was, row, n_cols, pending - 1);
                *was = next;
                if !adds.is_empty() {
                    match counts {
                        PresenceRow::Dense(values) => {
                            for &(c, add) in &adds {
                                let v = &mut values[c as usize];
                                *v = v.saturating_add(add);
                            }
                        }
                        PresenceRow::Sparse(entries) => add_sorted(entries, &adds),
                    }
                }
                counts.densify_if_smaller(cols);
                *credited = clock;
            };
        let credited = credited
            .as_slice_mut()
            .expect("presence clocks are contiguous");
        match rows {
            Some(rows) => {
                for &j in rows {
                    if j >= n_rows {
                        continue;
                    }
                    credit(
                        &mut counters.data[j],
                        &mut was[j],
                        &weights.rows[j],
                        &mut credited[j],
                    );
                }
            }
            None => {
                let c = &mut counters.data[..n_rows];
                let w = &mut was[..n_rows];
                let cr = &mut credited[..n_rows];
                let r = &weights.rows[..n_rows];
                #[cfg(feature = "parallel")]
                if parallel {
                    use rayon::prelude::*;
                    c.par_iter_mut()
                        .zip(w.par_iter_mut())
                        .zip(cr.par_iter_mut())
                        .zip(r.par_iter())
                        .for_each(|(((c, w), cr), r)| credit(c, w, r, cr));
                    return;
                }
                let _ = parallel;
                for (((c, w), cr), r) in c.iter_mut().zip(w.iter_mut()).zip(cr).zip(r) {
                    credit(c, w, r, cr);
                }
            }
        }
    }

    /// The counters of a sparse matrix as a flush at `clock` would leave
    /// them (the snapshot's view), as CSR; the track is not changed.
    pub fn effective_sparse_csr(
        &self,
        weights: &SparseRows,
        counters: &PresenceCounts,
        clock: u64,
    ) -> Csr<u32> {
        let empty = Vec::new();
        let was = self.sparse.as_ref();
        let n_cols = weights.ncols().min(counters.ncols());
        let mut csr = Csr {
            indptr: Vec::with_capacity(counters.nrows() + 1),
            indices: Vec::new(),
            values: Vec::new(),
        };
        csr.indptr.push(0);
        for (j, counts) in counters.data.iter().enumerate() {
            let mut entries = counts.entries();
            let pending = self.pending(j, clock);
            if pending > 0
                && let Some(row) = weights.rows.get(j)
            {
                let was_j = was.and_then(|w| w.get(j)).unwrap_or(&empty);
                let (adds, _) = sparse_presence_adds(was_j, row, n_cols, pending - 1);
                add_sorted(&mut entries, &adds);
            }
            for (c, v) in entries {
                csr.indices.push(c);
                csr.values.push(v);
            }
            csr.indptr.push(csr.indices.len() as u64);
        }
        csr
    }
}

/// The credit of one sparse row's flush: `(column, add)` for every column
/// below `n_cols` that was or is present, and the row's next presence
/// (columns at or above `n_cols` keep theirs, as the dense bits do).
fn sparse_presence_adds(
    was: &[u32],
    row: &SparseRow,
    n_cols: usize,
    earlier: u32,
) -> (Vec<(u32, u32)>, Vec<u32>) {
    let was_end = was.partition_point(|&c| (c as usize) < n_cols);
    let row_end = row.cols().partition_point(|&c| (c as usize) < n_cols);
    let mut adds = Vec::with_capacity(row_end.max(was_end));
    let mut next = Vec::with_capacity(row_end + (was.len() - was_end));
    let (mut a, mut b) = (0usize, 0usize);
    while a < was_end || b < row_end {
        let ca = (a < was_end).then(|| was[a]);
        let cb = (b < row_end).then(|| row.cols()[b]);
        let c = match (ca, cb) {
            (Some(x), Some(y)) => x.min(y),
            (Some(x), None) => x,
            (None, Some(y)) => y,
            (None, None) => break,
        };
        let was_bit = ca == Some(c);
        if was_bit {
            a += 1;
        }
        let mut is = false;
        if cb == Some(c) {
            is = row.weight_at(b).abs() > PRESENCE_EPSILON;
            b += 1;
        }
        let add = (if was_bit { earlier } else { 0 }) + u32::from(is);
        if add != 0 {
            adds.push((c, add));
        }
        if is {
            next.push(c);
        }
    }
    next.extend_from_slice(&was[was_end..]);
    (adds, next)
}

/// Add `adds` (columns ascending) to the column-sorted counters `entries`.
fn add_sorted(entries: &mut Vec<(u32, u32)>, adds: &[(u32, u32)]) {
    let mut at = 0usize;
    let mut inserts: Vec<(u32, u32)> = Vec::new();
    for &(c, add) in adds {
        while at < entries.len() && entries[at].0 < c {
            at += 1;
        }
        match entries.get_mut(at) {
            Some(entry) if entry.0 == c => entry.1 = entry.1.saturating_add(add),
            _ => inserts.push((c, add)),
        }
    }
    if !inserts.is_empty() {
        merge_sorted(entries, inserts);
    }
}

/// Merge `inserts` (columns ascending, none already in `entries`) into the
/// column-sorted `entries`.
fn merge_sorted(entries: &mut Vec<(u32, u32)>, inserts: Vec<(u32, u32)>) {
    let old = std::mem::take(entries);
    let mut merged = Vec::with_capacity(old.len() + inserts.len());
    let mut a = old.into_iter().peekable();
    let mut b = inserts.into_iter().peekable();
    loop {
        let take_a = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) => x.0 < y.0,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let next = if take_a { a.next() } else { b.next() };
        merged.extend(next);
    }
    *entries = merged;
}

/// Connection-presence counters of one weight matrix: per synapse slot, the
/// steps that ended with the synapse present (see [`PresenceTrack`]).
///
/// Each row is held in whichever of two exact forms is smaller: the
/// non-zero counters as `(column, count)` pairs (8 bytes each), or every
/// column's counter (4 bytes each). A sparse row turns dense once more than
/// half its columns are non-zero; a dense row is only re-examined when it is
/// rebuilt (import, resize, removal, reset), because counters only grow
/// between those, so a row never flips back and forth. Values, bounds and
/// the order of [`PresenceCounts::iter`] are those of the dense
/// `rows x cols` matrix it replaces, so the snapshot format (a dense
/// row-major `u32` matrix) is unchanged.
#[derive(Clone, Debug, Default)]
pub struct PresenceCounts {
    rows: usize,
    cols: usize,
    data: Vec<PresenceRow>,
}

#[derive(Clone, Debug)]
enum PresenceRow {
    /// Non-zero counters as `(column, count)`, columns ascending.
    Sparse(Vec<(u32, u32)>),
    /// Every column's counter.
    Dense(Vec<u32>),
}

impl PresenceRow {
    fn empty() -> Self {
        Self::Sparse(Vec::new())
    }

    /// Whether a row of `cols` counters with `nonzero` non-zero ones is
    /// stored sparse (8 bytes per non-zero) rather than dense (4 per column).
    fn sparse_is_smaller(cols: usize, nonzero: usize) -> bool {
        nonzero * 2 <= cols
    }

    /// The row in its smaller form for `values` (one counter per column).
    fn from_values(values: Vec<u32>) -> Self {
        let cols = values.len();
        let nonzero = values.iter().filter(|&&v| v != 0).count();
        if Self::sparse_is_smaller(cols, nonzero) {
            let mut entries = Vec::with_capacity(nonzero);
            entries.extend(
                values
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| **v != 0)
                    .map(|(i, &v)| (i as u32, v)),
            );
            Self::Sparse(entries)
        } else {
            Self::Dense(values)
        }
    }

    fn get(&self, col: usize) -> u32 {
        match self {
            Self::Dense(values) => values.get(col).copied().unwrap_or(0),
            Self::Sparse(entries) => entries
                .binary_search_by_key(&col, |&(c, _)| c as usize)
                .map_or(0, |at| entries[at].1),
        }
    }

    fn set(&mut self, col: usize, value: u32, cols: usize) {
        match self {
            Self::Dense(values) => values[col] = value,
            Self::Sparse(entries) => {
                match entries.binary_search_by_key(&col, |&(c, _)| c as usize) {
                    Ok(at) if value == 0 => {
                        entries.remove(at);
                    }
                    Ok(at) => entries[at].1 = value,
                    Err(_) if value == 0 => {}
                    Err(at) => entries.insert(at, (col as u32, value)),
                }
                self.densify_if_smaller(cols);
            }
        }
    }

    /// Write the row's `cols` counters into `out`.
    fn write_values(&self, out: &mut [u32]) {
        match self {
            Self::Dense(values) => out.copy_from_slice(&values[..out.len()]),
            Self::Sparse(entries) => {
                out.fill(0);
                for &(c, v) in entries {
                    if let Some(slot) = out.get_mut(c as usize) {
                        *slot = v;
                    }
                }
            }
        }
    }

    /// The non-zero counters as `(column, count)`, columns ascending.
    fn entries(&self) -> Vec<(u32, u32)> {
        match self {
            Self::Sparse(entries) => entries.clone(),
            Self::Dense(values) => values
                .iter()
                .enumerate()
                .filter(|(_, v)| **v != 0)
                .map(|(i, &v)| (i as u32, v))
                .collect(),
        }
    }

    fn values(&self, cols: usize) -> Vec<u32> {
        let mut out = vec![0; cols];
        self.write_values(&mut out);
        out
    }

    /// A sparse row holding more than `cols / 2` counters is smaller dense.
    fn densify_if_smaller(&mut self, cols: usize) {
        if let Self::Sparse(entries) = self
            && !Self::sparse_is_smaller(cols, entries.len())
        {
            *self = Self::Dense(self.values(cols));
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Dense(values) => values.capacity() * std::mem::size_of::<u32>(),
            Self::Sparse(entries) => entries.capacity() * std::mem::size_of::<(u32, u32)>(),
        }
    }
}

impl PresenceCounts {
    /// `rows x cols` counters, all zero.
    pub fn zeros((rows, cols): (usize, usize)) -> Self {
        Self {
            rows,
            cols,
            data: (0..rows).map(|_| PresenceRow::empty()).collect(),
        }
    }

    /// The counters of a dense matrix (for example a snapshot's).
    pub fn from_dense(dense: Array2<u32>) -> Self {
        let (rows, cols) = dense.dim();
        let mut data = Vec::with_capacity(rows);
        data.extend(
            dense
                .rows()
                .into_iter()
                .map(|row| PresenceRow::from_values(row.to_vec())),
        );
        Self { rows, cols, data }
    }

    /// Counters from validated CSR (a snapshot of a sparse matrix).
    pub fn from_csr(rows: usize, cols: usize, csr: Csr<u32>) -> Result<Self, String> {
        csr.validate(rows, cols)?;
        let data = (0..rows)
            .map(|r| {
                let (idx, values) = csr.row(r);
                let mut row =
                    PresenceRow::Sparse(idx.iter().copied().zip(values.iter().copied()).collect());
                row.densify_if_smaller(cols);
                row
            })
            .collect();
        Ok(Self { rows, cols, data })
    }

    /// The non-zero counters as CSR.
    pub fn to_csr(&self) -> Csr<u32> {
        let mut csr = Csr {
            indptr: Vec::with_capacity(self.rows + 1),
            indices: Vec::new(),
            values: Vec::new(),
        };
        csr.indptr.push(0);
        for row in &self.data {
            for (c, v) in row.entries() {
                csr.indices.push(c);
                csr.values.push(v);
            }
            csr.indptr.push(csr.indices.len() as u64);
        }
        csr
    }

    /// The counters as a dense matrix.
    pub fn to_dense(&self) -> Array2<u32> {
        let mut out = Array2::<u32>::zeros((self.rows, self.cols));
        for (row, mut values) in self.data.iter().zip(out.rows_mut()) {
            match values.as_slice_mut() {
                Some(slice) => row.write_values(slice),
                None => values.assign(&ArrayView1::from(&row.values(self.cols))),
            }
        }
        out
    }

    pub fn dim(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    pub fn nrows(&self) -> usize {
        self.rows
    }

    pub fn ncols(&self) -> usize {
        self.cols
    }

    /// The counter of a cell, `None` outside the matrix.
    pub fn get(&self, row: usize, col: usize) -> Option<u32> {
        if col >= self.cols {
            return None;
        }
        self.data.get(row).map(|r| r.get(col))
    }

    /// Set the counter of a cell; a cell outside the matrix is ignored.
    pub fn set(&mut self, row: usize, col: usize, value: u32) {
        if col >= self.cols {
            return;
        }
        let cols = self.cols;
        if let Some(r) = self.data.get_mut(row) {
            r.set(col, value, cols);
        }
    }

    /// Set every counter to `value`.
    pub fn fill(&mut self, value: u32) {
        let cols = self.cols;
        for row in &mut self.data {
            *row = if value == 0 {
                PresenceRow::empty()
            } else {
                PresenceRow::Dense(vec![value; cols])
            };
        }
    }

    /// Follow a resize of the matrix to `dim`, keeping the overlapping rows
    /// and columns; new cells are zero.
    pub fn resize(&mut self, (rows, cols): (usize, usize)) {
        if (rows, cols) == self.dim() {
            return;
        }
        let old_cols = self.cols;
        self.data.truncate(rows);
        if cols != old_cols {
            for row in &mut self.data {
                if let PresenceRow::Sparse(entries) = row {
                    // The form `from_values` would choose, without
                    // expanding the row (a connectome row has 200k columns).
                    let k = entries.partition_point(|&(c, _)| (c as usize) < cols);
                    entries.truncate(k);
                    row.densify_if_smaller(cols);
                    continue;
                }
                let mut values = row.values(old_cols);
                values.resize(cols, 0);
                *row = PresenceRow::from_values(values);
            }
        }
        self.data.resize_with(rows, PresenceRow::empty);
        self.rows = rows;
        self.cols = cols;
    }

    /// Remove one row (a removed postsynaptic cell); out of range is a
    /// no-op.
    pub fn remove_row(&mut self, row: usize) {
        if row < self.rows {
            self.data.remove(row);
            self.rows -= 1;
        }
    }

    /// Remove one column (a removed presynaptic cell); out of range is a
    /// no-op.
    pub fn remove_col(&mut self, col: usize) {
        if col >= self.cols {
            return;
        }
        let cols = self.cols - 1;
        for row in &mut self.data {
            match row {
                PresenceRow::Dense(values) => {
                    values.remove(col);
                    *row = PresenceRow::from_values(std::mem::take(values));
                }
                PresenceRow::Sparse(entries) => {
                    entries.retain(|&(c, _)| c as usize != col);
                    for entry in entries.iter_mut() {
                        if entry.0 as usize > col {
                            entry.0 -= 1;
                        }
                    }
                    row.densify_if_smaller(cols);
                }
            }
        }
        self.cols = cols;
    }

    /// Heap bytes held.
    pub fn heap_bytes(&self) -> usize {
        self.data.capacity() * std::mem::size_of::<PresenceRow>()
            + self.data.iter().map(PresenceRow::heap_bytes).sum::<usize>()
    }

    /// Heap bytes [`PresenceCounts::from_dense`] gives a row of `cols`
    /// counters of which `nonzero` are non-zero (for memory estimates).
    pub fn row_bytes(cols: usize, nonzero: usize) -> usize {
        std::mem::size_of::<PresenceRow>()
            + if PresenceRow::sparse_is_smaller(cols, nonzero) {
                nonzero * std::mem::size_of::<(u32, u32)>()
            } else {
                cols * std::mem::size_of::<u32>()
            }
    }
}

impl PartialEq for PresenceCounts {
    /// Equal values and shape, whatever the row forms.
    fn eq(&self, other: &Self) -> bool {
        self.dim() == other.dim()
            && self
                .data
                .iter()
                .zip(&other.data)
                .all(|(a, b)| a.values(self.cols) == b.values(other.cols))
    }
}

impl Eq for PresenceCounts {}

fn set_row_bits(bits: &mut ArrayViewMut1<'_, u64>, weights: ArrayView1<'_, f64>) {
    bits.fill(0);
    for (i, &w) in weights.iter().enumerate() {
        if w.abs() > PRESENCE_EPSILON {
            bits[i / 64] |= 1u64 << (i % 64);
        }
    }
}

/// Counter value after crediting `pending` steps: `(pending - 1) * was +
/// is` (see [`PresenceTrack`]).
#[inline]
pub fn effective_presence(stored: u32, bit_was: bool, present_now: bool, pending: u32) -> u32 {
    if pending == 0 {
        return stored;
    }
    let add = if bit_was { pending - 1 } else { 0 } + u32::from(present_now);
    stored.saturating_add(add)
}

// ------------------------------------------------------------------
// Sparse-row twins of the dense passes above. Each visits a row's stored
// synapses in ascending column order and runs the dense pass's arithmetic
// on them; the dense passes add nothing for a zero weight, so the results
// are bit-identical to the dense form of the same matrix.

/// Run `f(row_index, row)` over every row of a sparse matrix, on the
/// Rayon pool when `parallel`, returning one value per row in order.
pub fn map_sparse_rows_mut<F, T>(mat: &mut SparseRows, parallel: bool, f: F) -> Vec<T>
where
    F: Fn(usize, &mut SparseRow) -> T + Sync + Send,
    T: Send,
{
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        return mat
            .rows
            .par_iter_mut()
            .enumerate()
            .map(|(j, row)| f(j, row))
            .collect();
    }
    let _ = parallel;
    mat.rows
        .iter_mut()
        .enumerate()
        .map(|(j, row)| f(j, row))
        .collect()
}

/// Whether a sparse pass over `mat` is worth the Rayon pool (the dense
/// threshold applied to the stored synapses).
pub fn sparse_parallel(par: RowParallelism, mat: &SparseRows) -> bool {
    par.enabled && mat.nrows() > 1 && mat.nnz() >= par.min_cells
}

/// [`apply_matrix_plasticity`] on a sparse matrix.
pub fn apply_sparse_plasticity(
    mat: &mut SparseRows,
    terms: &PlasticityTerms,
    rule: PlasticityRule,
    eta: f64,
    w_min: f64,
    w_max: f64,
    parallel: bool,
) -> usize {
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
    let col_learns = terms.col_learns.as_deref();
    let visited = map_sparse_rows_mut(mat, parallel, |row, weights| {
        if terms
            .row_learns
            .as_deref()
            .is_some_and(|learns| !learns.get(row).copied().unwrap_or(false))
        {
            return 0usize;
        }
        let post = at(&terms.post, row);
        let post_trace = at(&terms.post_trace, row);
        weights.with_weights_mut(|cols, ws| {
            let mut visited = 0usize;
            for (&c, w) in cols.iter().zip(ws.iter_mut()) {
                let col = c as usize;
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
                    *w = apply_weight_delta(current, delta, w_min, w_max);
                }
            }
            visited
        })
    });
    visited.into_iter().sum()
}

/// [`homeostatic_scale_rows_tracked_par`] on a sparse matrix.
pub fn homeostatic_scale_sparse_rows_tracked_par(
    mat: &mut SparseRows,
    rate_error: &[f64],
    k: f64,
    w_max: f64,
    totals: Option<&mut [(f64, f64)]>,
    parallel: bool,
) {
    if k <= 0.0 || mat.nrows() == 0 || mat.ncols() == 0 {
        return;
    }
    let sums =
        map_sparse_rows_mut(mat, parallel, |j, row| match rate_error.get(j) {
            Some(e) if e.is_finite() && *e != 0.0 => Some(row.with_weights_mut(|_, w| {
                homeostatic_scale_row(ArrayViewMut1::from(w), *e, k, w_max)
            })),
            _ => None,
        });
    if let Some(t) = totals {
        for (j, s) in sums.into_iter().enumerate() {
            if let (Some((before, after)), Some(t)) = (s, t.get_mut(j)) {
                t.0 += before;
                t.1 += after;
            }
        }
    }
}

/// [`slow_maintenance_rows`] on a sparse matrix.
pub fn slow_maintenance_sparse_rows(
    mat: &mut SparseRows,
    scaling: Option<RowScaling<'_>>,
    dale: Option<RowDale<'_>>,
    steps: u32,
    parallel: bool,
) -> Vec<usize> {
    let scaling = scaling.filter(|s| s.strength > 0.0 && s.target > 0.0);
    let dale = dale.filter(|d| d.strictness > 0.0);
    if mat.nrows() == 0 || mat.ncols() == 0 || (scaling.is_none() && dale.is_none()) {
        return Vec::new();
    }
    let changed = map_sparse_rows_mut(mat, parallel, |j, row| {
        row.with_weights_mut(|idx, w| {
            slow_maintenance_row(j, ArrayViewMut1::from(w), Some(idx), scaling, dale, steps)
        })
    });
    changed
        .into_iter()
        .enumerate()
        .filter_map(|(j, c)| c.then_some(j))
        .collect()
}

/// [`enforce_dale_cols_with_mask_par`] on a sparse matrix.
pub fn enforce_dale_sparse_with_mask_par(
    mat: &mut SparseRows,
    inhibitory_mask: &[bool],
    strictness: f64,
    max_abs_w: f64,
    parallel: bool,
) {
    if strictness <= 0.0 || mat.nrows() == 0 || mat.ncols() == 0 {
        return;
    }
    let _ = map_sparse_rows_mut(mat, parallel, |_, row| {
        row.with_weights_mut(|cols, ws| {
            for (&c, w) in cols.iter().zip(ws.iter_mut()) {
                let v = *w;
                let inhibitory = inhibitory_mask.get(c as usize).copied().unwrap_or(false);
                let target = if inhibitory { -v.abs() } else { v.abs() };
                let blended = v + strictness * (target - v);
                *w = blended.clamp(-max_abs_w, max_abs_w);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aarnn::plasticity::{
        WeightProposal, apply_budgeted_synaptic_scaling_rows, commit_weight_proposals,
        enforce_dale_matrix_cols_with_mask, homeostatic_scale_rows_tracked,
    };

    /// The written-out binary exponentiation: exact powers, the identities,
    /// and the multiplication order compiler-rt uses.
    #[test]
    fn portable_powi_is_binary_exponentiation() {
        assert_eq!(portable_powi(0.5, 10), 1.0 / 1024.0);
        assert_eq!(portable_powi(0.3, 0), 1.0);
        assert_eq!(portable_powi(0.3, 1), 0.3);
        let x = 0.123_456_789_f64;
        assert_eq!(portable_powi(x, 3).to_bits(), (x * (x * x)).to_bits());
        assert_eq!(
            portable_powi(x, 6).to_bits(),
            ((x * x) * ((x * x) * (x * x))).to_bits()
        );
        assert_eq!(dale_strictness_over(0.25, 2), 0.5 * (1.0 - 0.25));
    }

    /// Deterministic pseudo-random sparse signed matrix.
    fn matrix(rows: usize, cols: usize, density: f64, seed: u64) -> Array2<f64> {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        Array2::from_shape_fn((rows, cols), |_| {
            if next() < density {
                let m = 1.0e-7 + next() * 1.2;
                if next() < 0.25 { -m } else { m }
            } else {
                0.0
            }
        })
    }

    fn bits_equal(a: &Array2<f64>, b: &Array2<f64>) -> bool {
        a.dim() == b.dim()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| x.to_bits() == y.to_bits())
    }

    #[test]
    fn in_place_plasticity_equals_proposal_commit() {
        let base = matrix(37, 53, 0.3, 7);
        let terms = PlasticityTerms {
            pre: (0..53).map(|i| f64::from(i % 3 == 0)).collect(),
            pre_trace: (0..53).map(|i| (i as f64 * 0.37).sin().abs()).collect(),
            post: (0..37).map(|j| f64::from(j % 4 == 1)).collect(),
            post_trace: (0..37).map(|j| (j as f64 * 0.11).cos().abs()).collect(),
            row_learns: Some((0..37).map(|j| j % 5 != 2).collect()),
            col_learns: Some((0..53).map(|i| i % 7 != 3).collect()),
        };
        for rule in [
            PlasticityRule::Stdp,
            PlasticityRule::Hebb,
            PlasticityRule::Oja,
        ] {
            for (w_min, w_max) in [(0.0, 1.0), (0.05, 0.8), (-1.0, 1.0)] {
                let mut proposals = Vec::new();
                for ((row, col), &w) in base.indexed_iter() {
                    let learns = terms.row_learns.as_ref().unwrap()[row]
                        && terms.col_learns.as_ref().unwrap()[col];
                    if w == 0.0 || !learns {
                        continue;
                    }
                    let d = weight_delta(
                        rule,
                        0.05,
                        terms.pre[col],
                        terms.post[row],
                        terms.pre_trace[col],
                        terms.post_trace[row],
                        w,
                    );
                    proposals.push(WeightProposal::new(row, col, w, d));
                }
                let mut reference = base.clone();
                commit_weight_proposals(&mut reference, &proposals, w_min, w_max).unwrap();
                for parallel in [false, true] {
                    let mut fast = base.clone();
                    let visited = apply_matrix_plasticity(
                        &mut fast, &terms, rule, 0.05, w_min, w_max, parallel,
                    );
                    assert_eq!(visited, proposals.len());
                    assert!(bits_equal(&fast, &reference), "{rule:?} {w_min} {w_max}");
                }
            }
        }
    }

    #[test]
    fn parallel_homeostat_rows_match_reference() {
        let base = matrix(41, 29, 0.4, 3);
        let err: Vec<f64> = (0..41).map(|j| ((j as f64) * 0.3).sin()).collect();
        let mut reference = base.clone();
        let mut t_ref = vec![(0.0, 0.0); 41];
        homeostatic_scale_rows_tracked(&mut reference, &err, 0.2, 0.9, Some(&mut t_ref));
        let mut fast = base.clone();
        let mut t_fast = vec![(0.0, 0.0); 41];
        homeostatic_scale_rows_tracked_par(&mut fast, &err, 0.2, 0.9, Some(&mut t_fast), true);
        assert!(bits_equal(&fast, &reference));
        assert_eq!(t_ref, t_fast);
    }

    #[test]
    fn one_step_scaling_and_dale_match_reference() {
        let base = matrix(23, 31, 0.5, 11);
        let budgets: Vec<f64> = (0..23).map(|j| 0.5 + j as f64 * 0.1).collect();
        for w_max in [None, Some(0.7)] {
            let mut reference = base.clone();
            apply_budgeted_synaptic_scaling_rows(&mut reference, 0.02, 1.0, Some(&budgets), w_max);
            for parallel in [false, true] {
                let mut fast = base.clone();
                apply_budgeted_synaptic_scaling_rows_over(
                    &mut fast,
                    0.02,
                    1.0,
                    Some(&budgets),
                    w_max,
                    1,
                    parallel,
                );
                assert!(bits_equal(&fast, &reference));
            }
        }
        let mask: Vec<bool> = (0..31).map(|i| i % 5 == 0).collect();
        let mut reference = base.clone();
        enforce_dale_matrix_cols_with_mask(&mut reference, &mask, 0.75, 1.0);
        let mut fast = base.clone();
        enforce_dale_cols_with_mask_par(&mut fast, &mask, 0.75, 1.0, true);
        assert!(bits_equal(&fast, &reference));
    }

    /// K amortised scaling steps equal K per-step applications (relative
    /// 1e-12) while no synapse sits at the `w_max` bound.
    #[test]
    fn amortised_scaling_equals_per_step_scaling() {
        let base = matrix(19, 40, 0.5, 5).mapv(|w| w * 0.1);
        let budgets: Vec<f64> = (0..19).map(|j| 0.6 + j as f64 * 0.05).collect();
        for steps in [1u32, 7, 20, 100] {
            for (strength, target) in [(0.02, 1.0), (0.3, 0.2), (0.02, 40.0)] {
                let mut per_step = base.clone();
                for _ in 0..steps {
                    apply_budgeted_synaptic_scaling_rows(
                        &mut per_step,
                        strength,
                        target,
                        Some(&budgets),
                        None,
                    );
                }
                let mut amortised = base.clone();
                apply_budgeted_synaptic_scaling_rows_over(
                    &mut amortised,
                    strength,
                    target,
                    Some(&budgets),
                    None,
                    steps,
                    true,
                );
                for (a, b) in amortised.iter().zip(per_step.iter()) {
                    assert!(
                        (a - b).abs() <= 1.0e-12 * b.abs().max(1.0e-300),
                        "steps={steps} s={strength} t={target}: {a} vs {b}"
                    );
                }
            }
        }
    }

    /// The fused pass equals the separate scaling and Dale passes: bit for
    /// bit for one step; for K steps it equals K per-step scalings (bit for
    /// bit for rows whose growth reaches the `w_max` cap, which are scaled
    /// step by step; relative 1e-12 otherwise). Rows where a synapse
    /// vanished are reported.
    #[test]
    fn fused_slow_maintenance_equals_separate_passes() {
        let mask: Vec<bool> = (0..40).map(|i| i % 5 == 2).collect();
        // Dale-consistent signs, magnitudes up to 0.9, some rows small
        // enough that scaling up runs into the cap.
        let base = matrix(30, 40, 0.4, 17).mapv(|w| w.abs() * 0.75);
        let base = Array2::from_shape_fn(base.dim(), |(j, i)| {
            let w = base[(j, i)] * if j % 3 == 0 { 0.05 } else { 1.0 };
            if mask[i] { -w } else { w }
        });
        let budgets: Vec<f64> = (0..30).map(|j| 0.5 + (j % 7) as f64 * 0.4).collect();
        let scaling = RowScaling {
            strength: 0.2,
            target: 1.0,
            budgets: Some(&budgets),
            w_max: Some(0.2),
        };
        let dale = RowDale {
            inhibitory_mask: &mask,
            strictness: 0.75,
            max_abs_w: 1.0,
        };
        // One step: bit for bit.
        let mut reference = base.clone();
        apply_budgeted_synaptic_scaling_rows(&mut reference, 0.2, 1.0, Some(&budgets), Some(0.2));
        enforce_dale_matrix_cols_with_mask(&mut reference, &mask, 0.75, 1.0);
        let mut fused = base.clone();
        let changed = slow_maintenance_rows(&mut fused, Some(scaling), Some(dale), 1, true);
        assert!(bits_equal(&fused, &reference));
        assert!(changed.is_empty());
        // K steps.
        let mut capped_rows = 0;
        for steps in [5u32, 20] {
            let mut per_step = base.clone();
            for _ in 0..steps {
                apply_budgeted_synaptic_scaling_rows(
                    &mut per_step,
                    0.2,
                    1.0,
                    Some(&budgets),
                    Some(0.2),
                );
                enforce_dale_matrix_cols_with_mask(&mut per_step, &mask, 0.75, 1.0);
            }
            let mut fused = base.clone();
            let d = RowDale {
                strictness: dale_strictness_over(0.75, steps),
                ..dale
            };
            slow_maintenance_rows(&mut fused, Some(scaling), Some(d), steps, false);
            for j in 0..30 {
                let capped = per_step.row(j).iter().any(|w| w.abs() == 0.2);
                capped_rows += usize::from(capped);
                for (a, b) in fused.row(j).iter().zip(per_step.row(j).iter()) {
                    assert!(
                        (a - b).abs() <= 1.0e-12 * b.abs().max(1.0e-300),
                        "steps={steps} row {j}: {a} vs {b}"
                    );
                }
            }
        }
        assert!(capped_rows > 0, "the test must exercise the cap");
        // A strictness of exactly 0.5 silences wrong-signed synapses: their
        // rows are reported.
        let mut wrong = base.clone();
        wrong[(4, 2)] = 0.3; // excitatory weight on an inhibitory column
        let half = RowDale {
            strictness: 0.5,
            ..dale
        };
        let changed = slow_maintenance_rows(&mut wrong, None, Some(half), 1, true);
        assert_eq!(changed, vec![4]);
        assert_eq!(wrong[(4, 2)], 0.0);
    }

    /// K amortised Dale blends equal K per-step blends (exactly for
    /// strictness >= 0.5; for softer ones within 1e-12 of each synapse's
    /// starting magnitude).
    #[test]
    fn amortised_dale_equals_per_step_dale() {
        let base = matrix(17, 33, 0.6, 9).mapv(|w| w * 0.8);
        let mask: Vec<bool> = (0..33).map(|i| i % 4 == 1).collect();
        for strictness in [0.1, 0.3, 0.5, 0.75, 1.0] {
            for steps in [1u32, 2, 20] {
                let mut per_step = base.clone();
                for _ in 0..steps {
                    enforce_dale_matrix_cols_with_mask(&mut per_step, &mask, strictness, 1.0);
                }
                let mut amortised = base.clone();
                enforce_dale_cols_with_mask_par(
                    &mut amortised,
                    &mask,
                    dale_strictness_over(strictness, steps),
                    1.0,
                    true,
                );
                for ((a, b), w0) in amortised.iter().zip(per_step.iter()).zip(base.iter()) {
                    if strictness >= 0.5 {
                        assert_eq!(a.to_bits(), b.to_bits(), "s={strictness} k={steps}");
                    } else {
                        // A soft blend relaxes a wrong sign geometrically;
                        // the closed form's error is relative to the
                        // synapse's starting magnitude.
                        assert!(
                            (a - b).abs() <= 1.0e-12 * w0.abs(),
                            "s={strictness} k={steps}: {a} vs {b}"
                        );
                    }
                }
            }
        }
    }

    /// Lazily credited presence equals a full scan after every step, also
    /// across steps that create and remove synapses (flushing only the
    /// touched rows), resize the matrix and remove cells, at densities that
    /// keep rows sparse, dense, or move them from one form to the other.
    #[test]
    fn lazy_presence_equals_per_step_scan() {
        for (density, seed) in [(0.05, 21u64), (0.3, 22), (0.8, 23)] {
            let mut w = matrix(12, 20, density, seed);
            let mut reference = Array2::<u32>::zeros(w.dim());
            let mut lazy = PresenceCounts::zeros(w.dim());
            let mut clock = 0u64;
            let mut track = PresenceTrack::from_weights(&w, clock);
            let mut x = 99u64 ^ seed;
            for step in 0..400usize {
                clock += 1;
                // Structural events on some steps: add/remove a synapse (a
                // row-local write), fill a row (the row turns dense), grow
                // the matrix or remove a cell (full flushes).
                let toggle = step % 37 == 5 || step % 53 == 0;
                let fill_row = step % 97 == 11;
                let grow = step % 106 == 0;
                let shrink = step % 131 == 7;
                if shrink {
                    // Remove a cell before this step's writes: credit the
                    // earlier steps, drop its row and column, and restart
                    // the track from the remaining weights.
                    track.flush(&w, &mut lazy, clock - 1, None, false);
                    let (r, c) = (step % w.nrows(), step % w.ncols());
                    w = remove_row_col(&w, r, c);
                    reference = remove_row_col(&reference, r, c);
                    lazy.remove_row(r);
                    lazy.remove_col(c);
                    track = PresenceTrack::from_weights(&w, clock - 1);
                }
                let mut touched = Vec::new();
                if toggle || fill_row {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let (r, c) = (
                        (x >> 33) as usize % w.nrows(),
                        (x >> 17) as usize % w.ncols(),
                    );
                    if fill_row {
                        w.row_mut(r).fill(0.3);
                    } else {
                        w[(r, c)] = if w[(r, c)] == 0.0 { 0.4 } else { 0.0 };
                    }
                    touched.push(r);
                }
                if grow {
                    let (rows, cols) = (w.nrows() + 1, w.ncols() + 2);
                    let mut grown = Array2::<f64>::zeros((rows, cols));
                    grown.slice_mut(s![..w.nrows(), ..w.ncols()]).assign(&w);
                    grown[(rows - 1, 0)] = 0.2;
                    w = grown;
                    let mut next = Array2::<u32>::zeros((rows, cols));
                    next.slice_mut(s![..reference.nrows(), ..reference.ncols()])
                        .assign(&reference);
                    reference = next;
                    lazy.resize((rows, cols));
                }
                // End-of-step full scan.
                for ((j, i), &v) in w.indexed_iter() {
                    if v.abs() > PRESENCE_EPSILON {
                        reference[(j, i)] += 1;
                    }
                }
                if grow || shrink || step % 20 == 19 {
                    track.flush(&w, &mut lazy, clock, None, step % 2 == 0);
                } else if !touched.is_empty() {
                    track.flush(&w, &mut lazy, clock, Some(&touched), false);
                }
                assert_eq!(lazy.dim(), reference.dim());
                for ((j, i), &r) in reference.indexed_iter() {
                    let present = w[(j, i)].abs() > PRESENCE_EPSILON;
                    assert_eq!(
                        track.effective(lazy.get(j, i).unwrap(), j, i, present, clock),
                        r,
                        "density {density} step {step} cell ({j},{i})"
                    );
                }
            }
        }
    }

    fn remove_row_col<T: Clone>(a: &Array2<T>, row: usize, col: usize) -> Array2<T> {
        let rows: Vec<usize> = (0..a.nrows()).filter(|&j| j != row).collect();
        let cols: Vec<usize> = (0..a.ncols()).filter(|&i| i != col).collect();
        Array2::from_shape_fn((rows.len(), cols.len()), |(j, i)| {
            a[(rows[j], cols[i])].clone()
        })
    }

    /// Every `PresenceCounts` operation leaves the values the dense matrix
    /// would hold, whichever form its rows take.
    #[test]
    fn presence_counts_match_dense_operations() {
        for (density, seed) in [(0.0, 1u64), (0.1, 2), (0.45, 3), (0.55, 4), (1.0, 5)] {
            let w = matrix(9, 70, density, seed);
            let mut dense = w.mapv(|v| {
                if v == 0.0 {
                    0
                } else {
                    (v.abs() * 1000.0) as u32 + 1
                }
            });
            let mut counts = PresenceCounts::from_dense(dense.clone());
            let check = |dense: &Array2<u32>, counts: &PresenceCounts, what: &str| {
                assert_eq!(counts.dim(), dense.dim(), "{what}");
                assert_eq!(&counts.to_dense(), dense, "{what}");
                assert_eq!(counts, &PresenceCounts::from_dense(dense.clone()), "{what}");
                assert_eq!(counts.get(dense.nrows(), 0), None, "{what}");
                assert_eq!(counts.get(0, dense.ncols()), None, "{what}");
            };
            check(&dense, &counts, "from_dense");
            counts.set(3, 7, 0);
            dense[(3, 7)] = 0;
            counts.set(4, 69, 9);
            dense[(4, 69)] = 9;
            counts.set(9, 0, 5); // outside: ignored
            check(&dense, &counts, "set");
            counts.resize((11, 75));
            let mut grown = Array2::<u32>::zeros((11, 75));
            grown.slice_mut(s![..9, ..70]).assign(&dense);
            dense = grown;
            check(&dense, &counts, "grow");
            counts.resize((8, 40));
            dense = dense.slice(s![..8, ..40]).to_owned();
            check(&dense, &counts, "shrink");
            counts.remove_row(2);
            counts.remove_col(5);
            counts.remove_row(99);
            counts.remove_col(99);
            dense = remove_row_col(&dense, 2, 5);
            check(&dense, &counts, "remove");
            counts.fill(3);
            dense.fill(3);
            check(&dense, &counts, "fill");
            counts.fill(0);
            dense.fill(0);
            check(&dense, &counts, "clear");
        }
    }

    /// A sparse row is smaller than the dense matrix it replaces.
    #[test]
    fn sparse_presence_rows_use_less_memory() {
        let w = matrix(64, 4096, 0.02, 7);
        let dense = w.mapv(|v| u32::from(v != 0.0));
        let counts = PresenceCounts::from_dense(dense);
        assert!(
            counts.heap_bytes() < 64 * 4096 * 4 / 10,
            "{}",
            counts.heap_bytes()
        );
    }
}
