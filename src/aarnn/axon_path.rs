// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Conduction length along a presynaptic axon tree.
//!
//! A spike leaves the soma, runs along the axon trunk and every branch on
//! the way, and reaches a bouton after the length along the axon's own tree
//! ([`crate::config::AxonDelayModel::Path`]). The tree is the axon's segment
//! list: each segment runs `from` -> `to` and names the segment it sprouted
//! from in `parent_idx` (none for a root, which starts at the soma). A child
//! may sprout from its parent's end or part-way along it, so where it
//! attaches is found by projecting its `from` onto the parent.
//!
//! The distance from the soma to the start of each segment is memoised as
//! it is needed ([`resolve_segment_start`]): a bouton's segment walks up to
//! the nearest ancestor already resolved, so a rebuild visits each segment
//! that carries or leads to a bouton once (O(segments + synapses), not
//! O(synapses x depth)), and segments no bouton depends on are never
//! visited. [`AxonTreeStarts`] holds that cache for every axon of a layer.
//! [`hidden_bouton_path_lengths`] gives every bouton of a morphology: in
//! synapse order on one thread for small networks, grouped by axon with
//! the axons in parallel for large ones (the same lengths either way).
//!
//! Myelin is per axon segment (`AxonSeg::myelin`,
//! [`crate::config::MyelinModel::PerSegment`]): the axonal conduction time
//! integrates length / velocity(myelin) over the same walk
//! ([`bouton_conduction_parts`], [`AxonTreeConduction`]). The path is split
//! into stretches of known myelin: each segment's own length (and the gap
//! to a child that sprouted off it) at that segment's myelin; the gap from
//! the soma to a root that does not start there, and a bouton's offset
//! from its segment (the fine terminal branch to the bouton), bare. The
//! legacy model ([`crate::config::MyelinModel::PerSynapseLegacy`]) keeps
//! one myelin value per synapse and divides the whole route delay by it.
//!
//! FPAA note: the length is fixed between structural changes; a delay-line
//! macrocell takes the resulting step count, not the tree.

use crate::morphology::{Axon, AxonSeg, Morphology, Point3, Synapse};

/// Where `point` lies along the straight segment `from` -> `to`: the length
/// from `from` to the closest point of the segment, plus the distance from
/// that point to `point` (zero for a point on the segment; a bouton or
/// branch point that has moved off its segment crosses that gap).
pub fn length_along_segment(from: Point3, to: Point3, point: Point3) -> f32 {
    let d = to.sub(from);
    let len_sq = d.dot(d);
    if len_sq.is_nan() || len_sq <= 1.0e-12 {
        return from.dist(point);
    }
    let t = (point.sub(from).dot(d) / len_sq).clamp(0.0, 1.0);
    let foot = from.lerp(to, t);
    t * len_sq.sqrt() + foot.dist(point)
}

/// Distance along the tree from `soma` to the start (`from`) of segment
/// `target`, memoised in `starts` (one value per segment; `NAN` = not yet
/// resolved). `chain` is scratch space.
///
/// A root (no parent, or a parent index outside the list) starts at its
/// distance from the soma, which is zero for a root grown from the soma. A
/// child starts at its parent's start plus [`length_along_segment`] of its
/// attachment point on the parent (children sprout from a parent's end or
/// part-way along it). The walk goes up to the nearest resolved ancestor and
/// resolves the chain top-down, whatever the order of the list. A parent
/// cycle (never built, but not impossible in a hand-edited file) is cut
/// after `segments.len()` steps and the segment there treated as a root.
pub fn resolve_segment_start(
    segments: &[AxonSeg],
    soma: Point3,
    starts: &mut [f32],
    target: usize,
    chain: &mut Vec<usize>,
) -> Option<f32> {
    let n = segments.len().min(starts.len());
    if target >= n {
        return None;
    }
    if !starts[target].is_nan() {
        return Some(starts[target]);
    }
    if segments[target].parent_idx.is_none_or(|p| p >= n) {
        // A root: no walk.
        starts[target] = soma.dist(segments[target].from);
        return Some(starts[target]);
    }
    chain.clear();
    let mut cur = target;
    loop {
        chain.push(cur);
        match segments[cur].parent_idx {
            Some(p) if p < n && starts[p].is_nan() && chain.len() <= n => cur = p,
            _ => break,
        }
    }
    while let Some(k) = chain.pop() {
        let seg = &segments[k];
        starts[k] = match seg.parent_idx {
            Some(p) if p < n && !starts[p].is_nan() => {
                let parent = &segments[p];
                starts[p] + length_along_segment(parent.from, parent.to, seg.from)
            }
            _ => soma.dist(seg.from),
        };
    }
    Some(starts[target])
}

/// [`resolve_segment_start`] of every segment, written to `out` (one value
/// per segment; only `min(segments, out)` values are written). Tests and
/// diagnostics: the runner resolves only the segments boutons need.
#[cfg(test)]
pub(crate) fn segment_start_distances(segments: &[AxonSeg], soma: Point3, out: &mut [f32]) {
    out.fill(f32::NAN);
    let mut chain = Vec::new();
    for i in 0..segments.len().min(out.len()) {
        resolve_segment_start(segments, soma, out, i, &mut chain);
    }
}

/// Length along the axon from the soma to a bouton at `site` on segment
/// `seg_idx`, given that axon's resolved [`segment_start_distances`].
/// `None` when the segment index is not in the tree.
#[cfg(test)]
pub(crate) fn bouton_path_length(
    segments: &[AxonSeg],
    starts: &[f32],
    seg_idx: usize,
    site: Point3,
) -> Option<f32> {
    let seg = segments.get(seg_idx)?;
    let start = *starts.get(seg_idx)?;
    Some(start + length_along_segment(seg.from, seg.to, site))
}

/// [`length_along_segment`] split into the part along the segment and the
/// gap from the segment to `point` (`on + gap` is the length).
pub fn split_along_segment(from: Point3, to: Point3, point: Point3) -> (f32, f32) {
    let d = to.sub(from);
    let len_sq = d.dot(d);
    if len_sq.is_nan() || len_sq <= 1.0e-12 {
        return (0.0, from.dist(point));
    }
    let t = (point.sub(from).dot(d) / len_sq).clamp(0.0, 1.0);
    let foot = from.lerp(to, t);
    (t * len_sq.sqrt(), foot.dist(point))
}

/// Conduction along the tree to the start of segment `target`, memoised in
/// `starts`: `(length, weighted length)`, where every stretch of length is
/// weighted by `weight` of the segment it runs along (the conduction time
/// per unit length relative to bare axon at the reference velocity) and
/// the gap from the soma to a root by `bare`. `NAN` entries are
/// unresolved. The walk, the cycle cut and the order of the sums are those
/// of [`resolve_segment_start`], so a memoised and a fresh resolution agree
/// bit for bit.
pub fn resolve_weighted_segment_start(
    segments: &[AxonSeg],
    soma: Point3,
    starts: &mut [(f32, f32)],
    target: usize,
    chain: &mut Vec<usize>,
    weight: &impl Fn(&AxonSeg) -> f32,
    bare: f32,
) -> Option<(f32, f32)> {
    let n = segments.len().min(starts.len());
    if target >= n {
        return None;
    }
    if !starts[target].0.is_nan() {
        return Some(starts[target]);
    }
    let root = |seg: &AxonSeg| {
        let gap = soma.dist(seg.from);
        (gap, gap * bare)
    };
    if segments[target].parent_idx.is_none_or(|p| p >= n) {
        starts[target] = root(&segments[target]);
        return Some(starts[target]);
    }
    chain.clear();
    let mut cur = target;
    loop {
        chain.push(cur);
        match segments[cur].parent_idx {
            Some(p) if p < n && starts[p].0.is_nan() && chain.len() <= n => cur = p,
            _ => break,
        }
    }
    while let Some(k) = chain.pop() {
        let seg = &segments[k];
        starts[k] = match seg.parent_idx {
            Some(p) if p < n && !starts[p].0.is_nan() => {
                let parent = &segments[p];
                let along = length_along_segment(parent.from, parent.to, seg.from);
                (starts[p].0 + along, starts[p].1 + along * weight(parent))
            }
            _ => root(seg),
        };
    }
    Some(starts[target])
}

/// The conduction to a bouton at `site` on segment `seg_idx` given its
/// segment's resolved start: `(length, weighted length)`; the part along
/// the segment at the segment's weight, the bouton's offset from it bare.
fn bouton_conduction(
    seg: &AxonSeg,
    start: (f32, f32),
    site: Point3,
    weight: &impl Fn(&AxonSeg) -> f32,
    bare: f32,
) -> (f32, f32) {
    let (on, gap) = split_along_segment(seg.from, seg.to, site);
    (start.0 + on + gap, start.1 + on * weight(seg) + gap * bare)
}

/// `(length, weighted length)` from the soma to a bouton at `site` on
/// segment `seg_idx` of one axon, resolved afresh (no memo); `None` when the
/// segment is not in the tree. Agrees bit for bit with
/// [`AxonTreeConduction::bouton`].
pub fn bouton_conduction_parts(
    segments: &[AxonSeg],
    soma: Point3,
    seg_idx: usize,
    site: Point3,
    weight: &impl Fn(&AxonSeg) -> f32,
    bare: f32,
) -> Option<(f32, f32)> {
    let mut starts = vec![(f32::NAN, f32::NAN); segments.len()];
    let mut chain = Vec::new();
    let start = resolve_weighted_segment_start(
        segments,
        soma,
        &mut starts,
        seg_idx,
        &mut chain,
        weight,
        bare,
    )?;
    Some(bouton_conduction(
        &segments[seg_idx],
        start,
        site,
        weight,
        bare,
    ))
}

/// [`AxonTreeStarts`] for weighted conduction: memoised
/// `(length, weighted length)` segment starts of several axons.
#[derive(Clone, Debug, Default)]
pub struct AxonTreeConduction {
    offsets: Vec<usize>,
    starts: Vec<(f32, f32)>,
    chain: Vec<usize>,
}

impl AxonTreeConduction {
    /// An empty cache for axons with these segment counts, in order.
    pub fn new<I: IntoIterator<Item = usize>>(segment_counts: I) -> Self {
        let mut offsets = vec![0usize];
        for count in segment_counts {
            offsets.push(offsets[offsets.len() - 1] + count);
        }
        let total = offsets[offsets.len() - 1];
        Self {
            offsets,
            starts: vec![(f32::NAN, f32::NAN); total],
            chain: Vec::new(),
        }
    }

    /// `(length, weighted length)` along axon `k` to a bouton at `site` on
    /// segment `seg_idx`; `None` when the axon or segment is not in the
    /// cache (or the segment count no longer matches).
    pub fn bouton(
        &mut self,
        k: usize,
        segments: &[AxonSeg],
        soma: Point3,
        seg_idx: usize,
        site: Point3,
        weight: &impl Fn(&AxonSeg) -> f32,
        bare: f32,
    ) -> Option<(f32, f32)> {
        let begin = *self.offsets.get(k)?;
        let end = *self.offsets.get(k + 1)?;
        if end - begin != segments.len() {
            return None;
        }
        let start = resolve_weighted_segment_start(
            segments,
            soma,
            &mut self.starts[begin..end],
            seg_idx,
            &mut self.chain,
            weight,
            bare,
        )?;
        Some(bouton_conduction(
            &segments[seg_idx],
            start,
            site,
            weight,
            bare,
        ))
    }
}

/// Memoised segment start distances of several axons (e.g. every axon of
/// one layer), stored flat: axon `k` owns `starts[offsets[k]..offsets[k + 1]]`.
/// Values are resolved on first use.
#[derive(Clone, Debug, Default)]
pub struct AxonTreeStarts {
    offsets: Vec<usize>,
    starts: Vec<f32>,
    chain: Vec<usize>,
}

impl AxonTreeStarts {
    /// An empty cache for axons with these segment counts, in order.
    pub fn new<I: IntoIterator<Item = usize>>(segment_counts: I) -> Self {
        let mut offsets = vec![0usize];
        for count in segment_counts {
            offsets.push(offsets[offsets.len() - 1] + count);
        }
        let total = offsets[offsets.len() - 1];
        Self {
            offsets,
            starts: vec![f32::NAN; total],
            chain: Vec::new(),
        }
    }

    /// Length along axon `k` (`segments`, grown from `soma`) to a bouton at
    /// `site` on segment `seg_idx`. `None` when the axon or the segment is
    /// not in the cache (a segment count that no longer matches included).
    pub fn bouton_path_length(
        &mut self,
        k: usize,
        segments: &[AxonSeg],
        soma: Point3,
        seg_idx: usize,
        site: Point3,
    ) -> Option<f32> {
        let begin = *self.offsets.get(k)?;
        let end = *self.offsets.get(k + 1)?;
        if end - begin != segments.len() {
            return None;
        }
        let start = resolve_segment_start(
            segments,
            soma,
            &mut self.starts[begin..end],
            seg_idx,
            &mut self.chain,
        )?;
        let seg = &segments[seg_idx];
        Some(start + length_along_segment(seg.from, seg.to, site))
    }
}

/// From this many synapses on, [`hidden_bouton_path_lengths`] groups the
/// boutons by axon and resolves the axons in parallel
/// ([`hidden_bouton_path_lengths_by_axon`]); below it, one thread walks the
/// synapses in order ([`hidden_bouton_path_lengths_on_demand`]). Both do
/// the same arithmetic in the same order within each axon, so the lengths
/// are identical bit for bit, whatever the strategy or thread count.
pub const PARALLEL_MIN_SYNAPSES: usize = 4096;

/// Rayon split floor, in axons.
#[cfg(feature = "parallel")]
const AXONS_PER_TASK: usize = 8;

/// The presynaptic hidden cell of `syn` when the morphology has its soma
/// and its axon: (layer, cell, soma position, axon).
fn hidden_presynaptic<'a>(
    morph: &'a Morphology,
    syn: &Synapse,
) -> Option<(usize, usize, Point3, &'a Axon)> {
    let l = usize::try_from(syn.pre_layer).ok()?;
    let j = syn.pre_id;
    let soma = morph.somas.get(l)?.get(j)?.pos;
    let axon = morph.axons.get(l)?.get(j)?;
    Some((l, j, soma, axon))
}

/// Length along the axon from the soma to the bouton of every synapse
/// whose presynaptic cell is a hidden cell with a soma and an axon, indexed
/// like `morph.synapses`; a bouton on no axon segment (a dendrite that
/// reached the presynaptic soma) is the straight soma->site line. `NAN` for
/// every other synapse (sensory presynaptic cells, cells the morphology
/// lacks). The strategy follows [`PARALLEL_MIN_SYNAPSES`]; the lengths do
/// not depend on it.
pub fn hidden_bouton_path_lengths(morph: &Morphology) -> Vec<f32> {
    if morph.synapses.len() >= PARALLEL_MIN_SYNAPSES {
        hidden_bouton_path_lengths_by_axon(morph)
    } else {
        hidden_bouton_path_lengths_on_demand(morph)
    }
}

/// [`hidden_bouton_path_lengths`] on one thread, in synapse order, each
/// segment on the way to a bouton resolved once ([`AxonTreeStarts`]).
pub fn hidden_bouton_path_lengths_on_demand(morph: &Morphology) -> Vec<f32> {
    let mut caches: Vec<AxonTreeStarts> = morph
        .axons
        .iter()
        .map(|layer| AxonTreeStarts::new(layer.iter().map(|axon| axon.segments.len())))
        .collect();
    morph
        .synapses
        .iter()
        .map(|syn| {
            let Some((l, j, soma, axon)) = hidden_presynaptic(morph, syn) else {
                return f32::NAN;
            };
            syn.axon_seg_idx
                .and_then(|asi| {
                    caches[l].bouton_path_length(j, &axon.segments, soma, asi, syn.pre_site)
                })
                .unwrap_or_else(|| soma.dist(syn.pre_site))
        })
        .collect()
}

/// The boutons of one axon (`order`: their synapse indices, ascending)
/// into `out`, with the axon's own memo, exactly as [`AxonTreeStarts`]
/// resolves them.
fn axon_bouton_lengths(
    morph: &Morphology,
    order: &[u32],
    soma: Point3,
    axon: &Axon,
    out: &mut [f32],
    scratch: &mut (Vec<f32>, Vec<usize>),
) {
    let (starts, chain) = scratch;
    starts.clear();
    starts.resize(axon.segments.len(), f32::NAN);
    for (&si, len) in order.iter().zip(out.iter_mut()) {
        let syn = &morph.synapses[si as usize];
        *len = syn
            .axon_seg_idx
            .and_then(|asi| {
                let start = resolve_segment_start(&axon.segments, soma, starts, asi, chain)?;
                let seg = &axon.segments[asi];
                Some(start + length_along_segment(seg.from, seg.to, syn.pre_site))
            })
            .unwrap_or_else(|| soma.dist(syn.pre_site));
    }
}

/// [`hidden_bouton_path_lengths`] with the boutons grouped by axon (a
/// counting sort that keeps synapse order within each axon) and the axons
/// resolved in parallel with the `parallel` feature, each with its own
/// memo. Every axon sees its boutons in the order
/// [`hidden_bouton_path_lengths_on_demand`] does, so the two agree bit for
/// bit, parent cycles included.
pub fn hidden_bouton_path_lengths_by_axon(morph: &Morphology) -> Vec<f32> {
    let cell_count: usize = morph.axons.iter().map(Vec::len).sum();
    if u32::try_from(morph.synapses.len()).is_err() || u32::try_from(cell_count).is_err() {
        return hidden_bouton_path_lengths_on_demand(morph);
    }
    // Axon g is cell `cells[g]`; layer l's cells start at `first[l]`.
    let mut first = Vec::with_capacity(morph.axons.len());
    let mut cells: Vec<(usize, usize)> = Vec::new();
    for (l, layer) in morph.axons.iter().enumerate() {
        first.push(cells.len());
        cells.extend((0..layer.len()).map(|j| (l, j)));
    }
    // Each synapse's axon (`u32::MAX`: not a hidden bouton), then a
    // counting sort of the hidden boutons by axon.
    let axon_of: Vec<u32> = morph
        .synapses
        .iter()
        .map(|syn| {
            hidden_presynaptic(morph, syn).map_or(u32::MAX, |(l, j, _, _)| (first[l] + j) as u32)
        })
        .collect();
    let mut bounds = vec![0usize; cells.len() + 1];
    for &g in axon_of.iter().filter(|&&g| g != u32::MAX) {
        bounds[g as usize + 1] += 1;
    }
    for g in 0..cells.len() {
        bounds[g + 1] += bounds[g];
    }
    let mut order = vec![0u32; bounds[cells.len()]];
    let mut next = bounds.clone();
    for (si, &g) in axon_of.iter().enumerate() {
        if g != u32::MAX {
            order[next[g as usize]] = si as u32;
            next[g as usize] += 1;
        }
    }
    let mut lens = vec![f32::NAN; order.len()];
    let mut parts: Vec<(usize, &[u32], &mut [f32])> = Vec::new();
    let mut rest = lens.as_mut_slice();
    for g in 0..cells.len() {
        let (part, tail) = std::mem::take(&mut rest).split_at_mut(bounds[g + 1] - bounds[g]);
        if !part.is_empty() {
            parts.push((g, &order[bounds[g]..bounds[g + 1]], part));
        }
        rest = tail;
    }
    let run = |scratch: &mut (Vec<f32>, Vec<usize>),
               (g, order, out): (usize, &[u32], &mut [f32])| {
        let (l, j) = cells[g];
        let soma = morph.somas[l][j].pos;
        axon_bouton_lengths(morph, order, soma, &morph.axons[l][j], out, scratch);
    };
    #[cfg(feature = "parallel")]
    {
        use rayon::prelude::*;
        parts
            .into_par_iter()
            .with_min_len(AXONS_PER_TASK)
            .for_each_init(|| (Vec::new(), Vec::new()), run);
    }
    #[cfg(not(feature = "parallel"))]
    {
        let mut scratch = (Vec::new(), Vec::new());
        for part in parts {
            run(&mut scratch, part);
        }
    }
    let mut out = vec![f32::NAN; morph.synapses.len()];
    for (&si, &len) in order.iter().zip(&lens) {
        out[si as usize] = len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32, z: f32) -> Point3 {
        Point3 { x, y, z }
    }

    fn seg(from: Point3, to: Point3, parent_idx: Option<usize>) -> AxonSeg {
        AxonSeg {
            from,
            to,
            length: from.dist(to),
            parent_idx,
            is_trunk: parent_idx.is_none(),
            ..AxonSeg::default()
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1.0e-5 * (1.0 + a.abs().max(b.abs()))
    }

    #[test]
    fn straight_axon_path_equals_straight_line() {
        // Soma -> hillock -> bouton on one line: the path is the chord.
        let soma = p(0.0, 0.0, 0.0);
        let segs = vec![
            seg(soma, p(0.1, 0.0, 0.0), None),
            seg(p(0.1, 0.0, 0.0), p(0.7, 0.0, 0.0), Some(0)),
        ];
        let mut starts = vec![0.0; segs.len()];
        segment_start_distances(&segs, soma, &mut starts);
        let site = p(0.7, 0.0, 0.0);
        let path = bouton_path_length(&segs, &starts, 1, site).unwrap();
        assert!(close(path, soma.dist(site)), "{path}");
        // The previous model (soma->hillock + hillock->bouton) agrees here.
        let straight = segs[0].length + segs[0].to.dist(site);
        assert!(close(path, straight), "{path} vs {straight}");
    }

    #[test]
    fn zigzag_axon_path_exceeds_straight_line_by_the_detour() {
        // Soma (0,0,0) -> hillock (0.1,0,0) -> (0.4,0.4,0) -> (0.7,0,0):
        // 0.1 + 0.5 + 0.5 along the axon, 0.1 + 0.6 the old way.
        let soma = p(0.0, 0.0, 0.0);
        let segs = vec![
            seg(soma, p(0.1, 0.0, 0.0), None),
            seg(p(0.1, 0.0, 0.0), p(0.4, 0.4, 0.0), Some(0)),
            seg(p(0.4, 0.4, 0.0), p(0.7, 0.0, 0.0), Some(1)),
        ];
        let mut starts = vec![0.0; segs.len()];
        segment_start_distances(&segs, soma, &mut starts);
        assert!(close(starts[2], 0.6), "{starts:?}");
        let site = p(0.7, 0.0, 0.0);
        let path = bouton_path_length(&segs, &starts, 2, site).unwrap();
        assert!(close(path, 1.1), "{path}");
        let straight = segs[0].length + segs[0].to.dist(site);
        assert!(close(path - straight, 0.4), "{path} - {straight}");
    }

    #[test]
    fn branch_from_mid_segment_and_partial_bouton_position() {
        // Trunk soma -> (1,0,0); a branch sprouts at x = 0.25 and runs 0.3 up
        // y; the bouton sits 0.1 along the branch.
        let soma = p(0.0, 0.0, 0.0);
        let segs = vec![
            seg(soma, p(1.0, 0.0, 0.0), None),
            seg(p(0.25, 0.0, 0.0), p(0.25, 0.3, 0.0), Some(0)),
        ];
        let mut starts = vec![0.0; segs.len()];
        segment_start_distances(&segs, soma, &mut starts);
        assert!(close(starts[1], 0.25), "{starts:?}");
        let path = bouton_path_length(&segs, &starts, 1, p(0.25, 0.1, 0.0)).unwrap();
        assert!(close(path, 0.35), "{path}");
        // A bouton part-way along the trunk itself counts only that part.
        let on_trunk = bouton_path_length(&segs, &starts, 0, p(0.6, 0.0, 0.0)).unwrap();
        assert!(close(on_trunk, 0.6), "{on_trunk}");
        // A bouton displaced 0.05 off its segment crosses the gap.
        let off = bouton_path_length(&segs, &starts, 1, p(0.30, 0.1, 0.0)).unwrap();
        assert!(close(off, 0.40), "{off}");
    }

    #[test]
    fn out_of_order_parents_and_cycles_resolve() {
        let soma = p(0.0, 0.0, 0.0);
        // Child listed before its parent.
        let segs = vec![
            seg(p(0.2, 0.0, 0.0), p(0.2, 0.2, 0.0), Some(1)),
            seg(soma, p(0.2, 0.0, 0.0), None),
        ];
        let mut starts = vec![0.0; segs.len()];
        segment_start_distances(&segs, soma, &mut starts);
        assert!(close(starts[0], 0.2) && close(starts[1], 0.0), "{starts:?}");
        // A two-segment cycle is cut; every value stays finite.
        let cyclic = vec![
            seg(p(0.1, 0.0, 0.0), p(0.2, 0.0, 0.0), Some(1)),
            seg(p(0.2, 0.0, 0.0), p(0.1, 0.0, 0.0), Some(0)),
        ];
        let mut starts = vec![0.0; cyclic.len()];
        segment_start_distances(&cyclic, soma, &mut starts);
        assert!(starts.iter().all(|d| d.is_finite()), "{starts:?}");
        // An unknown segment index has no path.
        assert!(bouton_path_length(&segs, &starts, 5, soma).is_none());
    }

    #[test]
    fn tree_cache_keeps_each_axon_separate_and_resolves_lazily() {
        let a = vec![
            seg(p(0.0, 0.0, 0.0), p(0.3, 0.0, 0.0), None),
            seg(p(0.3, 0.0, 0.0), p(0.3, 0.4, 0.0), Some(0)),
        ];
        let b = vec![seg(p(1.0, 0.0, 0.0), p(1.0, 0.5, 0.0), None)];
        let mut cache = AxonTreeStarts::new([a.len(), 0, b.len()]);
        let soma_a = p(0.0, 0.0, 0.0);
        let on_a = cache.bouton_path_length(0, &a, soma_a, 1, p(0.3, 0.4, 0.0));
        assert!(close(on_a.unwrap(), 0.7), "{on_a:?}");
        // Memoised: the same answer again.
        assert_eq!(
            cache.bouton_path_length(0, &a, soma_a, 1, p(0.3, 0.4, 0.0)),
            on_a
        );
        // A root that does not start at the soma starts at its distance.
        let on_b = cache.bouton_path_length(2, &b, p(0.9, 0.0, 0.0), 0, p(1.0, 0.5, 0.0));
        assert!(close(on_b.unwrap(), 0.6), "{on_b:?}");
        // Unknown axon, empty axon, unknown segment, stale segment count.
        assert!(cache.bouton_path_length(3, &b, soma_a, 0, soma_a).is_none());
        assert!(
            cache
                .bouton_path_length(1, &[], soma_a, 0, soma_a)
                .is_none()
        );
        assert!(cache.bouton_path_length(0, &a, soma_a, 2, soma_a).is_none());
        assert!(cache.bouton_path_length(2, &a, soma_a, 0, soma_a).is_none());
    }

    /// Random forests: roots at or near the soma, children sprouting
    /// part-way along an earlier or (out of order) later segment, boutons
    /// on or slightly off their segments, a parent cycle in every seventh
    /// axon, plus sensory, soma-probe, unknown-segment and unknown-cell
    /// synapses.
    fn random_morphology(seed: u64, layers: usize, cells: usize, synapses: usize) -> Morphology {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut unit = || rng.f32();
        let mut morph = Morphology::default();
        for l in 0..layers {
            let mut somas = Vec::new();
            let mut axons = Vec::new();
            for j in 0..cells {
                let soma = p(unit(), unit(), unit());
                somas.push(crate::morphology::Soma {
                    id: j,
                    layer: l,
                    pos: soma,
                    stimuli: 0.0,
                    atp: 1.0,
                    organelles: Vec::new(),
                    prev_err: p(0.0, 0.0, 0.0),
                    integral_err: p(0.0, 0.0, 0.0),
                    region_name: None,
                    type_name: None,
                    topology: Default::default(),
                    neurite_root: None,
                    initiation_site: None,
                });
                let n = 1 + (unit() * 24.0) as usize;
                // Parents are drawn from a shuffled order, so some come
                // after their children in the list.
                let mut order: Vec<usize> = (0..n).collect();
                for i in (1..n).rev() {
                    order.swap(i, (unit() * (i + 1) as f32) as usize % (i + 1));
                }
                let mut segments = vec![AxonSeg::default(); n];
                for (rank, &i) in order.iter().enumerate() {
                    let parent = if rank == 0 || unit() < 0.2 {
                        None
                    } else {
                        Some(order[(unit() * rank as f32) as usize % rank])
                    };
                    let from = match parent {
                        None if unit() < 0.5 => soma,
                        None => soma.lerp(p(unit(), unit(), unit()), 0.1),
                        Some(q) => segments[q].from.lerp(segments[q].to, unit()),
                    };
                    let to = p(
                        from.x + 0.2 * unit(),
                        from.y + 0.2 * unit(),
                        from.z + 0.2 * unit(),
                    );
                    segments[i] = seg(from, to, parent);
                }
                if j % 7 == 3 && n >= 3 {
                    // A hand-edited parent cycle.
                    segments[order[1]].parent_idx = Some(order[2]);
                    segments[order[2]].parent_idx = Some(order[1]);
                }
                axons.push(crate::morphology::Axon {
                    neuron_layer: l,
                    neuron_id: j,
                    segments,
                    ..Default::default()
                });
            }
            morph.somas.push(somas);
            morph.axons.push(axons);
        }
        for s in 0..synapses {
            let pre_layer = match s % 17 {
                0 => -1,
                1 => layers as isize + 1,
                _ => (unit() * layers as f32) as isize,
            };
            let pre_id = (unit() * cells as f32) as usize + usize::from(s % 29 == 0) * cells;
            let axon = usize::try_from(pre_layer)
                .ok()
                .and_then(|l| morph.axons.get(l))
                .and_then(|layer| layer.get(pre_id));
            let (axon_seg_idx, pre_site) = match axon {
                Some(axon) if s % 13 != 0 => {
                    let k =
                        (unit() * axon.segments.len() as f32) as usize + usize::from(s % 31 == 0);
                    let site = axon
                        .segments
                        .get(k)
                        .map(|g| g.from.lerp(g.to, unit()))
                        .unwrap_or(p(unit(), unit(), unit()));
                    (Some(k), p(site.x + 0.01 * unit(), site.y, site.z))
                }
                _ => (None, p(unit(), unit(), unit())),
            };
            morph.synapses.push(Synapse {
                kind: crate::morphology::SynKind::HiddenFwd,
                pre_layer,
                pre_id,
                post_layer: 0,
                post_id: 0,
                pre_site,
                post_site: p(0.0, 0.0, 0.0),
                axon_seg_idx,
                dend_seg_idx: None,
                bend: None,
                weight: 0.1,
                p_release: 1.0,
                delay_ms: 1.0,
                stimuli: 0.0,
            });
        }
        morph
    }

    #[test]
    fn by_axon_and_on_demand_lengths_are_bit_identical() {
        for seed in 0..8 {
            let morph = random_morphology(seed, 3, 40, 1500);
            let on_demand = hidden_bouton_path_lengths_on_demand(&morph);
            let by_axon = hidden_bouton_path_lengths_by_axon(&morph);
            assert_eq!(on_demand.len(), morph.synapses.len());
            let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&on_demand), bits(&by_axon), "seed {seed}");
            for (syn, len) in morph.synapses.iter().zip(&on_demand) {
                let hidden = hidden_presynaptic(&morph, syn).is_some();
                assert_eq!(len.is_nan(), !hidden, "{syn:?}: {len}");
                if hidden {
                    // Never shorter than the straight soma -> bouton line.
                    let soma = morph.somas[syn.pre_layer as usize][syn.pre_id].pos;
                    assert!(*len + 1.0e-5 >= soma.dist(syn.pre_site), "{len}");
                }
            }
        }
        // The dispatcher groups by axon for large networks.
        let large = random_morphology(99, 2, 30, PARALLEL_MIN_SYNAPSES);
        let bits = |v: Vec<f32>| v.into_iter().map(f32::to_bits).collect::<Vec<_>>();
        assert_eq!(
            bits(hidden_bouton_path_lengths(&large)),
            bits(hidden_bouton_path_lengths_on_demand(&large))
        );
    }
}
