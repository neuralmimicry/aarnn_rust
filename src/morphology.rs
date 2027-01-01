// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # Biological Morphology and Developmental Simulation
//!
//! This module implements the dynamic 3D physical growth and structural plasticity
//! core of the engine ( Adaptive Axonal-Relay Neural Network - AARNN).
//!
//! ## Overview
//! Unlike traditional SNNs with fixed connectivity, this module simulates:
//! 1. **Soma Placement**: Neurons (sensory, hidden, output) are placed in a 3D volume.
//! 2. **Morphological Growth**: Axons and dendrites grow as directed segments in 3D
//!    space, driven by activity-dependent "energy" and spatial gradients.
//! 3. **Synaptogenesis**: Synapses are formed dynamically when axons and dendritic
//!    boutons come into close physical proximity.
//! 4. **Pruning**: Weak or inactive connections and their associated morphology
//!    can retract or be removed over time.
//! 5. **Physical Conduction**: Signal propagation delays are explicitly calculated
//!    based on the length and conduction velocity of each axonal/dendritic segment.
//!
//! ## Key Structures
//! - `Point3`: Basic 3D coordinate and vector math.
//! - `Soma`: Represents the cell body of a neuron.
//! - `MorphoSegment`: A directed cylinder in 3D representing a piece of an axon or dendrite.
//! - `Morphology`: The top-level container for all physical structures in the simulation.
#![cfg(feature = "morpho")]

use fastrand;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
pub(crate) struct NoHasher(u64);
impl Hasher for NoHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _bytes: &[u8]) {}
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }
}
pub(crate) type FastHashMap<K, V> = HashMap<K, V, BuildHasherDefault<NoHasher>>;
#[cfg(not(feature = "parallel"))]
use crate::runner::IntoParallelIterator;
#[cfg(feature = "parallel")]
use rayon::prelude::*;
#[cfg(feature = "opencl")]
use std::sync::Arc;

#[cfg(feature = "opencl")]
use crate::cl_compute::OpenCLManager;
#[cfg(feature = "opencl")]
use crate::cl_compute::{
    Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE, CL_TRUE, ClError, ExecuteKernel,
};

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Point3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Point3 {
    pub fn dist_sq(&self, other: Point3) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }
    pub fn dist(&self, other: Point3) -> f32 {
        self.dist_sq(other).sqrt()
    }
    pub fn add(&self, other: Point3) -> Point3 {
        Point3 {
            x: self.x + other.x,
            y: self.y + other.y,
            z: self.z + other.z,
        }
    }
    pub fn sub(&self, other: Point3) -> Point3 {
        Point3 {
            x: self.x - other.x,
            y: self.y - other.y,
            z: self.z - other.z,
        }
    }
    pub fn mul(&self, s: f32) -> Point3 {
        Point3 {
            x: self.x * s,
            y: self.y * s,
            z: self.z * s,
        }
    }
    pub fn dot(&self, other: Point3) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }
    pub fn mag(&self) -> f32 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }
    pub fn normalize(&self) -> Point3 {
        let m = self.mag();
        if m > 1e-9 { self.mul(1.0 / m) } else { *self }
    }
    pub fn lerp(&self, other: Point3, t: f32) -> Point3 {
        Point3 {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
            z: self.z + (other.z - self.z) * t,
        }
    }
}

// Preserve attachment fractions when a parent grows. Connecting every child
// to segment zero destroys existing bends and turns an arbor into a fan.
fn moved_attachment(
    point: Point3,
    old_from: Point3,
    old_to: Point3,
    new_from: Point3,
    new_to: Point3,
) -> Point3 {
    let direction = old_to.sub(old_from);
    let denominator = direction.dot(direction);
    let fraction = if denominator > 1e-12 {
        (point.sub(old_from).dot(direction) / denominator).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let offset = point.sub(old_from.lerp(old_to, fraction));
    new_from.lerp(new_to, fraction).add(offset)
}

fn retain_axon_attachments(old: &[AxonSeg], grown: &mut [AxonSeg]) {
    for index in 0..grown.len() {
        if let Some(parent) = grown[index]
            .parent_idx
            .filter(|p| *p < index && *p < old.len())
        {
            grown[index].from = moved_attachment(
                old[index].from,
                old[parent].from,
                old[parent].to,
                grown[parent].from,
                grown[parent].to,
            );
        }
        grown[index].length = grown[index].from.dist(grown[index].to);
    }
}

fn retain_dendrite_attachments(old: &[DendSeg], grown: &mut [DendSeg]) {
    for index in 0..grown.len() {
        if let Some(parent) = grown[index]
            .parent_idx
            .filter(|p| *p < index && *p < old.len())
        {
            grown[index].to = moved_attachment(
                old[index].to,
                old[parent].from,
                old[parent].to,
                grown[parent].from,
                grown[parent].to,
            );
        }
        grown[index].length = grown[index].from.dist(grown[index].to);
    }
}

#[inline(always)]
pub fn dist2_point_to_segment(p: Point3, a: Point3, b: Point3) -> (f32, Point3) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let dz = b.z - a.z;
    let len2 = dx * dx + dy * dy + dz * dz;
    if len2 < 1e-12 {
        return (p.dist_sq(a), a);
    }

    let t = ((p.x - a.x) * dx + (p.y - a.y) * dy + (p.z - a.z) * dz) / len2;
    let t = t.clamp(0.0, 1.0);

    let proj = Point3 {
        x: a.x + t * dx,
        y: a.y + t * dy,
        z: a.z + t * dz,
    };
    (p.dist_sq(proj), proj)
}

#[inline(always)]
pub(crate) fn seg_seg_min_dist_sq(a0: Point3, a1: Point3, b0: Point3, b1: Point3) -> f32 {
    let ux = a1.x - a0.x;
    let uy = a1.y - a0.y;
    let uz = a1.z - a0.z;
    let vx = b1.x - b0.x;
    let vy = b1.y - b0.y;
    let vz = b1.z - b0.z;
    let wx0 = a0.x - b0.x;
    let wy0 = a0.y - b0.y;
    let wz0 = a0.z - b0.z;

    let a = ux * ux + uy * uy + uz * uz;
    let b = ux * vx + uy * vy + uz * vz;
    let c = vx * vx + vy * vy + vz * vz;
    let d = ux * wx0 + uy * wy0 + uz * wz0;
    let e = vx * wx0 + vy * wy0 + vz * wz0;

    let denom = a * c - b * b;

    // f32-friendly epsilon
    const EPS: f32 = 1e-6;

    let (mut s_n, mut s_d, mut t_n, mut t_d);

    if denom <= EPS {
        s_n = 0.0;
        s_d = 1.0;
        t_n = e;
        t_d = c;
    } else {
        s_n = b * e - c * d;
        t_n = a * e - b * d;
        s_d = denom;
        t_d = denom;

        if s_n < 0.0 {
            s_n = 0.0;
            t_n = e;
            t_d = c;
        } else if s_n > s_d {
            s_n = s_d;
            t_n = e + b;
            t_d = c;
        }
    }

    if t_n < 0.0 {
        t_n = 0.0;
        if -d < 0.0 {
            s_n = 0.0;
        } else if -d > a {
            s_n = s_d;
        } else {
            s_n = -d;
            s_d = a;
        }
    } else if t_n > t_d {
        t_n = t_d;
        let db = -d + b;
        if db < 0.0 {
            s_n = 0.0;
        } else if db > a {
            s_n = s_d;
        } else {
            s_n = db;
            s_d = a;
        }
    }

    let sc = if s_d.abs() <= EPS {
        0.0
    } else {
        s_n * (1.0 / s_d)
    };
    let tc = if t_d.abs() <= EPS {
        0.0
    } else {
        t_n * (1.0 / t_d)
    };

    let dx = wx0 + sc * ux - tc * vx;
    let dy = wy0 + sc * uy - tc * vy;
    let dz = wz0 + sc * uz - tc * vz;

    dx.mul_add(dx, dy.mul_add(dy, dz * dz))
}

fn aabb_overlap(a0: &Point3, a1: &Point3, b0: &Point3, b1: &Point3, pad: f32) -> bool {
    let (ax0, ay0, az0) = (
        a0.x.min(a1.x) - pad,
        a0.y.min(a1.y) - pad,
        a0.z.min(a1.z) - pad,
    );
    let (ax1, ay1, az1) = (
        a0.x.max(a1.x) + pad,
        a0.y.max(a1.y) + pad,
        a0.z.max(a1.z) + pad,
    );
    let (bx0, by0, bz0) = (
        b0.x.min(b1.x) - pad,
        b0.y.min(b1.y) - pad,
        b0.z.min(b1.z) - pad,
    );
    let (bx1, by1, bz1) = (
        b0.x.max(b1.x) + pad,
        b0.y.max(b1.y) + pad,
        b0.z.max(b1.z) + pad,
    );
    !(ax1 < bx0 || bx1 < ax0 || ay1 < by0 || by1 < ay0 || az1 < bz0 || bz1 < az0)
}

/// The synapses the uniqueness pass (`from_weights` with
/// `enforce_unique_geometry`) acts on for each synapse, found without the
/// pairwise scan.
///
/// The pass acts on `j` for `i` when the segments' boxes, padded by `eps`,
/// overlap and the segments are closer than `eps` (`seg_seg_min_dist_sq`)
/// or nearly colinear (`near_colinear_overlap`). Both tests read only the
/// original sites, so the set of such `j` and their distances do not depend
/// on the order in which the pass visits them. [`UniquenessIndex::conflicts`]
/// returns them in ascending `j`, the order of the pairwise scan, so the
/// pass gives the same bits.
///
/// Two indexes each hold a superset of one clause:
///
/// - Near. A computed `seg_seg_min_dist_sq < eps²` means two points of the
///   segments lie closer than `near` (`eps` plus a bound on the f32
///   rounding). Their midpoint lies within `near / 2` of both segments, so
///   the segments share a cell when each is entered into every cell that
///   its `near / 2` neighbourhood touches. A segment touches cells along
///   its length, not across its bounding box.
/// - Colinear. `near_colinear_overlap` needs directions within
///   acos(0.995) of each other (either sense), `j` at least 5 % as long as
///   `i`, and overlapping padded boxes. Segments are binned by direction
///   (a cube map) and by padded-box size (a loose grid per level, entered
///   at the cell of the box's low corner). A query visits the
///   neighbouring direction bins, the levels that can hold long enough
///   segments, and the cells whose boxes can reach its own.
///
/// Cost is about the local density, not the number of synapses.
#[cfg(feature = "parallel")]
struct UniquenessIndex {
    segments: Vec<(Point3, Point3)>,
    eps: f32,
    eps2: f32,
    near: CellLists,
    near_radius: f64,
    near_cell: f64,
    colinear: CellLists,
    colinear_level0: f64,
    colinear_levels: u32,
    /// Neighbouring direction bins (either sense) of each bin.
    dir_neighbours: Vec<Vec<u16>>,
    /// Segments with a non-finite coordinate, which neither index holds
    /// (`near_colinear_overlap` can still accept them): every query scans
    /// them, and they scan everything.
    wild: Vec<u32>,
}

/// Grid cells to the ascending segment indices entered there.
#[cfg(feature = "parallel")]
struct CellLists {
    ranges: FastHashMap<u64, (u32, u32)>,
    items: Vec<u32>,
}

#[cfg(feature = "parallel")]
impl CellLists {
    fn build(mut pairs: Vec<(u64, u32)>) -> Self {
        pairs.par_sort_unstable();
        pairs.dedup();
        let mut ranges = FastHashMap::default();
        let mut start = 0usize;
        while start < pairs.len() {
            let key = pairs[start].0;
            let mut end = start + 1;
            while end < pairs.len() && pairs[end].0 == key {
                end += 1;
            }
            ranges.insert(key, (start as u32, end as u32));
            start = end;
        }
        let items = pairs.into_iter().map(|(_, j)| j).collect();
        Self { ranges, items }
    }

    fn get(&self, key: u64) -> &[u32] {
        match self.ranges.get(&key) {
            Some(&(start, end)) => &self.items[start as usize..end as usize],
            None => &[],
        }
    }
}

/// A grid cell (16 bits per axis, wrapping: far cells may share a key,
/// which only adds candidates) under `tag`, mixed for the identity hasher.
#[cfg(feature = "parallel")]
fn grid_key(tag: u64, x: i64, y: i64, z: i64) -> u64 {
    let packed = (tag << 48)
        ^ (((x as u64) & 0xffff) << 32)
        ^ (((y as u64) & 0xffff) << 16)
        ^ ((z as u64) & 0xffff);
    let h = packed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^ (h >> 29)
}

#[cfg(feature = "parallel")]
const UNIQUENESS_DIR_BINS: usize = 8;

/// The cube-map direction bin of `d` (not normalised; non-zero).
#[cfg(feature = "parallel")]
fn uniqueness_dir_bin(d: [f64; 3]) -> usize {
    let (ax, ay, az) = (d[0].abs(), d[1].abs(), d[2].abs());
    let (face, u, v) = if ax >= ay && ax >= az {
        (usize::from(d[0] < 0.0), d[1] / ax, d[2] / ax)
    } else if ay >= az {
        (2 + usize::from(d[1] < 0.0), d[0] / ay, d[2] / ay)
    } else {
        (4 + usize::from(d[2] < 0.0), d[0] / az, d[1] / az)
    };
    let g = UNIQUENESS_DIR_BINS as f64;
    let cell = |w: f64| (((w + 1.0) * 0.5 * g).floor() as i64).clamp(0, g as i64 - 1) as usize;
    (face * UNIQUENESS_DIR_BINS + cell(u)) * UNIQUENESS_DIR_BINS + cell(v)
}

/// Bin centre (unit) and angular radius: the largest angle to a corner,
/// which bounds every direction of the (convex, gnomonic) cell.
#[cfg(feature = "parallel")]
fn uniqueness_dir_bin_shape(bin: usize) -> ([f64; 3], f64) {
    let g = UNIQUENESS_DIR_BINS;
    let face = bin / (g * g);
    let (iu, iv) = ((bin / g) % g, bin % g);
    let on_face = |u: f64, v: f64| -> [f64; 3] {
        let s = if face.is_multiple_of(2) { 1.0 } else { -1.0 };
        let p = match face / 2 {
            0 => [s, u, v],
            1 => [u, s, v],
            _ => [u, v, s],
        };
        let n = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        [p[0] / n, p[1] / n, p[2] / n]
    };
    let edge = |i: usize| -1.0 + 2.0 * i as f64 / g as f64;
    let mid = |i: usize| -1.0 + 2.0 * (i as f64 + 0.5) / g as f64;
    let centre = on_face(mid(iu), mid(iv));
    let mut radius: f64 = 0.0;
    for (a, b) in [(iu, iv), (iu + 1, iv), (iu, iv + 1), (iu + 1, iv + 1)] {
        let c = on_face(edge(a), edge(b));
        let dot = (c[0] * centre[0] + c[1] * centre[1] + c[2] * centre[2]).clamp(-1.0, 1.0);
        radius = radius.max(libm::acos(dot));
    }
    (centre, radius)
}

#[cfg(feature = "parallel")]
impl UniquenessIndex {
    /// `acos(0.995)` (`near_colinear_overlap`) plus a margin for its f32
    /// rounding.
    const COLINEAR_ANGLE: f64 = 0.100_167_421_161_559_8 + 0.01;
    /// `near_colinear_overlap` needs a projected overlap above 5 % of the
    /// query's length, so the other segment is at least that long.
    const COLINEAR_MIN_LENGTH_RATIO: f64 = 0.049;

    fn build(segments: Vec<(Point3, Point3)>, eps: f32) -> Self {
        let max_abs = segments
            .par_iter()
            .map(|(a, b)| {
                [a.x, a.y, a.z, b.x, b.y, b.z]
                    .iter()
                    .filter(|v| v.is_finite())
                    .fold(0.0f64, |m, v| m.max((*v as f64).abs()))
            })
            .reduce(|| 0.0, f64::max);
        // A computed distance below `eps` leaves the true distance below
        // `near`: the f32 rounding of `seg_seg_min_dist_sq` is a few ulps of
        // the coordinates (see `uniqueness_index_finds_every_conflict`).
        let near = eps as f64 * (1.0 + 1.0e-4) + 2.0e-5 * (1.0 + max_abs);
        let near_radius = near * 0.5;
        let near_cell = near * 2.0;

        let mut index = Self {
            segments,
            eps,
            eps2: eps * eps,
            near: CellLists::build(Vec::new()),
            near_radius,
            near_cell,
            colinear: CellLists::build(Vec::new()),
            colinear_level0: 0.0,
            colinear_levels: 0,
            dir_neighbours: Vec::new(),
            wild: Vec::new(),
        };
        index.wild = (0..index.segments.len())
            .filter(|&i| !Self::finite(&index.segments[i]))
            .map(|i| i as u32)
            .collect();
        let near_pairs: Vec<(u64, u32)> = (0..index.segments.len())
            .into_par_iter()
            .flat_map_iter(|i| {
                let mut keys = Vec::new();
                index.near_cells(i, &mut keys);
                keys.into_iter().map(move |k| (k, i as u32))
            })
            .collect();
        index.near = CellLists::build(near_pairs);

        // Loose grid for the colinear clause: level 0 holds padded boxes up
        // to the median extent.
        let mut extents: Vec<f64> = index
            .segments
            .par_iter()
            .map(|(a, b)| Self::padded_extent(a, b, eps))
            .filter(|e| e.is_finite())
            .collect();
        let level0 = if extents.is_empty() {
            1.0
        } else {
            let mid = extents.len() / 2;
            let (_, median, _) = extents.select_nth_unstable_by(mid, f64::total_cmp);
            median.max(2.0 * eps as f64).max(1.0e-9)
        };
        let largest = extents.iter().copied().fold(0.0f64, f64::max);
        let mut levels = 1u32;
        while levels < 48 && libm::scalbn(level0, levels as i32 - 1) < largest {
            levels += 1;
        }
        index.colinear_level0 = level0;
        index.colinear_levels = levels;
        let colinear_pairs: Vec<(u64, u32)> = (0..index.segments.len())
            .into_par_iter()
            .filter_map(|i| index.colinear_key(i).map(|k| (k, i as u32)))
            .collect();
        index.colinear = CellLists::build(colinear_pairs);

        let bins = 6 * UNIQUENESS_DIR_BINS * UNIQUENESS_DIR_BINS;
        let shapes: Vec<([f64; 3], f64)> = (0..bins).map(uniqueness_dir_bin_shape).collect();
        index.dir_neighbours = shapes
            .iter()
            .map(|(c, r)| {
                (0..bins)
                    .filter(|&b| {
                        let (d, rb) = shapes[b];
                        let dot = (c[0] * d[0] + c[1] * d[1] + c[2] * d[2]).abs().min(1.0);
                        libm::acos(dot) <= r + rb + Self::COLINEAR_ANGLE
                    })
                    .map(|b| b as u16)
                    .collect()
            })
            .collect();
        index
    }

    fn finite((a, b): &(Point3, Point3)) -> bool {
        [a.x, a.y, a.z, b.x, b.y, b.z].iter().all(|v| v.is_finite())
    }

    /// The box `aabb_overlap` uses, per axis `(lo, hi)`, as f32 then f64.
    fn padded_box(a: &Point3, b: &Point3, pad: f32) -> [(f64, f64); 3] {
        let axis = |p: f32, q: f32| ((p.min(q) - pad) as f64, (p.max(q) + pad) as f64);
        [axis(a.x, b.x), axis(a.y, b.y), axis(a.z, b.z)]
    }

    fn padded_extent(a: &Point3, b: &Point3, pad: f32) -> f64 {
        Self::padded_box(a, b, pad)
            .iter()
            .map(|(lo, hi)| hi - lo)
            .fold(0.0f64, f64::max)
    }

    /// Every near-grid cell within `near_radius` of segment `i`, covering
    /// the segment piece by piece (each piece at most one cell long).
    fn near_cells(&self, i: usize, keys: &mut Vec<u64>) {
        let (a, b) = self.segments[i];
        let p = [a.x as f64, a.y as f64, a.z as f64];
        let q = [b.x as f64, b.y as f64, b.z as f64];
        if p.iter().chain(q.iter()).any(|v| !v.is_finite()) {
            return; // never closer than eps to anything
        }
        let c = self.near_cell;
        let span = (0..3).map(|k| (q[k] - p[k]).abs()).fold(0.0f64, f64::max);
        let pieces = ((span / c).ceil() as usize).clamp(1, 1 << 20);
        // Rounding of the piece ends and of the cell division.
        let r = self.near_radius * (1.0 + 1.0e-9) + 1.0e-12 * (1.0 + p[0].abs().max(q[0].abs()));
        let at = |t: f64| [0, 1, 2].map(|k| p[k] + (q[k] - p[k]) * t);
        keys.clear();
        for s in 0..pieces {
            let e0 = at(s as f64 / pieces as f64);
            let e1 = at((s + 1) as f64 / pieces as f64);
            let range = [0, 1, 2].map(|k| {
                let lo = e0[k].min(e1[k]) - r;
                let hi = e0[k].max(e1[k]) + r;
                ((lo / c).floor() as i64, (hi / c).floor() as i64)
            });
            for x in range[0].0..=range[0].1 {
                for y in range[1].0..=range[1].1 {
                    for z in range[2].0..=range[2].1 {
                        keys.push(grid_key(0, x, y, z));
                    }
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
    }

    /// `(u, |u|²)` as `near_colinear_overlap` computes them, if non-degenerate.
    fn colinear_direction(a: &Point3, b: &Point3) -> Option<[f64; 3]> {
        let (ux, uy, uz) = (b.x - a.x, b.y - a.y, b.z - a.z);
        let du2 = ux * ux + uy * uy + uz * uz;
        if du2 < 1e-12 || !du2.is_finite() {
            return None; // `near_colinear_overlap` is false either way
        }
        Some([ux as f64, uy as f64, uz as f64])
    }

    fn colinear_level(&self, extent: f64) -> u32 {
        let mut level = 0u32;
        while level + 1 < self.colinear_levels
            && libm::scalbn(self.colinear_level0, level as i32) < extent
        {
            level += 1;
        }
        level
    }

    fn colinear_tag(bin: usize, level: u32) -> u64 {
        1 + bin as u64 + 512 * level as u64
    }

    fn colinear_key(&self, i: usize) -> Option<u64> {
        if !Self::finite(&self.segments[i]) {
            return None;
        }
        let (a, b) = &self.segments[i];
        let d = Self::colinear_direction(a, b)?;
        let bx = Self::padded_box(a, b, self.eps);
        let extent = bx.iter().map(|(lo, hi)| hi - lo).fold(0.0f64, f64::max);
        let level = self.colinear_level(extent);
        let c = libm::scalbn(self.colinear_level0, level as i32);
        let cell = |v: f64| (v / c).floor() as i64;
        Some(grid_key(
            Self::colinear_tag(uniqueness_dir_bin(d), level),
            cell(bx[0].0),
            cell(bx[1].0),
            cell(bx[2].0),
        ))
    }

    /// The `j` the uniqueness pass acts on for synapse `i`, ascending, with
    /// `seg_seg_min_dist_sq` of the original segments.
    fn conflicts(&self, i: usize, found: &mut Vec<(u32, f32)>, keys: &mut Vec<u64>) {
        found.clear();
        let (a0, a1) = self.segments[i];
        let consider = |j: u32, found: &mut Vec<(u32, f32)>| {
            let ju = j as usize;
            if ju == i {
                return;
            }
            let (b0, b1) = self.segments[ju];
            if !aabb_overlap(&a0, &a1, &b0, &b1, self.eps) {
                return;
            }
            let dist2 = seg_seg_min_dist_sq(a0, a1, b0, b1);
            if dist2 < self.eps2 || near_colinear_overlap(a0, a1, b0, b1) {
                found.push((j, dist2));
            }
        };

        if !Self::finite(&self.segments[i]) {
            for j in 0..self.segments.len() as u32 {
                consider(j, found);
            }
            return; // ascending and unique already
        }
        for &j in &self.wild {
            consider(j, found);
        }
        self.near_cells(i, keys);
        for &key in keys.iter() {
            for &j in self.near.get(key) {
                consider(j, found);
            }
        }

        if let Some(d) = Self::colinear_direction(&a0, &a1) {
            let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            let bx = Self::padded_box(&a0, &a1, self.eps);
            let bin = uniqueness_dir_bin(d);
            for level in 0..self.colinear_levels {
                let c = libm::scalbn(self.colinear_level0, level as i32);
                // A box at this level spans at most `c` per axis, so the
                // segment is at most sqrt(3) c long.
                if 3f64.sqrt() * c * (1.0 + 1.0e-6) < Self::COLINEAR_MIN_LENGTH_RATIO * length {
                    continue;
                }
                // Low corners that can reach this box: [lo - c, hi].
                let range = bx.map(|(lo, hi)| {
                    (
                        ((lo - c) / c - 1.0e-6).floor() as i64,
                        (hi / c + 1.0e-6).floor() as i64,
                    )
                });
                for &nb in &self.dir_neighbours[bin] {
                    let tag = Self::colinear_tag(nb as usize, level);
                    for x in range[0].0..=range[0].1 {
                        for y in range[1].0..=range[1].1 {
                            for z in range[2].0..=range[2].1 {
                                for &j in self.colinear.get(grid_key(tag, x, y, z)) {
                                    consider(j, found);
                                }
                            }
                        }
                    }
                }
            }
        }
        found.sort_unstable_by_key(|&(j, _)| j);
        found.dedup_by_key(|&mut (j, _)| j);
    }
}

/// The uniqueness pass (`from_weights`, `enforce_unique_geometry`) on the
/// parallel path: each synapse against the synapses `conflicts` names for
/// it (ascending, with their `seg_seg_min_dist_sq`), reading the sites of
/// `others`, the synapses before the pass. A conflicting synapse's post
/// site moves by a growing jitter until it clears, or is marked bent.
#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)]
fn enforce_unique_synapse_segments<C, J>(
    synapses: &mut [Synapse],
    others: &[Synapse],
    conflicts: C,
    eps2: f32,
    max_tries: usize,
    synapse_offset: f32,
    use_mid_bends: bool,
    jitter2: &J,
) where
    C: Fn(usize, &mut Vec<(u32, f32)>, &mut Vec<u64>) + Sync,
    J: Fn(u64) -> (f32, f32) + Sync,
{
    synapses.par_iter_mut().enumerate().for_each_init(
        || (Vec::new(), Vec::new()),
        |(found, keys), (i, syn_i)| {
            let a0 = syn_i.pre_site;
            let a1 = syn_i.post_site;
            conflicts(i, found, keys);
            for &(j, dist2) in found.iter() {
                let j = j as usize;
                let b0 = others[j].pre_site;
                let b1 = others[j].post_site;
                let seed = ((syn_i.pre_id() as u64) << 20)
                    ^ (syn_i.post_id() as u64)
                    ^ (i as u64)
                    ^ 0x55AACC55;
                let (jx, jy) = jitter2(seed);
                let mut fixed = false;
                for t in 1..=max_tries {
                    let dz = jy * (synapse_offset * 0.25) * (t as f32 / max_tries as f32);
                    let dx = jx * (synapse_offset * 0.12) * (t as f32 / max_tries as f32);
                    let dy = jy * (synapse_offset * 0.12) * (t as f32 / max_tries as f32);
                    let mut new_post = syn_i.post_site;
                    new_post.z = (new_post.z + dz).clamp(-1.0, 1.0);
                    new_post.x = (new_post.x + dx).clamp(-1.0, 1.0);
                    new_post.y = (new_post.y + dy).clamp(-1.0, 1.0);
                    let nd2 = seg_seg_min_dist_sq(a0, new_post, b0, b1);
                    if nd2 >= eps2 {
                        syn_i.post_site = new_post;
                        fixed = true;
                        break;
                    }
                }
                if !fixed && use_mid_bends {
                    let seed2 = ((others[j].pre_id() as u64) << 20)
                        ^ (others[j].post_id() as u64)
                        ^ (j as u64)
                        ^ 0xAA55AA55;
                    let (jx2, jy2) = jitter2(seed2);
                    let mid = Point3 {
                        x: (a0.x + a1.x) * 0.5 + jx2 * synapse_offset * 0.25,
                        y: (a0.y + a1.y) * 0.5 + jy2 * synapse_offset * 0.25,
                        z: (a0.z + a1.z) * 0.5 + jy * synapse_offset * 0.2,
                    };
                    // Accept the bend if it improves separation against j.
                    let nd1 = seg_seg_min_dist_sq(a0, mid, b0, b1)
                        .min(seg_seg_min_dist_sq(mid, a1, b0, b1));
                    if nd1 > dist2 {
                        syn_i.set_bent(true);
                    }
                }
            }
        },
    );
}

/// `from_weights`' site jitter (a copy for the pass tests).
#[cfg(all(test, feature = "parallel"))]
fn site_jitter2(seed: u64) -> (f32, f32) {
    let mut x = seed.wrapping_mul(0x9E3779B185EBCA87);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    let a = ((x as u128).wrapping_mul(48271) % 10_000) as f32 / 5000.0 - 1.0;
    let b = ((x as u128).wrapping_mul(69621) % 10_000) as f32 / 5000.0 - 1.0;
    (a.max(-1.0).min(1.0), b.max(-1.0).min(1.0))
}

/// Uniform-grid neighbours of points closer than `radius` (cell = radius):
/// ascending indices of all points in the 27 surrounding cells, a superset of
/// those within `radius`, in the order a full ascending scan would meet them.
struct PointGrid {
    cell: f32,
    cells: HashMap<(i32, i32, i32), Vec<u32>>,
}

impl PointGrid {
    fn key(&self, p: &Point3) -> (i32, i32, i32) {
        (
            (p.x / self.cell).floor() as i32,
            (p.y / self.cell).floor() as i32,
            (p.z / self.cell).floor() as i32,
        )
    }

    fn build(points: impl Iterator<Item = Point3>, radius: f32) -> Self {
        let mut grid = Self {
            cell: radius.max(1.0e-6),
            cells: HashMap::new(),
        };
        for (index, p) in points.enumerate() {
            let key = grid.key(&p);
            grid.cells.entry(key).or_default().push(index as u32);
        }
        grid
    }

    fn neighbours(&self, p: &Point3) -> Vec<u32> {
        let (kx, ky, kz) = self.key(p);
        let mut out = Vec::new();
        for x in kx - 1..=kx + 1 {
            for y in ky - 1..=ky + 1 {
                for z in kz - 1..=kz + 1 {
                    if let Some(items) = self.cells.get(&(x, y, z)) {
                        out.extend_from_slice(items);
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }
}

#[inline(always)]
fn near_colinear_overlap(a0: Point3, a1: Point3, b0: Point3, b1: Point3) -> bool {
    let ux = a1.x - a0.x;
    let uy = a1.y - a0.y;
    let uz = a1.z - a0.z;
    let vx = b1.x - b0.x;
    let vy = b1.y - b0.y;
    let vz = b1.z - b0.z;

    let du2 = ux * ux + uy * uy + uz * uz;
    let dv2 = vx * vx + vy * vy + vz * vz;
    if du2 < 1e-12 || dv2 < 1e-12 {
        return false;
    }

    let dot = ux * vx + uy * vy + uz * vz;
    // |cos(theta)| > 0.995  <=>  dot^2 > (0.995^2) * du2 * dv2
    const C2: f32 = 0.995 * 0.995;
    if dot * dot < C2 * du2 * dv2 {
        return false;
    }

    // Project b endpoints onto a using du2 directly (no sqrt)
    #[inline(always)]
    fn proj(p: Point3, a0: Point3, ux: f32, uy: f32, uz: f32, du2: f32) -> f32 {
        ((p.x - a0.x) * ux + (p.y - a0.y) * uy + (p.z - a0.z) * uz) / du2
    }

    let mut t0 = proj(b0, a0, ux, uy, uz, du2);
    let mut t1 = proj(b1, a0, ux, uy, uz, du2);
    if t0 > t1 {
        std::mem::swap(&mut t0, &mut t1);
    }

    let lo = t0.max(0.0);
    let hi = t1.min(1.0);
    hi - lo > 0.05
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SynKind {
    In,
    HiddenFwd,
    HiddenBwd,
    HiddenRec,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DendriteType {
    Generic,
    Apical,
    Basal,
}

impl Default for DendriteType {
    fn default() -> Self {
        Self::Generic
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum OrganelleKind {
    Mitochondria,
    Nucleus,
    #[allow(dead_code)]
    Ribosome,
    #[allow(dead_code)]
    Lysosome,
    GolgiApparatus,
    EndoplasmicReticulum,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct SkullMembrane {
    pub center: Point3,
    /// Legacy spherical radius kept for backward compatibility and quick UI fallbacks
    pub radius: f32,
    /// Optional per‑axis radii for an axis‑aligned ellipsoid that better fits the neuron cloud
    pub radii: Option<(f32, f32, f32)>,
    /// Optional alpha radius for concave hull / alpha-shape volume
    pub alpha_radius: Option<f32>,
    pub energy_fluctuation: f32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Organelle {
    pub kind: OrganelleKind,
    pub pos: Point3,
    pub activity: f32, // 0.0 to 1.0
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Soma {
    pub id: usize,    // neuron index within its hidden layer
    pub layer: usize, // hidden layer index
    pub pos: Point3,  // position in normalized coordinates
    pub stimuli: f32, // attractant release (neurotrophins)
    pub atp: f32,     // metabolic energy level
    pub organelles: Vec<Organelle>,
    pub prev_err: Point3,     // for PID smoothing
    pub integral_err: Point3, // for PID smoothing
    pub region_name: Option<String>,
    pub type_name: Option<String>,
    /// Where the soma sits relative to the signal path.
    #[serde(default)]
    pub topology: crate::config::NeuronTopology,
    /// Where the neurites attach when that is not the soma: the junction of
    /// a unipolar cell's primary neurite (cell body fibre), the T-junction
    /// of a pseudo-unipolar stem, the dendritic pole of a bipolar cell.
    #[serde(default)]
    pub neurite_root: Option<Point3>,
    /// Spike initiation site (axon hillock / initial segment for a
    /// multipolar cell; on the primary neurite for a unipolar one; none for
    /// an anaxonal cell).
    #[serde(default)]
    pub initiation_site: Option<Point3>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AxonSeg {
    pub from: Point3,
    pub to: Point3,
    pub length: f32,
    pub stimuli: f32,
    pub parent_idx: Option<usize>,
    pub syn_index: Option<usize>,
    pub is_trunk: bool,
    /// Myelin of this stretch of axon in `[0, 1]` (the per-segment myelin
    /// model, `crate::config::MyelinModel::PerSegment`): 0 is bare axon,
    /// 1 fully wrapped internodes. Every bouton downstream shares it. A new
    /// segment starts unmyelinated; the axon initial segment
    /// ([`Self::is_axon_initial_segment`]) never myelinates. Absent from
    /// files written before 18 Dec 2026 (and omitted while 0).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub myelin: f32,
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

impl AxonSeg {
    /// The axon initial segment: the trunk that leaves the soma (no parent)
    /// and carries no bouton (a root that carries one is a collateral grown
    /// from the soma). Spikes start here; it is never myelinated.
    pub fn is_axon_initial_segment(&self) -> bool {
        self.parent_idx.is_none() && self.is_trunk && self.syn_index.is_none()
    }
}

impl Default for AxonSeg {
    fn default() -> Self {
        Self {
            from: Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            to: Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            length: 0.0,
            stimuli: 0.0,
            parent_idx: None,
            syn_index: None,
            is_trunk: true,
            myelin: 0.0,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Axon {
    pub neuron_layer: usize,
    pub neuron_id: usize,
    pub segments: Vec<AxonSeg>,
    pub stimuli: f32,
    pub atp: f32,
    #[allow(dead_code)]
    pub organelles: Vec<Organelle>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DendSeg {
    pub from: Point3,
    pub to: Point3,
    pub length: f32,
    /// Branch compartment type (apical, basal, or generic).
    pub dendrite_type: DendriteType,
    /// Initial trunk distance from soma for this branch lineage.
    pub trunk_len_from_soma: f32,
    pub stimuli: f32,
    pub parent_idx: Option<usize>,
    pub syn_index: Option<usize>,
    pub is_trunk: bool,
}

impl Default for DendSeg {
    fn default() -> Self {
        Self {
            from: Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            to: Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            length: 0.0,
            dendrite_type: DendriteType::Generic,
            trunk_len_from_soma: 0.0,
            stimuli: 0.0,
            parent_idx: None,
            syn_index: None,
            is_trunk: true,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct DendriticTree {
    pub branches: Vec<DendSeg>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Dendrite {
    pub neuron_layer: usize,
    pub neuron_id: usize,
    pub tree: DendriticTree,
    pub stimuli: f32,
    pub atp: f32,
    #[allow(dead_code)]
    pub organelles: Vec<Organelle>,
}

pub use synapse_record::{MAX_HIDDEN_LAYERS, NO_SEGMENT, Synapse, SynapseSpec};

/// The per-synapse morphology record, slimmed (18 Dec 2026,
/// docs/execplans/morphology-slimming.md): narrow private fields behind
/// accessors that keep the old wide types at the call sites.
mod synapse_record {
    use super::{Point3, SynKind};

    /// The stored "no segment" index.
    pub const NO_SEGMENT: u32 = u32::MAX;

    /// Largest layer value a synapse can name: hidden layers are
    /// `0..num_hidden_layers` and the output sink is `num_hidden_layers`, so
    /// a morphology network holds at most [`MAX_HIDDEN_LAYERS`].
    const MAX_LAYER: isize = u8::MAX as isize - 1;

    /// Most hidden layers a morphology network can have (the output sink's
    /// index must fit [`Synapse`]'s layer byte).
    pub const MAX_HIDDEN_LAYERS: usize = MAX_LAYER as usize;

    /// One contact between a presynaptic bouton and a postsynaptic site.
    ///
    /// 48 bytes. The weight lives only in the runner's weight matrices (the
    /// creation-time copy this record used to carry went stale as soon as
    /// plasticity ran). Release probability and the creation-time delay are
    /// not stored: release follows `NetworkConfig::p_release_default` and the
    /// delay is the route's (`Runner::syn_delay_and_atten`).
    #[derive(Clone, Copy)]
    pub struct Synapse {
        pub kind: SynKind,
        /// The renderer's bend flag: the straight line from `pre_site` to
        /// `post_site` nearly coincided with another synapse's and could not
        /// be moved clear, so the renderer draws it bent. Visual only.
        bent: bool,
        /// Layer + 1 (0 is the sensory source, `L + 1` the output sink).
        pre_layer: u8,
        post_layer: u8,
        pre_id: u32,
        post_id: u32,
        /// Index into the presynaptic axon's segments, or [`NO_SEGMENT`].
        axon_seg: u32,
        /// Index into the postsynaptic dendrite's branches, or [`NO_SEGMENT`].
        dend_seg: u32,
        pub pre_site: Point3,
        pub post_site: Point3,
        pub stimuli: f32,
    }

    /// A synapse in the engine's wide types, for building one
    /// (`Synapse::from(SynapseSpec { .. })`) and for reading all of it.
    #[derive(Clone, Copy, Debug)]
    pub struct SynapseSpec {
        pub kind: SynKind,
        /// -1 for the sensory source, `L` for the output sink.
        pub pre_layer: isize,
        pub pre_id: usize,
        /// -1 for the sensory source, `L` for the output layer.
        pub post_layer: isize,
        pub post_id: usize,
        pub pre_site: Point3,
        pub post_site: Point3,
        /// Index of the bouton's segment in `axon.segments`.
        pub axon_seg_idx: Option<usize>,
        /// Index of the contact's segment in `dendrite.tree.branches`.
        pub dend_seg_idx: Option<usize>,
        pub bent: bool,
        pub stimuli: f32,
    }

    fn layer_code(layer: isize) -> u8 {
        assert!(
            (-1..=MAX_LAYER).contains(&layer),
            "synapse layer {layer} is outside -1..={MAX_LAYER}"
        );
        (layer + 1) as u8
    }

    fn id_code(id: usize) -> u32 {
        u32::try_from(id).unwrap_or_else(|_| panic!("synapse neuron index {id} exceeds u32"))
    }

    fn segment_code(idx: Option<usize>) -> u32 {
        match idx {
            None => NO_SEGMENT,
            Some(i) => match u32::try_from(i) {
                Ok(code) if code != NO_SEGMENT => code,
                _ => panic!("synapse segment index {i} exceeds u32::MAX - 1"),
            },
        }
    }

    fn segment_of(code: u32) -> Option<usize> {
        (code != NO_SEGMENT).then_some(code as usize)
    }

    impl From<SynapseSpec> for Synapse {
        fn from(spec: SynapseSpec) -> Self {
            Self {
                kind: spec.kind,
                bent: spec.bent,
                pre_layer: layer_code(spec.pre_layer),
                post_layer: layer_code(spec.post_layer),
                pre_id: id_code(spec.pre_id),
                post_id: id_code(spec.post_id),
                axon_seg: segment_code(spec.axon_seg_idx),
                dend_seg: segment_code(spec.dend_seg_idx),
                pre_site: spec.pre_site,
                post_site: spec.post_site,
                stimuli: spec.stimuli,
            }
        }
    }

    impl Synapse {
        pub fn spec(&self) -> SynapseSpec {
            SynapseSpec {
                kind: self.kind,
                pre_layer: self.pre_layer(),
                pre_id: self.pre_id(),
                post_layer: self.post_layer(),
                post_id: self.post_id(),
                pre_site: self.pre_site,
                post_site: self.post_site,
                axon_seg_idx: self.axon_seg_idx(),
                dend_seg_idx: self.dend_seg_idx(),
                bent: self.bent,
                stimuli: self.stimuli,
            }
        }
        #[inline]
        pub fn pre_layer(&self) -> isize {
            self.pre_layer as isize - 1
        }
        #[inline]
        pub fn post_layer(&self) -> isize {
            self.post_layer as isize - 1
        }
        #[inline]
        pub fn pre_id(&self) -> usize {
            self.pre_id as usize
        }
        #[inline]
        pub fn post_id(&self) -> usize {
            self.post_id as usize
        }
        #[inline]
        pub fn axon_seg_idx(&self) -> Option<usize> {
            segment_of(self.axon_seg)
        }
        #[inline]
        pub fn dend_seg_idx(&self) -> Option<usize> {
            segment_of(self.dend_seg)
        }
        #[inline]
        pub fn bent(&self) -> bool {
            self.bent
        }
        pub fn set_pre_layer(&mut self, layer: isize) {
            self.pre_layer = layer_code(layer);
        }
        pub fn set_post_layer(&mut self, layer: isize) {
            self.post_layer = layer_code(layer);
        }
        pub fn set_pre_id(&mut self, id: usize) {
            self.pre_id = id_code(id);
        }
        pub fn set_post_id(&mut self, id: usize) {
            self.post_id = id_code(id);
        }
        pub fn set_axon_seg_idx(&mut self, idx: Option<usize>) {
            self.axon_seg = segment_code(idx);
        }
        pub fn set_dend_seg_idx(&mut self, idx: Option<usize>) {
            self.dend_seg = segment_code(idx);
        }
        pub fn set_bent(&mut self, bent: bool) {
            self.bent = bent;
        }
    }

    impl std::fmt::Debug for Synapse {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.spec().fmt(f)
        }
    }

    /// The file form: the old field names and wide types. Files written
    /// before the slimming also carry `weight`, `p_release`, `delay_ms`
    /// (ignored: the matrices hold the weights) and `bend`, whose point
    /// was only ever drawn as a flag.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct SynapseRecord {
        kind: SynKind,
        pre_layer: isize,
        pre_id: usize,
        post_layer: isize,
        post_id: usize,
        pre_site: Point3,
        post_site: Point3,
        #[serde(default)]
        axon_seg_idx: Option<usize>,
        #[serde(default)]
        dend_seg_idx: Option<usize>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bent: bool,
        #[serde(default, skip_serializing)]
        bend: Option<Point3>,
        #[serde(default)]
        stimuli: f32,
    }

    impl serde::Serialize for Synapse {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let s = self.spec();
            SynapseRecord {
                kind: s.kind,
                pre_layer: s.pre_layer,
                pre_id: s.pre_id,
                post_layer: s.post_layer,
                post_id: s.post_id,
                pre_site: s.pre_site,
                post_site: s.post_site,
                axon_seg_idx: s.axon_seg_idx,
                dend_seg_idx: s.dend_seg_idx,
                bent: s.bent,
                bend: None,
                stimuli: s.stimuli,
            }
            .serialize(serializer)
        }
    }

    impl<'de> serde::Deserialize<'de> for Synapse {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            use serde::de::Error;
            let r = SynapseRecord::deserialize(deserializer)?;
            if !(-1..=MAX_LAYER).contains(&r.pre_layer) || !(-1..=MAX_LAYER).contains(&r.post_layer)
            {
                return Err(D::Error::custom(format!(
                    "synapse layers {}/{} outside -1..={MAX_LAYER}",
                    r.pre_layer, r.post_layer
                )));
            }
            let fits = |v: Option<usize>| v.is_none_or(|i| i < NO_SEGMENT as usize);
            if u32::try_from(r.pre_id).is_err()
                || u32::try_from(r.post_id).is_err()
                || !fits(r.axon_seg_idx)
                || !fits(r.dend_seg_idx)
            {
                return Err(D::Error::custom("synapse index exceeds u32"));
            }
            Ok(Synapse::from(SynapseSpec {
                kind: r.kind,
                pre_layer: r.pre_layer,
                pre_id: r.pre_id,
                post_layer: r.post_layer,
                post_id: r.post_id,
                pre_site: r.pre_site,
                post_site: r.post_site,
                axon_seg_idx: r.axon_seg_idx,
                dend_seg_idx: r.dend_seg_idx,
                bent: r.bent || r.bend.is_some(),
                stimuli: r.stimuli,
            }))
        }
    }
}

/// A contact site as a fraction along one of its cell's segments, bit-exact
/// (docs/execplans/morphology-slimming.md, "Sites").
///
/// [`site_codec::encode`] returns the fraction `t` whose
/// [`site_codec::decode`] reproduces every coordinate's f32 bits, or `None`
/// when no single `t` does (the site is off the segment line, or rounding
/// makes it unreachable); such a site needs its exact xyz in a side table.
pub mod site_codec {
    use super::Point3;

    /// Fractions searched: `[-SPAN, SPAN]` (a site in line with its segment
    /// but past an end still encodes).
    const SPAN: f32 = 8.0;

    /// The point at fraction `t` from `from` to `to`; the endpoints exactly.
    #[inline]
    pub fn decode(from: Point3, to: Point3, t: f32) -> Point3 {
        if t == 0.0 {
            from
        } else if t == 1.0 {
            to
        } else {
            from.lerp(to, t)
        }
    }

    #[inline]
    pub fn same_bits(a: Point3, b: Point3) -> bool {
        a.x.to_bits() == b.x.to_bits()
            && a.y.to_bits() == b.y.to_bits()
            && a.z.to_bits() == b.z.to_bits()
    }

    /// The float's position in the total order of finite floats: adjacent
    /// values differ by one.
    fn ordered(t: f32) -> i32 {
        let bits = t.to_bits() as i32;
        if bits < 0 { i32::MIN - bits } else { bits }
    }

    fn unordered(o: i32) -> f32 {
        f32::from_bits((if o < 0 { i32::MIN - o } else { o }) as u32)
    }

    /// The middle of `[a, b)`; the ordered range spans more than `i32::MAX`.
    fn midpoint(a: i32, b: i32) -> i32 {
        ((a as i64 + b as i64).div_euclid(2)) as i32
    }

    /// The ordered fractions `[lo, hi)` within `[lo, hi)` whose coordinate
    /// `from + d * t` equals `site`. The coordinate is monotone in `t` (a
    /// rounded product, then a rounded sum), so two binary searches find
    /// the run; a coordinate the segment does not span (`d == 0`) is
    /// either every fraction or none.
    fn axis_run(from: f32, d: f32, site: f32, lo: i32, hi: i32) -> (i32, i32) {
        let at = |o: i32| from + d * unordered(o);
        if d == 0.0 {
            return if at(lo).to_bits() == site.to_bits() {
                (lo, hi)
            } else {
                (lo, lo)
            };
        }
        // `key` rises with `t` whatever the sign of `d`.
        let key = |o: i32| if d > 0.0 { at(o) } else { -at(o) };
        let target = if d > 0.0 { site } else { -site };
        let first = |pred: &dyn Fn(f32) -> bool| {
            let (mut a, mut b) = (lo, hi);
            while a < b {
                let m = midpoint(a, b);
                if pred(key(m)) {
                    b = m;
                } else {
                    a = m + 1;
                }
            }
            a
        };
        (first(&|v| v >= target), first(&|v| v > target))
    }

    /// The fraction along `from -> to` that decodes to `site` bit for bit,
    /// if any: the intersection of the three coordinates' runs.
    pub fn encode(from: Point3, to: Point3, site: Point3) -> Option<f32> {
        if same_bits(site, from) {
            return Some(0.0);
        }
        if same_bits(site, to) {
            return Some(1.0);
        }
        let (mut lo, mut hi) = (ordered(-SPAN), ordered(SPAN) + 1);
        for (f, t, p) in [
            (from.x, to.x, site.x),
            (from.y, to.y, site.y),
            (from.z, to.z, site.z),
        ] {
            let (a, b) = axis_run(f, t - f, p, lo, hi);
            (lo, hi) = (lo.max(a), hi.min(b));
            if lo >= hi {
                return None;
            }
        }
        let zero = ordered(0.0);
        let one = ordered(1.0);
        // Any fraction in the run decodes alike; prefer one that is not an
        // endpoint marker (0 and 1 decode as the endpoints themselves).
        [midpoint(lo, hi), lo, hi - 1]
            .into_iter()
            .filter(|&o| o != zero && o != one && o != ordered(-0.0))
            .map(unordered)
            .find(|&t| same_bits(decode(from, to, t), site))
    }

    /// How many synapse sites of a morphology a fraction holds exactly.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
    pub struct SiteCensus {
        /// Presynaptic sites on their bouton's axon segment.
        pub pre_on_segment: usize,
        /// Presynaptic sites with a segment that no fraction reproduces.
        pub pre_off_segment: usize,
        /// Presynaptic sites with no axon segment.
        pub pre_no_segment: usize,
        pub post_on_segment: usize,
        pub post_off_segment: usize,
        pub post_no_segment: usize,
    }

    impl SiteCensus {
        /// Sites a fraction holds exactly, of all sites.
        pub fn on_segment_share(&self) -> f64 {
            let on = self.pre_on_segment + self.post_on_segment;
            let all = on
                + self.pre_off_segment
                + self.post_off_segment
                + self.pre_no_segment
                + self.post_no_segment;
            if all == 0 {
                0.0
            } else {
                on as f64 / all as f64
            }
        }
    }
}

impl Morphology {
    /// The axon segment synapse `syn`'s bouton sits on.
    pub fn bouton_segment(&self, syn: &Synapse) -> Option<&AxonSeg> {
        let seg = syn.axon_seg_idx()?;
        let axon = match syn.pre_layer() {
            -1 => self.sensory_axons.get(syn.pre_id())?,
            l => self.axons.get(l as usize)?.get(syn.pre_id())?,
        };
        axon.segments.get(seg)
    }

    /// The dendrite segment synapse `syn` contacts (`hidden_layers` is the
    /// output layer's index).
    pub fn contact_segment(&self, syn: &Synapse, hidden_layers: usize) -> Option<&DendSeg> {
        let seg = syn.dend_seg_idx()?;
        let dendrite = match syn.post_layer() {
            l if l == hidden_layers as isize => self.output_dendrites.get(syn.post_id())?,
            -1 => self.sensory_dendrites.get(syn.post_id())?,
            l => self.dendrites.get(l as usize)?.get(syn.post_id())?,
        };
        dendrite.tree.branches.get(seg)
    }

    /// Count the synapse sites [`site_codec`] holds exactly, checking every
    /// encoded one decodes to the same bits.
    pub fn site_census(&self, hidden_layers: usize) -> site_codec::SiteCensus {
        use site_codec::{decode, encode, same_bits};
        let mut c = site_codec::SiteCensus::default();
        for syn in &self.synapses {
            match self.bouton_segment(syn) {
                None => c.pre_no_segment += 1,
                Some(seg) => match encode(seg.from, seg.to, syn.pre_site) {
                    Some(t) => {
                        assert!(same_bits(decode(seg.from, seg.to, t), syn.pre_site));
                        c.pre_on_segment += 1;
                    }
                    None => c.pre_off_segment += 1,
                },
            }
            match self.contact_segment(syn, hidden_layers) {
                None => c.post_no_segment += 1,
                Some(seg) => match encode(seg.from, seg.to, syn.post_site) {
                    Some(t) => {
                        assert!(same_bits(decode(seg.from, seg.to, t), syn.post_site));
                        c.post_on_segment += 1;
                    }
                    None => c.post_off_segment += 1,
                },
            }
        }
        c
    }
}

#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum ReleasedKind {
    In,
    Fwd { layer: usize },
    Bwd { layer: usize },
    HiddenRec { layer: usize },
    Out,
}

#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReleasedEvent {
    pub kind: ReleasedKind,
    #[allow(dead_code)]
    pub pre_layer: isize,
    #[allow(dead_code)]
    pub post_layer: isize,
    pub pre_id: usize,
    pub post_id: usize,
    pub syn_idx: Option<usize>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Morphology {
    pub somas: Vec<Vec<Soma>>,         // per hidden layer
    pub axons: Vec<Vec<Axon>>,         // per hidden layer
    pub dendrites: Vec<Vec<Dendrite>>, // per hidden layer

    pub sensory_somas: Vec<Soma>,
    pub sensory_axons: Vec<Axon>,
    pub sensory_dendrites: Vec<Dendrite>,

    pub output_somas: Vec<Soma>,
    pub output_axons: Vec<Axon>,
    pub output_dendrites: Vec<Dendrite>,

    pub synapses: Vec<Synapse>, // flat list of synapses
    /// Spatial index for fast proximity lookups (grid or octree, populated on demand)
    #[serde(skip, default)]
    pub(crate) spatial_index: Option<SpatialIndex>,
    pub skull_membrane: Option<SkullMembrane>,
    pub skull_center_integral: Point3,
    pub skull_radius_integral: f32,
    pub skull_center_prev_err: Point3,
    pub skull_radius_prev_err: f32,
    /// Neuron topology per cell type, from the network configuration: new
    /// cells (growth) are built with their type's class.
    #[serde(default)]
    pub topology_policy: TopologyPolicy,
}

/// The network's neuron topology classes (see
/// [`crate::config::NetworkConfig::neuron_topology_for`]).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TopologyPolicy {
    pub default: crate::config::NeuronTopology,
    pub by_type: std::collections::BTreeMap<String, crate::config::NeuronTopology>,
}

impl TopologyPolicy {
    pub fn from_config(config: &crate::config::NetworkConfig) -> Self {
        Self {
            default: config.neuron_topology_for(None).class,
            by_type: config
                .aarnn_neuron_topologies
                .iter()
                .filter(|(_, s)| s.class != crate::config::NeuronTopology::Unknown)
                .map(|(k, s)| (k.clone(), s.class))
                .collect(),
        }
    }

    pub fn class_for(&self, type_name: Option<&str>) -> crate::config::NeuronTopology {
        type_name
            .and_then(|t| self.by_type.get(t).copied())
            .unwrap_or(self.default)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GridEntity {
    pub pos: Point3,
    pub stimuli: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct SpatialGrid {
    pub(crate) entities: Vec<GridEntity>,
    pub(crate) cell_starts: Vec<u32>,
    pub(crate) dim: usize,
    pub(crate) cell_size: f32,
}

#[derive(Clone, Debug)]
pub(crate) enum SpatialIndex {
    Grid(SpatialGrid),
    Octree(OctreeIndex),
}

impl SpatialIndex {
    #[inline(always)]
    pub fn entities(&self) -> &[GridEntity] {
        match self {
            SpatialIndex::Grid(g) => &g.entities,
            SpatialIndex::Octree(o) => &o.entities,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OctreeIndex {
    pub(crate) entities: Vec<GridEntity>,
    root: OctreeNode,
    max_depth: u8,
    max_leaf: usize,
}

#[derive(Clone, Debug)]
struct OctreeNode {
    center: Point3,
    half: f32,
    indices: Vec<usize>,
    children: [Option<Box<OctreeNode>>; 8],
}

#[derive(Clone, Copy, Debug)]
struct SegRef {
    l: isize,
    j: usize,
    si: usize,
    min: Point3,
    max: Point3,
}

#[derive(Clone, Debug)]
enum AxonSegIndex {
    Grid {
        cell_size: f32,
        map: FastHashMap<u64, Vec<usize>>,
        segs: Vec<SegRef>,
    },
    Octree(OctreeSegIndex),
}

impl AxonSegIndex {
    fn build(segs: Vec<SegRef>, cell_size: f32, contact_dist: f32) -> Self {
        let cs = cell_size.max(0.01);
        let dim = (2.0 / cs).ceil() as usize;
        let num_cells = dim.saturating_mul(dim).saturating_mul(dim);
        // Estimate grid expansion before allocating and populating it. Long
        // or diagonal segments can touch hundreds of cells, making repeated
        // grid insertion much more expensive than the bounding-box octree.
        let mut estimated_grid_refs = 0usize;
        for seg in &segs {
            let pad = contact_dist;
            let min_gx = ((seg.min.x - pad) / cs).floor() as i64;
            let max_gx = ((seg.max.x + pad) / cs).floor() as i64;
            let min_gy = ((seg.min.y - pad) / cs).floor() as i64;
            let max_gy = ((seg.max.y + pad) / cs).floor() as i64;
            let min_gz = ((seg.min.z - pad) / cs).floor() as i64;
            let max_gz = ((seg.max.z + pad) / cs).floor() as i64;
            let cells_x = (max_gx - min_gx + 1).max(0) as usize;
            let cells_y = (max_gy - min_gy + 1).max(0) as usize;
            let cells_z = (max_gz - min_gz + 1).max(0) as usize;
            let cells = cells_x.saturating_mul(cells_y).saturating_mul(cells_z);
            if cells <= 512 {
                estimated_grid_refs = estimated_grid_refs.saturating_add(cells);
            }
        }
        let use_octree = num_cells > 2_000_000
            || (segs.len() > 512 && num_cells > segs.len().saturating_mul(64));
        let use_octree = use_octree
            || estimated_grid_refs > 1_000_000
            || (segs.len() > 512 && estimated_grid_refs > segs.len().saturating_mul(64));
        if use_octree {
            return AxonSegIndex::Octree(OctreeSegIndex::build(segs, cs));
        }

        let mut map: FastHashMap<u64, Vec<usize>> = FastHashMap::default();
        map.reserve(estimated_grid_refs.min(1_000_000));
        for (idx, seg) in segs.iter().enumerate() {
            let pad = contact_dist;
            let min_gx = ((seg.min.x - pad) / cs).floor() as i64;
            let max_gx = ((seg.max.x + pad) / cs).floor() as i64;
            let min_gy = ((seg.min.y - pad) / cs).floor() as i64;
            let max_gy = ((seg.max.y + pad) / cs).floor() as i64;
            let min_gz = ((seg.min.z - pad) / cs).floor() as i64;
            let max_gz = ((seg.max.z + pad) / cs).floor() as i64;

            if (max_gx - min_gx + 1) * (max_gy - min_gy + 1) * (max_gz - min_gz + 1) > 512 {
                continue;
            }

            for gx in min_gx..=max_gx {
                for gy in min_gy..=max_gy {
                    for gz in min_gz..=max_gz {
                        let key = (((gx + 1048576) & 0x1FFFFF) as u64)
                            | ((((gy + 1048576) & 0x1FFFFF) as u64) << 21)
                            | ((((gz + 1048576) & 0x1FFFFF) as u64) << 42);
                        map.entry(key).or_default().push(idx);
                    }
                }
            }
        }

        AxonSegIndex::Grid {
            cell_size: cs,
            map,
            segs,
        }
    }

    fn for_each_candidate<F: FnMut(usize, SegRef) -> bool>(&self, p: Point3, r: f32, mut f: F) {
        match self {
            AxonSegIndex::Grid {
                cell_size,
                map,
                segs,
            } => {
                let cs = *cell_size;
                let gx = (p.x / cs).floor() as i64;
                let gy = (p.y / cs).floor() as i64;
                let gz = (p.z / cs).floor() as i64;
                let r_cells = (r / cs).ceil().max(1.0) as i64;
                for dx in -r_cells..=r_cells {
                    for dy in -r_cells..=r_cells {
                        for dz in -r_cells..=r_cells {
                            let key = (((gx + dx + 1048576) & 0x1FFFFF) as u64)
                                | ((((gy + dy + 1048576) & 0x1FFFFF) as u64) << 21)
                                | ((((gz + dz + 1048576) & 0x1FFFFF) as u64) << 42);
                            if let Some(list) = map.get(&key) {
                                for &idx in list {
                                    if !f(idx, segs[idx]) {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            AxonSegIndex::Octree(oct) => {
                let _ = oct.root.for_each_candidate(p, r * r, &oct.segs, &mut f);
            }
        }
    }

    fn collect_candidates_bounded(
        &self,
        p: Point3,
        r: f32,
        limit: usize,
        out: &mut Vec<SegRef>,
        seen: &mut FastHashMap<u64, ()>,
    ) {
        out.clear();
        seen.clear();
        if limit == 0 {
            return;
        }

        // A segment can occupy several neighbouring cells after the contact
        // radius is padded into the index.  Do not materialise every repeated
        // reference only to discard it later at the per-tip check limit.
        // The index position is unique and avoids rebuilding a packed endpoint
        // key for every repeated grid-cell reference.  `seen` is caller-owned
        // so its buckets are reused for every dendrite tip.
        self.for_each_candidate(p, r, |idx, seg| {
            if seen.insert(idx as u64, ()).is_some() {
                return true;
            }
            out.push(seg);
            out.len() < limit
        });
    }
}

#[derive(Clone, Debug)]
struct OctreeSegIndex {
    segs: Vec<SegRef>,
    root: OctreeSegNode,
    max_depth: u8,
    max_leaf: usize,
}

#[derive(Clone, Debug)]
struct OctreeSegNode {
    center: Point3,
    half: f32,
    indices: Vec<usize>,
    children: [Option<Box<OctreeSegNode>>; 8],
}

impl OctreeSegIndex {
    fn build(segs: Vec<SegRef>, target_leaf: f32) -> Self {
        let (center, half) = Self::compute_bounds(&segs);
        let max_depth = OctreeIndex::depth_for_leaf(half, target_leaf);
        let max_leaf = 24usize;
        let indices: Vec<usize> = (0..segs.len()).collect();
        let root = OctreeSegNode::build(center, half, indices, 0, max_depth, max_leaf, &segs);
        Self {
            segs,
            root,
            max_depth,
            max_leaf,
        }
    }

    fn compute_bounds(segs: &[SegRef]) -> (Point3, f32) {
        let mut min = Point3 {
            x: f32::INFINITY,
            y: f32::INFINITY,
            z: f32::INFINITY,
        };
        let mut max = Point3 {
            x: f32::NEG_INFINITY,
            y: f32::NEG_INFINITY,
            z: f32::NEG_INFINITY,
        };
        if segs.is_empty() {
            min = Point3 {
                x: -1.0,
                y: -1.0,
                z: -1.0,
            };
            max = Point3 {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            };
        } else {
            for s in segs {
                min.x = min.x.min(s.min.x);
                min.y = min.y.min(s.min.y);
                min.z = min.z.min(s.min.z);
                max.x = max.x.max(s.max.x);
                max.y = max.y.max(s.max.y);
                max.z = max.z.max(s.max.z);
            }
            min.x = min.x.min(-1.0);
            min.y = min.y.min(-1.0);
            min.z = min.z.min(-1.0);
            max.x = max.x.max(1.0);
            max.y = max.y.max(1.0);
            max.z = max.z.max(1.0);
        }
        let center = Point3 {
            x: 0.5 * (min.x + max.x),
            y: 0.5 * (min.y + max.y),
            z: 0.5 * (min.z + max.z),
        };
        let span_x = (max.x - min.x).max(1e-6);
        let span_y = (max.y - min.y).max(1e-6);
        let span_z = (max.z - min.z).max(1e-6);
        let half = 0.5 * span_x.max(span_y).max(span_z) * 1.01 + 1e-3;
        (center, half)
    }
}

impl OctreeSegNode {
    fn build(
        center: Point3,
        half: f32,
        indices: Vec<usize>,
        depth: u8,
        max_depth: u8,
        max_leaf: usize,
        segs: &[SegRef],
    ) -> Self {
        if indices.len() <= max_leaf || depth >= max_depth {
            return OctreeSegNode {
                center,
                half,
                indices,
                children: std::array::from_fn(|_| None),
            };
        }

        let mut buckets: [Vec<usize>; 8] = std::array::from_fn(|_| Vec::new());
        let mut keep: Vec<usize> = Vec::new();
        let child_half = half * 0.5;

        for idx in indices {
            let seg = &segs[idx];
            let mut oct = 0usize;
            if seg.min.x >= center.x {
                oct |= 1;
            }
            if seg.min.y >= center.y {
                oct |= 2;
            }
            if seg.min.z >= center.z {
                oct |= 4;
            }

            let child_center = Point3 {
                x: center.x
                    + if (oct & 1) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
                y: center.y
                    + if (oct & 2) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
                z: center.z
                    + if (oct & 4) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
            };
            let fits = seg.min.x >= child_center.x - child_half
                && seg.max.x <= child_center.x + child_half
                && seg.min.y >= child_center.y - child_half
                && seg.max.y <= child_center.y + child_half
                && seg.min.z >= child_center.z - child_half
                && seg.max.z <= child_center.z + child_half;

            if fits {
                buckets[oct].push(idx);
            } else {
                keep.push(idx);
            }
        }

        let mut children: [Option<Box<OctreeSegNode>>; 8] = std::array::from_fn(|_| None);
        for (oct, bucket) in buckets.into_iter().enumerate() {
            if bucket.is_empty() {
                continue;
            }
            let child_center = Point3 {
                x: center.x
                    + if (oct & 1) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
                y: center.y
                    + if (oct & 2) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
                z: center.z
                    + if (oct & 4) != 0 {
                        child_half
                    } else {
                        -child_half
                    },
            };
            children[oct] = Some(Box::new(OctreeSegNode::build(
                child_center,
                child_half,
                bucket,
                depth + 1,
                max_depth,
                max_leaf,
                segs,
            )));
        }

        OctreeSegNode {
            center,
            half,
            indices: keep,
            children,
        }
    }

    #[inline(always)]
    fn intersects_sphere(&self, p: Point3, r2: f32) -> bool {
        let dx = (p.x - self.center.x).abs() - self.half;
        let dy = (p.y - self.center.y).abs() - self.half;
        let dz = (p.z - self.center.z).abs() - self.half;
        let dx = if dx > 0.0 { dx } else { 0.0 };
        let dy = if dy > 0.0 { dy } else { 0.0 };
        let dz = if dz > 0.0 { dz } else { 0.0 };
        dx.mul_add(dx, dy.mul_add(dy, dz * dz)) <= r2
    }

    #[inline(always)]
    fn point_aabb_dist2(p: Point3, min: Point3, max: Point3) -> f32 {
        let dx = if p.x < min.x {
            min.x - p.x
        } else if p.x > max.x {
            p.x - max.x
        } else {
            0.0
        };
        let dy = if p.y < min.y {
            min.y - p.y
        } else if p.y > max.y {
            p.y - max.y
        } else {
            0.0
        };
        let dz = if p.z < min.z {
            min.z - p.z
        } else if p.z > max.z {
            p.z - max.z
        } else {
            0.0
        };
        dx.mul_add(dx, dy.mul_add(dy, dz * dz))
    }

    fn for_each_candidate<F: FnMut(usize, SegRef) -> bool>(
        &self,
        p: Point3,
        r2: f32,
        segs: &[SegRef],
        f: &mut F,
    ) -> bool {
        if !self.intersects_sphere(p, r2) {
            return true;
        }
        for &idx in &self.indices {
            let seg = segs[idx];
            if Self::point_aabb_dist2(p, seg.min, seg.max) <= r2 {
                if !f(idx, seg) {
                    return false;
                }
            }
        }
        for child in &self.children {
            if let Some(c) = child {
                if !c.for_each_candidate(p, r2, segs, f) {
                    return false;
                }
            }
        }
        true
    }
}

impl OctreeIndex {
    fn build(entities: Vec<GridEntity>, target_leaf: f32) -> Self {
        let (center, half) = Self::compute_bounds(&entities);
        let max_depth = Self::depth_for_leaf(half, target_leaf);
        let max_leaf = 16usize;
        let indices: Vec<usize> = (0..entities.len()).collect();
        let root = OctreeNode::build(center, half, indices, 0, max_depth, max_leaf, &entities);
        Self {
            entities,
            root,
            max_depth,
            max_leaf,
        }
    }

    #[inline(always)]
    fn energy_at(&self, p: Point3, radius: f32, k: f32) -> f32 {
        let r2 = radius * radius;
        let mut total = 0.0;
        self.root
            .accumulate_energy(p, r2, k, &self.entities, &mut total);
        total
    }

    fn compute_bounds(entities: &[GridEntity]) -> (Point3, f32) {
        let mut min = Point3 {
            x: f32::INFINITY,
            y: f32::INFINITY,
            z: f32::INFINITY,
        };
        let mut max = Point3 {
            x: f32::NEG_INFINITY,
            y: f32::NEG_INFINITY,
            z: f32::NEG_INFINITY,
        };
        if entities.is_empty() {
            min = Point3 {
                x: -1.0,
                y: -1.0,
                z: -1.0,
            };
            max = Point3 {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            };
        } else {
            for e in entities {
                min.x = min.x.min(e.pos.x);
                min.y = min.y.min(e.pos.y);
                min.z = min.z.min(e.pos.z);
                max.x = max.x.max(e.pos.x);
                max.y = max.y.max(e.pos.y);
                max.z = max.z.max(e.pos.z);
            }
            // Ensure the bounds always cover the normalized space used by sampling.
            min.x = min.x.min(-1.0);
            min.y = min.y.min(-1.0);
            min.z = min.z.min(-1.0);
            max.x = max.x.max(1.0);
            max.y = max.y.max(1.0);
            max.z = max.z.max(1.0);
        }
        let center = Point3 {
            x: 0.5 * (min.x + max.x),
            y: 0.5 * (min.y + max.y),
            z: 0.5 * (min.z + max.z),
        };
        let span_x = (max.x - min.x).max(1e-6);
        let span_y = (max.y - min.y).max(1e-6);
        let span_z = (max.z - min.z).max(1e-6);
        let half = 0.5 * span_x.max(span_y).max(span_z) * 1.01 + 1e-3;
        (center, half)
    }

    fn depth_for_leaf(root_half: f32, target_leaf: f32) -> u8 {
        let target = target_leaf.max(0.01);
        if root_half <= target {
            return 1;
        }
        let ratio = (root_half / target).max(1.0);
        let depth = libm::log2f(ratio).ceil() as i32;
        depth.clamp(1, 10) as u8
    }
}

impl OctreeNode {
    fn build(
        center: Point3,
        half: f32,
        indices: Vec<usize>,
        depth: u8,
        max_depth: u8,
        max_leaf: usize,
        entities: &[GridEntity],
    ) -> Self {
        if indices.len() <= max_leaf || depth >= max_depth {
            return OctreeNode {
                center,
                half,
                indices,
                children: std::array::from_fn(|_| None),
            };
        }

        let mut buckets: [Vec<usize>; 8] = std::array::from_fn(|_| Vec::new());
        for idx in indices {
            let p = entities[idx].pos;
            let mut oct = 0usize;
            if p.x >= center.x {
                oct |= 1;
            }
            if p.y >= center.y {
                oct |= 2;
            }
            if p.z >= center.z {
                oct |= 4;
            }
            buckets[oct].push(idx);
        }

        let mut children: [Option<Box<OctreeNode>>; 8] = std::array::from_fn(|_| None);
        let child_half = half * 0.5;
        for (oct, bucket) in buckets.into_iter().enumerate() {
            if bucket.is_empty() {
                continue;
            }
            let ox = if (oct & 1) != 0 {
                child_half
            } else {
                -child_half
            };
            let oy = if (oct & 2) != 0 {
                child_half
            } else {
                -child_half
            };
            let oz = if (oct & 4) != 0 {
                child_half
            } else {
                -child_half
            };
            let child_center = Point3 {
                x: center.x + ox,
                y: center.y + oy,
                z: center.z + oz,
            };
            children[oct] = Some(Box::new(OctreeNode::build(
                child_center,
                child_half,
                bucket,
                depth + 1,
                max_depth,
                max_leaf,
                entities,
            )));
        }

        OctreeNode {
            center,
            half,
            indices: Vec::new(),
            children,
        }
    }

    #[inline(always)]
    fn intersects_sphere(&self, p: Point3, r2: f32) -> bool {
        let dx = (p.x - self.center.x).abs() - self.half;
        let dy = (p.y - self.center.y).abs() - self.half;
        let dz = (p.z - self.center.z).abs() - self.half;
        let dx = if dx > 0.0 { dx } else { 0.0 };
        let dy = if dy > 0.0 { dy } else { 0.0 };
        let dz = if dz > 0.0 { dz } else { 0.0 };
        dx.mul_add(dx, dy.mul_add(dy, dz * dz)) <= r2
    }

    #[inline(always)]
    fn is_leaf(&self) -> bool {
        self.children.iter().all(|c| c.is_none())
    }

    fn accumulate_energy(
        &self,
        p: Point3,
        r2: f32,
        k: f32,
        entities: &[GridEntity],
        total: &mut f32,
    ) {
        if !self.intersects_sphere(p, r2) {
            return;
        }
        if self.is_leaf() {
            for &idx in &self.indices {
                let e = &entities[idx];
                let d2 = p.dist_sq(e.pos);
                if d2 < r2 {
                    *total += e.stimuli / (1.0 + k * d2);
                }
            }
        } else {
            for child in &self.children {
                if let Some(c) = child {
                    c.accumulate_energy(p, r2, k, entities, total);
                }
            }
        }
    }
}

impl SpatialGrid {
    #[inline(always)]
    #[allow(dead_code)]
    pub fn get_key(&self, p: Point3) -> Option<usize> {
        let gx = ((p.x + 1.0) / self.cell_size).floor() as isize;
        let gy = ((p.y + 1.0) / self.cell_size).floor() as isize;
        let gz = ((p.z + 1.0) / self.cell_size).floor() as isize;
        if gx < 0
            || gx >= self.dim as isize
            || gy < 0
            || gy >= self.dim as isize
            || gz < 0
            || gz >= self.dim as isize
        {
            return None;
        }
        Some((gx as usize * self.dim + gy as usize) * self.dim + gz as usize)
    }

    #[inline(always)]
    pub fn get_key_from_indices(&self, gx: isize, gy: isize, gz: isize) -> Option<usize> {
        if gx < 0
            || gx >= self.dim as isize
            || gy < 0
            || gy >= self.dim as isize
            || gz < 0
            || gz >= self.dim as isize
        {
            return None;
        }
        Some((gx as usize * self.dim + gy as usize) * self.dim + gz as usize)
    }

    #[inline(always)]
    pub fn cell_entities(&self, key: usize) -> &[GridEntity] {
        let start = self.cell_starts[key] as usize;
        let end = self.cell_starts[key + 1] as usize;
        &self.entities[start..end]
    }
}

#[derive(Default, Clone, Copy)]
struct MorphoStats {
    dendrite_sprout_attempts: usize,
    dendrite_sprout_successes: usize,
    dendrite_sprout_low_energy: usize,
    dendrite_sprout_too_near: usize,

    axon_sprout_attempts: usize,
    axon_sprout_successes: usize,

    contact_checks: usize,
    contact_candidates: usize,
    contact_incompatible: usize,
    contact_too_far: usize,
    contact_successes: usize,
    contact_rejected_cap: usize,
    contact_rejected_close: usize,
    contact_self_skips: usize,
    contact_existing_skips: usize,
    contact_post_cap_skips: usize,
    contact_probe_checks: usize,
    contact_skipped_low_energy: usize,
    contact_tip_cap_hits: usize,
    contact_tip_energy_sum: f32,
    contact_tip_energy_min: f32,
    contact_tip_energy_max: f32,
    contact_tip_energy_count: usize,
}

/// How often, at most, the planned post-fallback migrations of one kind are
/// logged: once a minute, with how many were planned since the last line.
const MIGRATION_LOG_EVERY_MS: u64 = 60_000;

/// The log of one kind of planned post-fallback migration (sensory or
/// output), summarised. Logged once per migration, the output kind alone
/// wrote about 78,000 lines in 43 minutes on one worker (20 Dec 2026), which
/// rotated the systemd journal within hours and took the logs of an OOM
/// with it. Process-wide: a node's networks share the journal too.
struct MigrationLog {
    kind: &'static str,
    /// What moves: `post` for a sensory migration, `pre` for an output one.
    end: &'static str,
    planned: std::sync::atomic::AtomicU64,
    /// Milliseconds since [`migration_log_epoch`] of the last line, plus
    /// one (0: none yet).
    last_ms: std::sync::atomic::AtomicU64,
}

fn migration_log_epoch() -> std::time::Instant {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

impl MigrationLog {
    const fn new(kind: &'static str, end: &'static str) -> Self {
        Self {
            kind,
            end,
            planned: std::sync::atomic::AtomicU64::new(0),
            last_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Counts one planned migration (synapse `si`, its `end` moved from cell
    /// `from` to `to`); returns the summary line when one is due.
    fn note_at(
        &self,
        now_ms: u64,
        si: usize,
        from: usize,
        to: usize,
        d2: (f32, f32),
    ) -> Option<String> {
        use std::sync::atomic::Ordering;
        self.planned.fetch_add(1, Ordering::Relaxed);
        let stamp = now_ms.saturating_add(1);
        let last = self.last_ms.load(Ordering::Relaxed);
        let due = last == 0 || stamp.saturating_sub(last) >= MIGRATION_LOG_EVERY_MS;
        if !due
            || self
                .last_ms
                .compare_exchange(last, stamp, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return None;
        }
        let planned = self.planned.swap(0, Ordering::Relaxed).max(1);
        Some(format!(
            "[info] post-fallback planned {} migration(s): {} since the last line (at most one line a minute); latest si={} {} {}->{} (d2 {:.6}->{:.6})",
            self.kind, planned, si, self.end, from, to, d2.0, d2.1
        ))
    }

    fn note(&self, si: usize, from: usize, to: usize, d2: (f32, f32)) {
        let now_ms = migration_log_epoch().elapsed().as_millis() as u64;
        if let Some(line) = self.note_at(now_ms, si, from, to, d2) {
            nm_log!("{}", line);
        }
    }
}

static SENSORY_MIGRATION_LOG: MigrationLog = MigrationLog::new("sensory", "post");
static OUTPUT_MIGRATION_LOG: MigrationLog = MigrationLog::new("output", "pre");

#[cfg(test)]
mod migration_log_tests {
    use super::{MIGRATION_LOG_EVERY_MS, MigrationLog};

    /// 20 Dec 2026: one line per planned output migration filled a node's
    /// journal. A burst of them gives one line, then one a minute with the
    /// count since the last.
    #[test]
    fn planned_migrations_log_at_most_one_line_a_minute() {
        let log = MigrationLog::new("output", "pre");
        let first = log
            .note_at(0, 7, 1, 2, (4.0, 1.0))
            .expect("the first is logged");
        assert!(first.contains("output migration(s): 1 since"), "{first}");
        assert!(first.contains("si=7 pre 1->2"), "{first}");
        let burst = (1..=1000u64)
            .filter_map(|ms| log.note_at(ms * 30, 8, 2, 3, (4.0, 1.0)))
            .count();
        assert_eq!(burst, 0, "a burst within the minute logs nothing");
        let summary = log
            .note_at(MIGRATION_LOG_EVERY_MS + 1, 9, 3, 4, (4.0, 1.0))
            .expect("a minute later: one summary");
        assert!(summary.contains(": 1001 since the last line"), "{summary}");
        assert!(summary.contains("si=9 pre 3->4"), "{summary}");
        assert!(
            log.note_at(MIGRATION_LOG_EVERY_MS + 2, 9, 3, 4, (4.0, 1.0))
                .is_none()
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct MorphoEnergyTuning {
    ema: f32,
    dev: f32,
    cap_scale: f32,
    skip_bias: f32,
}

impl MorphoEnergyTuning {
    const INITIAL: Self = Self {
        ema: 0.2,
        dev: 0.05,
        cap_scale: 1.0,
        skip_bias: 1.0,
    };
}

/// A network's [`Morphology::evolve`] state: its evolve-call count, which
/// paces the contact-search tuning updates and their log (every 100th
/// call), and that tuning.
///
/// Each network (each `Runner`) owns one, so one network's growth never
/// adapts another's: GA individuals, the networks of a multi-network node
/// and a UI copy beside a worker each keep their own. It was process-wide
/// before, so a network's growth depended on what else evolved in the
/// process. A process with one network evolves exactly as it did then.
/// Saved in the snapshot's runtime state, so a restored network evolves on
/// as it would have (a durable worker re-imports its network before every
/// step); a network without one (a config, an older snapshot) starts from
/// the initial state.
///
/// It also holds the time since the contacts' maintenance traces last
/// decayed ([`Self::synapse_decay_due`]).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EvolveState {
    calls: u64,
    tuning: MorphoEnergyTuning,
    /// Evolve time (ms) not yet applied to the contacts' maintenance traces.
    stimuli_elapsed_ms: f64,
}

impl Default for EvolveState {
    fn default() -> Self {
        Self {
            calls: 0,
            tuning: MorphoEnergyTuning::INITIAL,
            stimuli_elapsed_ms: 0.0,
        }
    }
}

/// Smallest fraction of `synapse_stimuli_tau_ms` the contact traces decay
/// by at once. A trace is an f32: a decrement below about 6e-8 of its value
/// rounds away, so at a 1 ms evolve interval and tau 6 h (dt/tau 4.6e-8),
/// or at 7.5 ms and tau 2 days, a per-call decay left every trace where it
/// was and no contact was ever eliminated. At 1e-5 the decrement is at
/// least about 80 units in the last place.
pub(crate) const SYNAPSE_DECAY_MIN_TAU_FRACTION: f64 = 1.0e-5;

impl EvolveState {
    /// `Morphology::evolve` calls so far.
    pub fn calls(&self) -> u64 {
        self.calls
    }

    /// Whether this is the state of a network that has never evolved.
    pub fn is_initial(&self) -> bool {
        *self == Self::default()
    }

    /// The state to write to a snapshot: a non-finite tuning (JSON has no
    /// NaN, and would write `null`, which no snapshot load accepts) goes
    /// back to the initial one.
    pub fn for_snapshot(self) -> Self {
        let t = self.tuning;
        let elapsed = if self.stimuli_elapsed_ms.is_finite() && self.stimuli_elapsed_ms >= 0.0 {
            self.stimuli_elapsed_ms
        } else {
            0.0
        };
        if [t.ema, t.dev, t.cap_scale, t.skip_bias]
            .iter()
            .all(|v| v.is_finite())
        {
            Self {
                stimuli_elapsed_ms: elapsed,
                ..self
            }
        } else {
            Self {
                calls: self.calls,
                tuning: MorphoEnergyTuning::INITIAL,
                stimuli_elapsed_ms: elapsed,
            }
        }
    }

    /// Adds an evolve call's `dt_ms` to the time since the contact traces
    /// last decayed, and returns that time (resetting it) once it reaches
    /// [`SYNAPSE_DECAY_MIN_TAU_FRACTION`] of `tau_ms`; `None` until then,
    /// and always for a non-positive or non-finite `tau_ms` (no decay).
    pub(crate) fn synapse_decay_due(&mut self, dt_ms: f32, tau_ms: f32) -> Option<f64> {
        if !(tau_ms.is_finite() && tau_ms > 0.0) {
            return None;
        }
        if dt_ms.is_finite() && dt_ms > 0.0 {
            self.stimuli_elapsed_ms += f64::from(dt_ms);
        }
        if !(self.stimuli_elapsed_ms.is_finite() && self.stimuli_elapsed_ms >= 0.0) {
            self.stimuli_elapsed_ms = 0.0;
            return None;
        }
        if self.stimuli_elapsed_ms >= SYNAPSE_DECAY_MIN_TAU_FRACTION * f64::from(tau_ms) {
            Some(std::mem::take(&mut self.stimuli_elapsed_ms))
        } else {
            None
        }
    }

    /// Test-only: the initial tuning, `calls` calls in.
    #[cfg(test)]
    pub(crate) fn after_calls(calls: u64) -> Self {
        Self {
            calls,
            ..Self::default()
        }
    }

    /// Test-only: a state at call 0 with the given tuning.
    #[cfg(test)]
    pub(crate) fn with_tuning(ema: f32, dev: f32, cap_scale: f32, skip_bias: f32) -> Self {
        Self {
            calls: 0,
            tuning: MorphoEnergyTuning {
                ema,
                dev,
                cap_scale,
                skip_bias,
            },
            stimuli_elapsed_ms: 0.0,
        }
    }

    /// Test-only: whether the tuning has moved from its initial value.
    #[cfg(test)]
    pub(crate) fn tuning_adapted(&self) -> bool {
        self.tuning != MorphoEnergyTuning::INITIAL
    }
}

/// Test-only: run `f`. Each runner now has its own evolve state
/// ([`EvolveState`]), so a bit-exact comparison of growing networks no
/// longer needs a private scope; kept for the tests that use it.
#[cfg(test)]
pub(crate) fn with_private_evolve_state<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[derive(Clone, Copy, Debug)]
struct DendriteLayout {
    apical_trunks: usize,
    basal_trunks: usize,
}

impl DendriteLayout {
    #[inline]
    fn total_trunks(&self) -> usize {
        self.apical_trunks + self.basal_trunks
    }

    #[inline]
    fn trunk_type(&self, idx: usize) -> DendriteType {
        if idx < self.apical_trunks {
            DendriteType::Apical
        } else if idx < self.total_trunks() {
            DendriteType::Basal
        } else {
            DendriteType::Generic
        }
    }
}

#[inline]
fn is_apical_basal_cell_type(type_name: Option<&str>) -> bool {
    let Some(name) = type_name else {
        return false;
    };
    let n = name.to_ascii_lowercase();
    n.contains("pyramidal")
        || n.contains("corticothalamic")
        || n.contains("purkinje")
        || n.contains("projection_pn")
}

#[inline]
fn dendrite_layout_for_type(type_name: Option<&str>) -> DendriteLayout {
    if is_apical_basal_cell_type(type_name) {
        DendriteLayout {
            apical_trunks: 1,
            basal_trunks: 2,
        }
    } else {
        DendriteLayout {
            apical_trunks: 0,
            basal_trunks: 2,
        }
    }
}

#[inline]
/// Growth propensity of a cell type: its synaptic gain relative to the
/// network's base gain. `synaptic_gain` is the weight scale - designed
/// circuits use 100-500 so their weights read in mV/ms - and used raw it made
/// every designed neuron sprout and extend ~100x too often: growth ran away
/// (cost per step rising without bound) and swamped the circuit. Relative to
/// the base, a type with stronger synapses still grows faster; networks with
/// base gain 1 (connectome imports) are unchanged.
fn growth_gain_factor(config: &crate::config::NetworkConfig, type_gain: f64) -> f32 {
    let base = config.aarnn_bio.synaptic_gain.abs().max(1.0e-6);
    (type_gain / base) as f32
}

#[cfg(test)]
mod growth_gain_tests {
    use super::growth_gain_factor;

    #[test]
    fn growth_propensity_is_relative_to_the_network_gain() {
        let mut cfg = crate::config::NetworkConfig::default();
        cfg.aarnn_bio.synaptic_gain = 100.0;
        assert!(
            (growth_gain_factor(&cfg, 100.0) - 1.0).abs() < 1e-6,
            "designed circuit: nominal growth"
        );
        assert!(
            (growth_gain_factor(&cfg, 500.0) - 5.0).abs() < 1e-6,
            "stronger type grows faster"
        );
        cfg.aarnn_bio.synaptic_gain = 1.0;
        assert!(
            (growth_gain_factor(&cfg, 14.0) - 14.0).abs() < 1e-6,
            "base-1 networks unchanged"
        );
    }
}

fn trunk_scale_for(dend_type: DendriteType, config: &crate::config::NetworkConfig) -> f32 {
    match dend_type {
        DendriteType::Apical => config.aarnn_apical_trunk_scale.max(0.05),
        DendriteType::Basal => config.aarnn_basal_trunk_scale.max(0.05),
        DendriteType::Generic => 1.0,
    }
}

#[inline]
fn morphology_io_layers(
    config: &crate::config::NetworkConfig,
    is_aarnn: bool,
    num_hidden_layers: usize,
) -> (usize, usize) {
    if num_hidden_layers == 0 {
        return (0, 0);
    }

    let (default_in, default_out) = if is_aarnn {
        match crate::config::infer_biomimicry_profile(config) {
            crate::config::AarnnBiomimicryProfile::Human => (
                if num_hidden_layers > 1 { 1 } else { 0 },
                if num_hidden_layers > 2 {
                    2
                } else {
                    num_hidden_layers.saturating_sub(1)
                },
            ),
            crate::config::AarnnBiomimicryProfile::Celegans
            | crate::config::AarnnBiomimicryProfile::Drosophila
            | crate::config::AarnnBiomimicryProfile::Hexapod
            | crate::config::AarnnBiomimicryProfile::ZebraFish => {
                (0, num_hidden_layers.saturating_sub(1))
            }
        }
    } else {
        (0, num_hidden_layers.saturating_sub(1))
    };

    let mut in_l = config
        .sensory_target_layer
        .unwrap_or(default_in)
        .min(num_hidden_layers - 1);

    let mut out_l = config
        .output_source_layer
        .unwrap_or(default_out)
        .min(num_hidden_layers - 1);

    if is_aarnn && out_l < in_l {
        out_l = in_l;
    }

    in_l = in_l.min(num_hidden_layers - 1);
    out_l = out_l.min(num_hidden_layers - 1);

    (in_l, out_l)
}

#[inline]
fn morphology_output_connectivity_floor(
    config: &crate::config::NetworkConfig,
    hidden_out_count: usize,
) -> usize {
    if hidden_out_count == 0 {
        return 1;
    }
    let suggested = match crate::config::infer_biomimicry_profile(config) {
        crate::config::AarnnBiomimicryProfile::Human => 1usize,
        crate::config::AarnnBiomimicryProfile::Celegans
        | crate::config::AarnnBiomimicryProfile::Drosophila
        | crate::config::AarnnBiomimicryProfile::Hexapod
        | crate::config::AarnnBiomimicryProfile::ZebraFish => (hidden_out_count / 12).clamp(8, 32),
    };
    suggested.min(hidden_out_count.max(1))
}

impl Morphology {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_hidden_neuron(
        &mut self,
        l: usize,
        j: usize,
        pos: Point3,
        synapse_offset: f32,
        start_empty: bool,
        region_name: Option<String>,
        type_name: Option<String>,
    ) {
        if l >= self.somas.len() {
            self.somas.resize_with(l + 1, Vec::new);
            self.axons.resize_with(l + 1, Vec::new);
            self.dendrites.resize_with(l + 1, Vec::new);
        }

        let seed = ((l as u64) << 32) ^ (j as u64) ^ 0x01020304;
        let dend_layout = dendrite_layout_for_type(type_name.as_deref());
        let mut organelles = Vec::new();
        organelles.push(Organelle {
            kind: OrganelleKind::Nucleus,
            pos,
            activity: 1.0,
        });

        // Somas are added to layer l
        self.somas[l].push(Soma {
            id: j,
            layer: l,
            pos,
            stimuli: 0.1,
            atp: 1.0,
            organelles,
            prev_err: Point3::default(),
            integral_err: Point3::default(),
            region_name,
            type_name,
            topology: Default::default(),
            neurite_root: None,
            initiation_site: None,
        });

        // Add Axon with an initial small trunk unless starting empty
        let mut axon_segments = Vec::new();
        if !start_empty {
            let (jx, jy) = (
                ((seed.wrapping_mul(6364136223846793005).rotate_left(13)) & 0xffff) as f32
                    / 32768.0
                    - 0.5,
                ((seed.wrapping_mul(1442695040888963407).rotate_left(7)) & 0xffff) as f32 / 32768.0
                    - 0.5,
            );
            let nz = ((seed >> 17) & 0xffff) as f32 / 32768.0 - 0.5;
            let mag = (synapse_offset * 0.8).max(0.004);
            let to = Point3 {
                x: (pos.x + jx * mag).clamp(-1.0, 1.0),
                y: (pos.y + jy * mag).clamp(-1.0, 1.0),
                z: (pos.z + nz * mag).clamp(-1.0, 1.0),
            };
            axon_segments.push(AxonSeg {
                from: pos,
                to,
                length: mag,
                stimuli: 1.0,
                parent_idx: None,
                syn_index: None,
                is_trunk: true,
                myelin: 0.0,
            });
        }

        self.axons[l].push(Axon {
            neuron_layer: l,
            neuron_id: j,
            segments: axon_segments,
            stimuli: if start_empty { 0.0 } else { 1.0 },
            atp: 1.0,
            organelles: Vec::new(),
        });

        // Add Dendrite with initial trunks unless starting empty
        let mut dendrite_branches = Vec::new();
        if !start_empty {
            let total_trunks = dend_layout.total_trunks().max(1);
            for trunk_i in 0..total_trunks {
                let dend_type = dend_layout.trunk_type(trunk_i);
                let d_seed = (j as u64) ^ (0xD1D2D3D4 + trunk_i as u64);
                let (jx, jy) = (
                    ((d_seed.wrapping_mul(4101842887655102017).rotate_left(11)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                    ((d_seed.wrapping_mul(2685821657736338717).rotate_left(5)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                );
                let nz = ((d_seed >> 9) & 0xffff) as f32 / 32768.0 - 0.5;
                let dir = match dend_type {
                    DendriteType::Apical => Point3 {
                        x: 0.85 + 0.15 * jx,
                        y: 0.6 * jy,
                        z: 0.6 * nz,
                    }
                    .normalize(),
                    DendriteType::Basal => Point3 {
                        x: -0.2 + 0.5 * jx,
                        y: jy,
                        z: nz,
                    }
                    .normalize(),
                    DendriteType::Generic => Point3 {
                        x: jx,
                        y: jy,
                        z: nz,
                    }
                    .normalize(),
                };
                let scale = match dend_type {
                    DendriteType::Apical => 1.35,
                    DendriteType::Basal => 0.75,
                    DendriteType::Generic => 1.0,
                };
                let mag_d = (synapse_offset * 0.6 * scale).max(0.0035);
                let from = Point3 {
                    x: (pos.x + dir.x * mag_d).clamp(-1.0, 1.0),
                    y: (pos.y + dir.y * mag_d).clamp(-1.0, 1.0),
                    z: (pos.z + dir.z * mag_d).clamp(-1.0, 1.0),
                };
                dendrite_branches.push(DendSeg {
                    from,
                    to: pos,
                    length: mag_d,
                    dendrite_type: dend_type,
                    trunk_len_from_soma: mag_d,
                    stimuli: 1.0,
                    parent_idx: None,
                    syn_index: None,
                    is_trunk: true,
                });
            }
        }

        self.dendrites[l].push(Dendrite {
            neuron_layer: l,
            neuron_id: j,
            tree: DendriticTree {
                branches: dendrite_branches,
            },
            stimuli: if start_empty { 0.0 } else { 1.0 },
            atp: 1.0,
            organelles: Vec::new(),
        });
        // A grown cell takes its type's topology (a fly grows unipolar cells).
        let centre = self.layer_soma_centroid(l);
        let idx = self.somas[l].len() - 1;
        self.apply_neuron_topology(l, idx, centre, synapse_offset);
    }

    fn layer_soma_centroid(&self, l: usize) -> Point3 {
        let Some(v) = self.somas.get(l).filter(|v| !v.is_empty()) else {
            return Point3::default();
        };
        let n = v.len() as f32;
        let mut c = Point3::default();
        for s in v {
            c = c.add(s.pos);
        }
        c.mul(1.0 / n)
    }

    /// Give every hidden cell its type's topology (after a rebuild).
    pub fn apply_neuron_topologies(&mut self, synapse_offset: f32) {
        for l in 0..self.somas.len() {
            let centre = self.layer_soma_centroid(l);
            for j in 0..self.somas[l].len() {
                self.apply_neuron_topology(l, j, centre, synapse_offset);
            }
        }
    }

    /// Shape cell (l, j) by its topology class. Multipolar cells keep their
    /// neurites on the soma. A unipolar (or pseudo-unipolar) cell gets a
    /// primary neurite from the soma towards the neuropil (the layer's
    /// centroid): its dendrite and axon roots move to the neurite's
    /// junction, so the signal path dendrite -> junction -> axon no longer
    /// passes the soma, and the spike initiation site sits on the neurite.
    /// A bipolar cell's dendrites gather at the pole opposite its axon.
    pub fn apply_neuron_topology(
        &mut self,
        l: usize,
        j: usize,
        centre: Point3,
        synapse_offset: f32,
    ) {
        use crate::config::NeuronTopology as T;
        let Some(soma) = self.somas.get(l).and_then(|v| v.get(j)) else {
            return;
        };
        if soma.neurite_root.is_some() {
            return; // already shaped
        }
        let class = self.topology_policy.class_for(soma.type_name.as_deref());
        let pos = soma.pos;
        let near = |a: Point3, b: Point3| a.dist(b) < 1.0e-5;
        let hillock = self
            .axons
            .get(l)
            .and_then(|v| v.get(j))
            .and_then(|ax| ax.segments.iter().find(|s| s.parent_idx.is_none()))
            .map(|s| s.to);
        let root = match class {
            T::Unipolar | T::PseudoUnipolar => {
                let mut dir = centre.sub(pos);
                if dir.mag() < 1.0e-6 {
                    dir = Point3 {
                        x: 0.0,
                        y: 0.0,
                        z: 1.0,
                    };
                }
                let fibre = (synapse_offset * 1.5).max(0.01);
                let d = dir.normalize();
                Some(Point3 {
                    x: (pos.x + d.x * fibre).clamp(-1.0, 1.0),
                    y: (pos.y + d.y * fibre).clamp(-1.0, 1.0),
                    z: (pos.z + d.z * fibre).clamp(-1.0, 1.0),
                })
            }
            T::Bipolar => hillock.map(|h| {
                let away = pos.sub(h);
                let d = if away.mag() < 1.0e-6 {
                    Point3 {
                        x: 0.0,
                        y: 0.0,
                        z: -1.0,
                    }
                } else {
                    away.normalize()
                };
                let e = (synapse_offset * 0.3).max(0.002);
                Point3 {
                    x: (pos.x + d.x * e).clamp(-1.0, 1.0),
                    y: (pos.y + d.y * e).clamp(-1.0, 1.0),
                    z: (pos.z + d.z * e).clamp(-1.0, 1.0),
                }
            }),
            _ => None,
        };
        let move_axon = matches!(class, T::Unipolar | T::PseudoUnipolar);
        if let Some(r) = root {
            if move_axon {
                if let Some(ax) = self.axons.get_mut(l).and_then(|v| v.get_mut(j)) {
                    for seg in ax.segments.iter_mut().filter(|s| s.parent_idx.is_none()) {
                        if near(seg.from, pos) {
                            seg.from = r;
                            seg.length = seg.from.dist(seg.to);
                        }
                    }
                }
            }
            if let Some(den) = self.dendrites.get_mut(l).and_then(|v| v.get_mut(j)) {
                for seg in den
                    .tree
                    .branches
                    .iter_mut()
                    .filter(|s| s.parent_idx.is_none())
                {
                    if near(seg.to, pos) {
                        seg.to = r;
                        seg.length = seg.from.dist(seg.to);
                    }
                }
            }
        }
        let site = match class {
            T::Anaxonal => None,
            T::Unipolar | T::PseudoUnipolar => root,
            _ => hillock.or(Some(pos)),
        };
        if let Some(soma) = self.somas.get_mut(l).and_then(|v| v.get_mut(j)) {
            soma.topology = class;
            soma.neurite_root = root;
            soma.initiation_site = site;
        }
    }

    /// Extend peripheral anatomy without reconstructing existing arbors.
    /// Only newly admitted I/O matrix entries are reconstructed. Old paths,
    /// contact state, soma positions and membrane state remain authoritative.
    pub fn resize_io(
        &mut self,
        topo_layers: &Vec<Vec<crate::topology::Node3D>>,
        sensory_nodes: &Vec<crate::topology::Node3D>,
        output_nodes: &Vec<crate::topology::Node3D>,
        w_in: crate::aarnn::sparse::RowsRef<'_>,
        w_out: crate::aarnn::sparse::RowsRef<'_>,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
    ) {
        let old_sensory = self.sensory_somas.len();
        let old_output = self.output_somas.len();
        let sensory = config.num_sensory_neurons;
        let output = config.num_output_neurons;
        if sensory < old_sensory || output < old_output {
            // Remove only contacts owned by deleted peripheral cells. Keep
            // the surviving physical branches; losing a contact is not an
            // instruction to regenerate its neurite or another neuron's tree.
            let mut remap = vec![None; self.synapses.len()];
            let mut old = 0;
            let mut next = 0;
            self.synapses.retain(|s| {
                let keep = match s.kind {
                    SynKind::In => s.pre_id() < sensory,
                    SynKind::Out => s.post_id() < output,
                    _ => true,
                };
                if keep {
                    remap[old] = Some(next);
                    next += 1;
                }
                old += 1;
                keep
            });
            for axon in self
                .axons
                .iter_mut()
                .flatten()
                .chain(self.sensory_axons.iter_mut())
                .chain(self.output_axons.iter_mut())
            {
                for segment in &mut axon.segments {
                    segment.syn_index = segment
                        .syn_index
                        .and_then(|i| remap.get(i).copied().flatten());
                }
            }
            for dendrite in self
                .dendrites
                .iter_mut()
                .flatten()
                .chain(self.sensory_dendrites.iter_mut())
                .chain(self.output_dendrites.iter_mut())
            {
                for segment in &mut dendrite.tree.branches {
                    segment.syn_index = segment
                        .syn_index
                        .and_then(|i| remap.get(i).copied().flatten());
                }
            }
        }
        self.sensory_somas.truncate(sensory);
        self.sensory_axons.truncate(sensory);
        self.sensory_dendrites.truncate(sensory);
        self.output_somas.truncate(output);
        self.output_axons.truncate(output);
        self.output_dendrites.truncate(output);
        if sensory <= old_sensory && output <= old_output {
            return;
        }

        // Existing matrix weights are not a substitute for the grown anatomy.
        // Excluding them avoids both the destructive star reconstruction and
        // its whole-connectome pairwise relaxation cost on an I/O resize.
        let new_in = w_in.filtered(|_, pre| pre >= old_sensory);
        let new_out = w_out.filtered(|post, _| post >= old_output);
        let mut fresh = Self::from_weights_rows(
            topo_layers,
            sensory_nodes,
            output_nodes,
            new_in.rows(),
            &Vec::new(),
            &Vec::new(),
            &[],
            new_out.rows(),
            config,
            is_aarnn,
        );
        let synapse_base = self.synapses.len();
        for (layer, axons) in fresh.axons.iter_mut().enumerate() {
            for (neuron, axon) in axons.iter_mut().enumerate() {
                if !axon.segments.iter().any(|s| s.syn_index.is_some()) {
                    continue;
                }
                let target = &mut self.axons[layer][neuron].segments;
                let base = target.len();
                for mut segment in axon.segments.drain(..) {
                    segment.parent_idx = segment.parent_idx.map(|i| i + base);
                    if let Some(si) = segment.syn_index {
                        let moved = fresh.synapses[si].axon_seg_idx().map(|i| i + base);
                        fresh.synapses[si].set_axon_seg_idx(moved);
                        segment.syn_index = Some(si + synapse_base);
                    }
                    target.push(segment);
                }
            }
        }
        for (layer, dendrites) in fresh.dendrites.iter_mut().enumerate() {
            for (neuron, dendrite) in dendrites.iter_mut().enumerate() {
                if !dendrite.tree.branches.iter().any(|s| s.syn_index.is_some()) {
                    continue;
                }
                let target = &mut self.dendrites[layer][neuron].tree.branches;
                let base = target.len();
                for mut segment in dendrite.tree.branches.drain(..) {
                    segment.parent_idx = segment.parent_idx.map(|i| i + base);
                    if let Some(si) = segment.syn_index {
                        let moved = fresh.synapses[si].dend_seg_idx().map(|i| i + base);
                        fresh.synapses[si].set_dend_seg_idx(moved);
                        segment.syn_index = Some(si + synapse_base);
                    }
                    target.push(segment);
                }
            }
        }
        for axon in fresh
            .sensory_axons
            .iter_mut()
            .chain(fresh.output_axons.iter_mut())
        {
            for segment in &mut axon.segments {
                segment.syn_index = segment.syn_index.map(|i| i + synapse_base);
            }
        }
        for dendrite in fresh
            .sensory_dendrites
            .iter_mut()
            .chain(fresh.output_dendrites.iter_mut())
        {
            for segment in &mut dendrite.tree.branches {
                segment.syn_index = segment.syn_index.map(|i| i + synapse_base);
            }
        }
        self.sensory_somas
            .extend(fresh.sensory_somas.into_iter().skip(old_sensory));
        self.sensory_axons
            .extend(fresh.sensory_axons.into_iter().skip(old_sensory));
        self.sensory_dendrites
            .extend(fresh.sensory_dendrites.into_iter().skip(old_sensory));
        self.output_somas
            .extend(fresh.output_somas.into_iter().skip(old_output));
        self.output_axons
            .extend(fresh.output_axons.into_iter().skip(old_output));
        self.output_dendrites
            .extend(fresh.output_dendrites.into_iter().skip(old_output));
        self.synapses.extend(fresh.synapses);
    }

    /// Build a morphology snapshot from topology and weight matrices.
    /// - `topo_layers`: hidden layer node positions.
    /// - `num_sensory_neurons`: sensory count; `num_output_neurons`: output count.
    /// - `w_in`: (H0 x S)
    /// - `w_hh_fwd[l]`: (H(l+1) x H(l)) ; `w_hh_bwd[l]`: (H(l) x H(l+1))
    /// - `w_hh_rec[l]`: (H(l) x H(l)) recurrent connections
    /// - `w_out`: (O x H_last)
    pub fn from_weights(
        topo_layers: &Vec<Vec<crate::topology::Node3D>>,
        sensory_nodes: &Vec<crate::topology::Node3D>,
        output_nodes: &Vec<crate::topology::Node3D>,
        w_in: &ndarray::Array2<f64>,
        w_hh_fwd: &Vec<ndarray::Array2<f64>>,
        w_hh_bwd: &Vec<ndarray::Array2<f64>>,
        w_hh_rec: &Vec<ndarray::Array2<f64>>,
        w_out: &ndarray::Array2<f64>,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
    ) -> Self {
        let rec: Vec<crate::aarnn::sparse::RowsRef<'_>> = w_hh_rec
            .iter()
            .map(crate::aarnn::sparse::RowsRef::Dense)
            .collect();
        Self::from_weights_rows(
            topo_layers,
            sensory_nodes,
            output_nodes,
            crate::aarnn::sparse::RowsRef::Dense(w_in),
            w_hh_fwd,
            w_hh_bwd,
            &rec,
            crate::aarnn::sparse::RowsRef::Dense(w_out),
            config,
            is_aarnn,
        )
    }

    /// [`Self::from_weights`] with the recurrent matrices in either storage
    /// (row-sparse layers of a connectome); the same morphology.
    #[allow(clippy::too_many_arguments)]
    pub fn from_weights_rows(
        topo_layers: &Vec<Vec<crate::topology::Node3D>>,
        sensory_nodes: &Vec<crate::topology::Node3D>,
        output_nodes: &Vec<crate::topology::Node3D>,
        w_in: crate::aarnn::sparse::RowsRef<'_>,
        w_hh_fwd: &Vec<ndarray::Array2<f64>>,
        w_hh_bwd: &Vec<ndarray::Array2<f64>>,
        w_hh_rec: &[crate::aarnn::sparse::RowsRef<'_>],
        w_out: crate::aarnn::sparse::RowsRef<'_>,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
    ) -> Self {
        let mut m = Morphology::new();
        let num_sensory_neurons = config.num_sensory_neurons;
        let num_output_neurons = config.num_output_neurons;
        let synapse_offset = config.synapse_offset;
        let max_tries = config.max_reroute_tries.max(1);
        let enforce_uniqueness = config.enforce_unique_geometry;
        let relax_iters = config.relax_iters;
        let relax_step = config.relax_step;
        let use_mid_bends = config.use_mid_bends;
        let eps = config.seg_eps.max(1e-4);
        // ------------------------------------------------------------------
        // Global uniqueness registry for sites (quantized grid)
        // Define before any calls to ensure uniqueness helpers are in scope.
        let mut used_sites: HashSet<(i32, i32, i32)> = HashSet::new();
        let quant = |p: &Point3| -> (i32, i32, i32) {
            // quantize to 1e-3 grid
            let q = 1000.0f32;
            (
                (p.x * q).round() as i32,
                (p.y * q).round() as i32,
                (p.z * q).round() as i32,
            )
        };
        // Small deterministic jitter generator in [-1,1]
        let jitter2 = |seed: u64| -> (f32, f32) {
            // simple hash → two floats
            let mut x = seed.wrapping_mul(0x9E3779B185EBCA87);
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51afd7ed558ccd);
            let a = ((x as u128).wrapping_mul(48271) % 10_000) as f32 / 5000.0 - 1.0;
            let b = ((x as u128).wrapping_mul(69621) % 10_000) as f32 / 5000.0 - 1.0;
            (a.max(-1.0).min(1.0), b.max(-1.0).min(1.0))
        };
        // Ensure uniqueness of a point by jittering slightly if needed
        let mut ensure_unique_point = |p: Point3, seed: u64| -> Point3 {
            let base_key = quant(&p);
            if !used_sites.contains(&base_key) {
                used_sites.insert(base_key);
                return p;
            }
            // jitter attempts
            let tries = 8;
            for i in 1..=tries {
                let (jx, jy) = jitter2(seed.wrapping_add(i as u64));
                let mag = (synapse_offset * 0.35) * (i as f32 / tries as f32);
                let nx = (p.x + jx * mag).clamp(-1.0, 1.0);
                let ny = (p.y + jy * mag).clamp(-1.0, 1.0);
                let nz = (p.z + (jx * jy) * mag * 0.5).clamp(-1.0, 1.0);
                let cand = Point3 {
                    x: nx,
                    y: ny,
                    z: nz,
                };
                let key = quant(&cand);
                if !used_sites.contains(&key) {
                    used_sites.insert(key);
                    return cand;
                }
            }
            p
        };
        // Somas from topology
        m.somas = topo_layers
            .iter()
            .enumerate()
            .map(|(l, nodes)| {
                nodes
                    .iter()
                    .enumerate()
                    .map(|(j, n)| {
                        let p = Point3 {
                            x: n.x,
                            y: n.y,
                            z: n.z,
                        };
                        let seed = ((l as u64) << 32) ^ (j as u64) ^ 0x01020304;
                        let mut organelles = Vec::new();
                        // Nucleus at center
                        organelles.push(Organelle {
                            kind: OrganelleKind::Nucleus,
                            pos: p,
                            activity: 1.0,
                        });
                        // A few mitochondria nearby
                        for k in 0..3 {
                            let (jx, jy) = jitter2(seed.wrapping_add(k as u64));
                            organelles.push(Organelle {
                                kind: OrganelleKind::Mitochondria,
                                pos: Point3 {
                                    x: p.x + jx * 0.02,
                                    y: p.y + jy * 0.02,
                                    z: p.z + (jx * jy) * 0.01,
                                },
                                activity: 0.8,
                            });
                        }
                        // Golgi and ER
                        let (jx, jy) = jitter2(seed.wrapping_add(100));
                        organelles.push(Organelle {
                            kind: OrganelleKind::GolgiApparatus,
                            pos: Point3 {
                                x: p.x + jx * 0.015,
                                y: p.y + jy * 0.015,
                                z: p.z,
                            },
                            activity: 0.7,
                        });
                        let (jx, jy) = jitter2(seed.wrapping_add(200));
                        organelles.push(Organelle {
                            kind: OrganelleKind::EndoplasmicReticulum,
                            pos: Point3 {
                                x: p.x + jx * 0.01,
                                y: p.y + jy * 0.01,
                                z: p.z,
                            },
                            activity: 0.6,
                        });
                        Soma {
                            id: j,
                            layer: l,
                            pos: p,
                            stimuli: 0.1,
                            atp: 1.0,
                            organelles,
                            prev_err: Point3::default(),
                            integral_err: Point3::default(),
                            region_name: n.region_name.clone(),
                            type_name: n.type_name.clone(),
                            topology: Default::default(),
                            neurite_root: None,
                            initiation_site: None,
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        m.update_skull_membrane(config, 1.0);
        // Axons/dendrites with minimal non-zero distinct endpoints from soma to avoid coincident geometry.
        // AARNN neurons may begin with empty arbors, but any connection already
        // present in the authoritative matrices is seeded below.  This keeps
        // procedural growth available for new edges without allowing an
        // existing synthetic edge to disappear from anatomical mode.
        if is_aarnn {
            m.axons = topo_layers
                .iter()
                .enumerate()
                .map(|(l, nodes)| {
                    nodes
                        .iter()
                        .enumerate()
                        .map(|(j, _n)| Axon {
                            neuron_layer: l,
                            neuron_id: j,
                            segments: Vec::new(),
                            stimuli: 0.0,
                            atp: 1.0,
                            organelles: Vec::new(),
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            m.dendrites = topo_layers
                .iter()
                .enumerate()
                .map(|(l, nodes)| {
                    nodes
                        .iter()
                        .enumerate()
                        .map(|(j, _n)| Dendrite {
                            neuron_layer: l,
                            neuron_id: j,
                            tree: DendriticTree {
                                branches: Vec::new(),
                            },
                            stimuli: 0.0,
                            atp: 1.0,
                            organelles: Vec::new(),
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
        } else {
            m.axons = topo_layers
                .iter()
                .enumerate()
                .map(|(l, nodes)| {
                    nodes
                        .iter()
                        .enumerate()
                        .map(|(j, n)| {
                            let p = Point3 {
                                x: n.x,
                                y: n.y,
                                z: n.z,
                            };
                            // Seed a tiny direction using hash(l,j)
                            let seed = ((l as u64) << 32) ^ (j as u64) ^ 0xA1A2A3A4;
                            let (jx, jy) = (
                                ((seed.wrapping_mul(6364136223846793005).rotate_left(13)) & 0xffff)
                                    as f32
                                    / 32768.0
                                    - 0.5,
                                ((seed.wrapping_mul(1442695040888963407).rotate_left(7)) & 0xffff)
                                    as f32
                                    / 32768.0
                                    - 0.5,
                            );
                            let nz = ((seed >> 17) & 0xffff) as f32 / 32768.0 - 0.5;
                            let mag = (synapse_offset * 0.8).max(0.004);
                            let mut to = Point3 {
                                x: (p.x + jx * mag).clamp(-1.0, 1.0),
                                y: (p.y + jy * mag).clamp(-1.0, 1.0),
                                z: (p.z + nz * mag).clamp(-1.0, 1.0),
                            };
                            // ensure uniqueness w.r.t. global used_sites
                            to = ensure_unique_point(to, seed);
                            Axon {
                                neuron_layer: l,
                                neuron_id: j,
                                segments: vec![AxonSeg {
                                    from: p,
                                    to,
                                    length: mag,
                                    stimuli: 1.0,
                                    parent_idx: None,
                                    syn_index: None,
                                    is_trunk: true,
                                    myelin: 0.0,
                                }],
                                stimuli: 1.0,
                                atp: 1.0,
                                organelles: Vec::new(),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            m.dendrites = topo_layers
                .iter()
                .enumerate()
                .map(|(l, nodes)| {
                    nodes
                        .iter()
                        .enumerate()
                        .map(|(j, n)| {
                            let p = Point3 {
                                x: n.x,
                                y: n.y,
                                z: n.z,
                            };
                            let layout = dendrite_layout_for_type(n.type_name.as_deref());
                            let mut branches = Vec::new();
                            let total_trunks = layout.total_trunks().max(1);
                            for trunk_i in 0..total_trunks {
                                let dend_type = layout.trunk_type(trunk_i);
                                let seed = ((l as u64) << 32)
                                    ^ (j as u64)
                                    ^ (0xB1B2B3B4u64 + trunk_i as u64);
                                let (jx, jy) = (
                                    ((seed.wrapping_mul(4101842887655102017).rotate_left(11))
                                        & 0xffff) as f32
                                        / 32768.0
                                        - 0.5,
                                    ((seed.wrapping_mul(2685821657736338717).rotate_left(5))
                                        & 0xffff) as f32
                                        / 32768.0
                                        - 0.5,
                                );
                                let nz = ((seed >> 9) & 0xffff) as f32 / 32768.0 - 0.5;
                                let dir = match dend_type {
                                    DendriteType::Apical => Point3 {
                                        x: 0.85 + 0.15 * jx,
                                        y: 0.6 * jy,
                                        z: 0.6 * nz,
                                    }
                                    .normalize(),
                                    DendriteType::Basal => Point3 {
                                        x: -0.2 + 0.5 * jx,
                                        y: jy,
                                        z: nz,
                                    }
                                    .normalize(),
                                    DendriteType::Generic => Point3 {
                                        x: jx,
                                        y: jy,
                                        z: nz,
                                    }
                                    .normalize(),
                                };
                                let mag =
                                    (synapse_offset * 0.6 * trunk_scale_for(dend_type, config))
                                        .max(0.0035);
                                let mut q = Point3 {
                                    x: (p.x + dir.x * mag).clamp(-1.0, 1.0),
                                    y: (p.y + dir.y * mag).clamp(-1.0, 1.0),
                                    z: (p.z + dir.z * mag).clamp(-1.0, 1.0),
                                };
                                q = ensure_unique_point(q, seed);
                                branches.push(DendSeg {
                                    from: q,
                                    to: p,
                                    length: mag,
                                    dendrite_type: dend_type,
                                    trunk_len_from_soma: mag,
                                    stimuli: 1.0,
                                    parent_idx: None,
                                    syn_index: None,
                                    is_trunk: true,
                                });
                            }
                            Dendrite {
                                neuron_layer: l,
                                neuron_id: j,
                                tree: DendriticTree { branches },
                                stimuli: 1.0,
                                atp: 1.0,
                                organelles: Vec::new(),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
        }

        // (unique helpers already defined above)

        let (rx, ry, rz, cx, cy, cz) = if let Some(sm) = &m.skull_membrane {
            let r = sm.radii.unwrap_or((sm.radius, sm.radius, sm.radius));
            (r.0, r.1, r.2, sm.center.x, sm.center.y, sm.center.z)
        } else {
            (0.5, 0.5, 0.5, 0.0, 0.0, 0.0)
        };

        let sensory_pos = if !sensory_nodes.is_empty() {
            sensory_nodes
                .iter()
                .map(|n| Point3 {
                    x: n.x,
                    y: n.y,
                    z: n.z,
                })
                .collect::<Vec<_>>()
        } else {
            (0..num_sensory_neurons)
                .map(|i| {
                    if is_aarnn {
                        let angle =
                            (i as f32) * 2.0 * std::f32::consts::PI / (num_sensory_neurons as f32);
                        let r_base = (rx.min(rz) * 0.4).max(0.05);
                        Point3 {
                            x: cx - rx * 0.4 + libm::cosf(angle) * r_base * 0.2,
                            y: cy - ry,
                            z: cz + libm::sinf(angle) * r_base,
                        }
                    } else {
                        let (y, z) = if num_sensory_neurons > 1 {
                            let angle = (i as f32) * 2.0 * std::f32::consts::PI
                                / (num_sensory_neurons as f32);
                            let radius = 0.65;
                            (radius * libm::cosf(angle), radius * libm::sinf(angle))
                        } else {
                            (0.0, 0.0)
                        };
                        Point3 { x: -0.7, y, z }
                    }
                })
                .collect::<Vec<_>>()
        };

        m.sensory_somas = sensory_pos
            .iter()
            .enumerate()
            .map(|(i, &pos)| {
                let seed = (i as u64) ^ 0x05060708;
                let mut organelles = Vec::new();
                organelles.push(Organelle {
                    kind: OrganelleKind::Nucleus,
                    pos,
                    activity: 1.0,
                });
                for k in 0..2 {
                    let (jx, jy) = jitter2(seed.wrapping_add(k as u64));
                    organelles.push(Organelle {
                        kind: OrganelleKind::Mitochondria,
                        pos: Point3 {
                            x: pos.x + jx * 0.02,
                            y: pos.y + jy * 0.02,
                            z: pos.z + (jx * jy) * 0.01,
                        },
                        activity: 0.8,
                    });
                }
                // Golgi and ER
                let (jx, jy) = jitter2(seed.wrapping_add(100));
                organelles.push(Organelle {
                    kind: OrganelleKind::GolgiApparatus,
                    pos: Point3 {
                        x: pos.x + jx * 0.015,
                        y: pos.y + jy * 0.015,
                        z: pos.z,
                    },
                    activity: 0.7,
                });
                let (jx, jy) = jitter2(seed.wrapping_add(200));
                organelles.push(Organelle {
                    kind: OrganelleKind::EndoplasmicReticulum,
                    pos: Point3 {
                        x: pos.x + jx * 0.01,
                        y: pos.y + jy * 0.01,
                        z: pos.z,
                    },
                    activity: 0.6,
                });
                let (region_name, type_name) = if i < sensory_nodes.len() {
                    (
                        sensory_nodes[i].region_name.clone(),
                        sensory_nodes[i].type_name.clone(),
                    )
                } else {
                    (None, None)
                };
                Soma {
                    id: i,
                    layer: usize::MAX,
                    pos,
                    stimuli: 0.1,
                    atp: 1.0,
                    organelles,
                    prev_err: Point3::default(),
                    integral_err: Point3::default(),
                    region_name,
                    type_name,
                    topology: Default::default(),
                    neurite_root: None,
                    initiation_site: None,
                }
            })
            .collect();

        // Output positions from Topology3D
        let out_pos = if !output_nodes.is_empty() {
            output_nodes
                .iter()
                .map(|n| Point3 {
                    x: n.x,
                    y: n.y,
                    z: n.z,
                })
                .collect::<Vec<_>>()
        } else {
            (0..num_output_neurons)
                .map(|k| {
                    if is_aarnn {
                        let angle =
                            (k as f32) * 2.0 * std::f32::consts::PI / (num_output_neurons as f32);
                        let r_base = (rx.min(rz) * 0.4).max(0.05);
                        Point3 {
                            x: cx + rx * 0.4 + libm::cosf(angle) * r_base * 0.2,
                            y: cy - ry,
                            z: cz + libm::sinf(angle) * r_base,
                        }
                    } else {
                        let (y, z) = if num_output_neurons > 1 {
                            let angle = (k as f32) * 2.0 * std::f32::consts::PI
                                / (num_output_neurons as f32);
                            let radius = 0.65;
                            (radius * libm::cosf(angle), radius * libm::sinf(angle))
                        } else {
                            (0.0, 0.0)
                        };
                        Point3 { x: 1.0, y, z }
                    }
                })
                .collect::<Vec<_>>()
        };

        m.output_somas = out_pos
            .iter()
            .enumerate()
            .map(|(k, &pos)| {
                let seed = (k as u64) ^ 0x090A0B0C;
                let mut organelles = Vec::new();
                organelles.push(Organelle {
                    kind: OrganelleKind::Nucleus,
                    pos,
                    activity: 1.0,
                });
                for i in 0..2 {
                    let (jx, jy) = jitter2(seed.wrapping_add(i as u64));
                    organelles.push(Organelle {
                        kind: OrganelleKind::Mitochondria,
                        pos: Point3 {
                            x: pos.x + jx * 0.02,
                            y: pos.y + jy * 0.02,
                            z: pos.z + (jx * jy) * 0.01,
                        },
                        activity: 0.8,
                    });
                }
                // Golgi and ER
                let (jx, jy) = jitter2(seed.wrapping_add(100));
                organelles.push(Organelle {
                    kind: OrganelleKind::GolgiApparatus,
                    pos: Point3 {
                        x: pos.x + jx * 0.015,
                        y: pos.y + jy * 0.015,
                        z: pos.z,
                    },
                    activity: 0.7,
                });
                let (jx, jy) = jitter2(seed.wrapping_add(200));
                organelles.push(Organelle {
                    kind: OrganelleKind::EndoplasmicReticulum,
                    pos: Point3 {
                        x: pos.x + jx * 0.01,
                        y: pos.y + jy * 0.01,
                        z: pos.z,
                    },
                    activity: 0.6,
                });
                let (region_name, type_name) = if k < output_nodes.len() {
                    (
                        output_nodes[k].region_name.clone(),
                        output_nodes[k].type_name.clone(),
                    )
                } else {
                    (None, None)
                };
                Soma {
                    id: k,
                    layer: usize::MAX - 1,
                    pos,
                    stimuli: 0.1,
                    atp: 1.0,
                    organelles,
                    prev_err: Point3::default(),
                    integral_err: Point3::default(),
                    region_name,
                    type_name,
                    topology: Default::default(),
                    neurite_root: None,
                    initiation_site: None,
                }
            })
            .collect();

        m.sensory_axons = m
            .sensory_somas
            .iter()
            .map(|s| {
                let p = s.pos;
                let seed = (s.id as u64) ^ 0xC1C2C3C4;
                let (jx, jy) = (
                    ((seed.wrapping_mul(6364136223846793005).rotate_left(13)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                    ((seed.wrapping_mul(1442695040888963407).rotate_left(7)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                );
                let nz = ((seed >> 17) & 0xffff) as f32 / 32768.0 - 0.5;
                let mag = (synapse_offset * 0.8).max(0.004);
                let mut to = Point3 {
                    x: (p.x + jx * mag).clamp(-1.0, 1.0),
                    y: (p.y + jy * mag).clamp(-1.0, 1.0),
                    z: (p.z + nz * mag).clamp(-1.0, 1.0),
                };
                to = ensure_unique_point(to, seed);
                Axon {
                    neuron_layer: usize::MAX,
                    neuron_id: s.id,
                    segments: vec![AxonSeg {
                        from: p,
                        to,
                        length: mag,
                        stimuli: 1.0,
                        parent_idx: None,
                        syn_index: None,
                        is_trunk: true,
                        myelin: 0.0,
                    }],
                    stimuli: 1.0,
                    atp: 1.0,
                    organelles: Vec::new(),
                }
            })
            .collect();

        m.sensory_dendrites = m
            .sensory_somas
            .iter()
            .map(|s| {
                let p = s.pos;
                let mut branches = Vec::new();
                for trunk_i in 0..2 {
                    let seed = (s.id as u64) ^ (0xD1D2D3D4 + trunk_i);
                    let (jx, jy) = (
                        ((seed.wrapping_mul(4101842887655102017).rotate_left(11)) & 0xffff) as f32
                            / 32768.0
                            - 0.5,
                        ((seed.wrapping_mul(2685821657736338717).rotate_left(5)) & 0xffff) as f32
                            / 32768.0
                            - 0.5,
                    );
                    let nz = ((seed >> 9) & 0xffff) as f32 / 32768.0 - 0.5;
                    let mag = (synapse_offset * 0.6).max(0.0035);
                    let mut q = Point3 {
                        x: (p.x + jx * mag).clamp(-1.0, 1.0),
                        y: (p.y + jy * mag).clamp(-1.0, 1.0),
                        z: (p.z + nz * mag).clamp(-1.0, 1.0),
                    };
                    q = ensure_unique_point(q, seed);
                    branches.push(DendSeg {
                        from: q,
                        to: p,
                        length: mag,
                        dendrite_type: DendriteType::Generic,
                        trunk_len_from_soma: mag,
                        stimuli: 1.0,
                        parent_idx: None,
                        syn_index: None,
                        is_trunk: true,
                    });
                }
                Dendrite {
                    neuron_layer: usize::MAX,
                    neuron_id: s.id,
                    tree: DendriticTree { branches },
                    stimuli: 1.0,
                    atp: 1.0,
                    organelles: Vec::new(),
                }
            })
            .collect();

        m.output_axons = m
            .output_somas
            .iter()
            .map(|s| {
                let p = s.pos;
                let seed = (s.id as u64) ^ 0xE1E2E3E4;
                let (jx, jy) = (
                    ((seed.wrapping_mul(6364136223846793005).rotate_left(13)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                    ((seed.wrapping_mul(1442695040888963407).rotate_left(7)) & 0xffff) as f32
                        / 32768.0
                        - 0.5,
                );
                let nz = ((seed >> 17) & 0xffff) as f32 / 32768.0 - 0.5;
                let mag = (synapse_offset * 0.8).max(0.004);
                let mut to = Point3 {
                    x: (p.x + jx * mag).clamp(-1.0, 1.0),
                    y: (p.y + jy * mag).clamp(-1.0, 1.0),
                    z: (p.z + nz * mag).clamp(-1.0, 1.0),
                };
                to = ensure_unique_point(to, seed);
                Axon {
                    neuron_layer: usize::MAX - 1,
                    neuron_id: s.id,
                    segments: vec![AxonSeg {
                        from: p,
                        to,
                        length: mag,
                        stimuli: 1.0,
                        parent_idx: None,
                        syn_index: None,
                        is_trunk: true,
                        myelin: 0.0,
                    }],
                    stimuli: 1.0,
                    atp: 1.0,
                    organelles: Vec::new(),
                }
            })
            .collect();

        m.output_dendrites = m
            .output_somas
            .iter()
            .map(|s| {
                let p = s.pos;
                let mut branches = Vec::new();
                for trunk_i in 0..2 {
                    let seed = (s.id as u64) ^ (0xF1F2F3F4 + trunk_i);
                    let (jx, jy) = (
                        ((seed.wrapping_mul(4101842887655102017).rotate_left(11)) & 0xffff) as f32
                            / 32768.0
                            - 0.5,
                        ((seed.wrapping_mul(2685821657736338717).rotate_left(5)) & 0xffff) as f32
                            / 32768.0
                            - 0.5,
                    );
                    let nz = ((seed >> 9) & 0xffff) as f32 / 32768.0 - 0.5;
                    let mag = (synapse_offset * 0.6).max(0.0035);
                    let mut q = Point3 {
                        x: (p.x + jx * mag).clamp(-1.0, 1.0),
                        y: (p.y + jy * mag).clamp(-1.0, 1.0),
                        z: (p.z + nz * mag).clamp(-1.0, 1.0),
                    };
                    q = ensure_unique_point(q, seed);
                    branches.push(DendSeg {
                        from: q,
                        to: p,
                        length: mag,
                        dendrite_type: DendriteType::Generic,
                        trunk_len_from_soma: mag,
                        stimuli: 1.0,
                        parent_idx: None,
                        syn_index: None,
                        is_trunk: true,
                    });
                }
                Dendrite {
                    neuron_layer: usize::MAX - 1,
                    neuron_id: s.id,
                    tree: DendriticTree { branches },
                    stimuli: 1.0,
                    atp: 1.0,
                    organelles: Vec::new(),
                }
            })
            .collect();

        let num_layers = topo_layers.len();
        let (in_l, out_l) = morphology_io_layers(config, is_aarnn, num_layers);

        // Synapses: In (S -> target_in_layer)
        {
            if let Some(layer_in) = topo_layers.get(in_l) {
                let h_in_count = layer_in.len();
                let n_in = num_sensory_neurons.min(w_in.ncols());
                for j in 0..h_in_count {
                    // Stored synapses in ascending channel order (a dense
                    // row skips its zeros).
                    for (i, w) in w_in.row(j).iter().take_while(|&(i, _)| i < n_in) {
                        let pre_soma = sensory_pos.get(i).cloned().unwrap_or(Point3 {
                            x: -1.2,
                            y: 0.0,
                            z: 0.0,
                        });
                        let post_soma = Point3 {
                            x: layer_in[j].x,
                            y: layer_in[j].y,
                            z: layer_in[j].z,
                        };
                        let dx = pre_soma.x - post_soma.x;
                        let dy = pre_soma.y - post_soma.y;
                        let dz = pre_soma.z - post_soma.z;
                        // offset sites along connection direction: meet in the middle
                        let mut pre = Point3 {
                            x: pre_soma.x - dx * 0.5,
                            y: pre_soma.y - dy * 0.5,
                            z: pre_soma.z - dz * 0.5,
                        };
                        let mut post = Point3 {
                            x: post_soma.x + dx * 0.5,
                            y: post_soma.y + dy * 0.5,
                            z: post_soma.z + dz * 0.5,
                        };
                        // ensure uniqueness with small jitter
                        pre = ensure_unique_point(pre, ((i as u64) << 32) ^ (j as u64) ^ 0x11);
                        post = ensure_unique_point(post, ((i as u64) << 32) ^ (j as u64) ^ 0x12);
                        m.synapses.push(Synapse::from(SynapseSpec {
                            kind: SynKind::In,
                            pre_layer: -1,
                            pre_id: i,
                            post_layer: in_l as isize,
                            post_id: j,
                            pre_site: pre,
                            post_site: post,
                            axon_seg_idx: None,
                            dend_seg_idx: None,
                            bent: false,
                            stimuli: 1.0,
                        }));
                    }
                }
            }
        }

        // Synapses: Hidden forward/backward
        let l_count_topo = topo_layers.len();
        {
            for l in 0..l_count_topo.saturating_sub(1) {
                let rows = w_hh_fwd.get(l).map(|a| a.nrows()).unwrap_or(0);
                let cols = w_hh_fwd.get(l).map(|a| a.ncols()).unwrap_or(0);
                for j in 0..rows {
                    for i in 0..cols {
                        let w = w_hh_fwd[l][(j, i)];
                        if w == 0.0 {
                            continue;
                        }
                        let pre_node = topo_layers.get(l).and_then(|v| v.get(i));
                        let post_node = topo_layers.get(l + 1).and_then(|v| v.get(j));
                        if let (Some(a), Some(b)) = (pre_node, post_node) {
                            let pre_soma = Point3 {
                                x: a.x,
                                y: a.y,
                                z: a.z,
                            };
                            let post_soma = Point3 {
                                x: b.x,
                                y: b.y,
                                z: b.z,
                            };
                            let dx = pre_soma.x - post_soma.x;
                            let dy = pre_soma.y - post_soma.y;
                            let dz = pre_soma.z - post_soma.z;
                            let mut pre = Point3 {
                                x: pre_soma.x - dx * 0.5,
                                y: pre_soma.y - dy * 0.5,
                                z: pre_soma.z - dz * 0.5,
                            };
                            let mut post = Point3 {
                                x: post_soma.x + dx * 0.5,
                                y: post_soma.y + dy * 0.5,
                                z: post_soma.z + dz * 0.5,
                            };
                            pre = ensure_unique_point(
                                pre,
                                ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x21,
                            );
                            post = ensure_unique_point(
                                post,
                                ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x22,
                            );
                            m.synapses.push(Synapse::from(SynapseSpec {
                                kind: SynKind::HiddenFwd,
                                pre_layer: l as isize,
                                pre_id: i,
                                post_layer: (l + 1) as isize,
                                post_id: j,
                                pre_site: pre,
                                post_site: post,
                                axon_seg_idx: None,
                                dend_seg_idx: None,
                                bent: false,
                                stimuli: 1.0,
                            }));
                        }
                    }
                }
                // Backward matrix
                let rows_b = w_hh_bwd.get(l).map(|a| a.nrows()).unwrap_or(0);
                let cols_b = w_hh_bwd.get(l).map(|a| a.ncols()).unwrap_or(0);
                for i in 0..rows_b {
                    for j in 0..cols_b {
                        let w = w_hh_bwd[l][(i, j)];
                        if w == 0.0 {
                            continue;
                        }
                        let pre_node = topo_layers.get(l + 1).and_then(|v| v.get(j));
                        let post_node = topo_layers.get(l).and_then(|v| v.get(i));
                        if let (Some(a), Some(b)) = (pre_node, post_node) {
                            let pre_soma = Point3 {
                                x: a.x,
                                y: a.y,
                                z: a.z,
                            };
                            let post_soma = Point3 {
                                x: b.x,
                                y: b.y,
                                z: b.z,
                            };
                            let dx = pre_soma.x - post_soma.x;
                            let dy = pre_soma.y - post_soma.y;
                            let dz = pre_soma.z - post_soma.z;
                            let mut pre = Point3 {
                                x: pre_soma.x - dx * 0.5,
                                y: pre_soma.y - dy * 0.5,
                                z: pre_soma.z - dz * 0.5,
                            };
                            let mut post = Point3 {
                                x: post_soma.x + dx * 0.5,
                                y: post_soma.y + dy * 0.5,
                                z: post_soma.z + dz * 0.5,
                            };
                            pre = ensure_unique_point(
                                pre,
                                ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x31,
                            );
                            post = ensure_unique_point(
                                post,
                                ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x32,
                            );
                            m.synapses.push(Synapse::from(SynapseSpec {
                                kind: SynKind::HiddenBwd,
                                pre_layer: (l + 1) as isize,
                                pre_id: j,
                                post_layer: l as isize,
                                post_id: i,
                                pre_site: pre,
                                post_site: post,
                                axon_seg_idx: None,
                                dend_seg_idx: None,
                                bent: false,
                                stimuli: 1.0,
                            }));
                        }
                    }
                }
            }
        }

        // Synapses: recurrent hidden routes are represented separately from
        // forward/backward routes so the route cache can preserve their
        // identity and delay independently.
        {
            for l in 0..l_count_topo {
                let matrix = w_hh_rec.get(l);
                let rows = matrix.map(|a| a.nrows()).unwrap_or(0);
                for j in 0..rows {
                    // Non-zero synapses of row j, columns ascending.
                    for (i, w) in matrix.map(|a| a.row(j).iter()).into_iter().flatten() {
                        let Some(node) = topo_layers.get(l).and_then(|layer| layer.get(j)) else {
                            continue;
                        };
                        let Some(pre_node) = topo_layers.get(l).and_then(|layer| layer.get(i))
                        else {
                            continue;
                        };
                        let pre_soma = Point3 {
                            x: pre_node.x,
                            y: pre_node.y,
                            z: pre_node.z,
                        };
                        let post_soma = Point3 {
                            x: node.x,
                            y: node.y,
                            z: node.z,
                        };
                        let dx = pre_soma.x - post_soma.x;
                        let dy = pre_soma.y - post_soma.y;
                        let dz = pre_soma.z - post_soma.z;
                        let mut pre = Point3 {
                            x: pre_soma.x - dx * 0.5,
                            y: pre_soma.y - dy * 0.5,
                            z: pre_soma.z - dz * 0.5,
                        };
                        let mut post = Point3 {
                            x: post_soma.x + dx * 0.5,
                            y: post_soma.y + dy * 0.5,
                            z: post_soma.z + dz * 0.5,
                        };
                        pre = ensure_unique_point(
                            pre,
                            ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x51,
                        );
                        post = ensure_unique_point(
                            post,
                            ((l as u64) << 40) ^ ((i as u64) << 20) ^ (j as u64) ^ 0x52,
                        );
                        m.synapses.push(Synapse::from(SynapseSpec {
                            kind: SynKind::HiddenRec,
                            pre_layer: l as isize,
                            pre_id: i,
                            post_layer: l as isize,
                            post_id: j,
                            pre_site: pre,
                            post_site: post,
                            axon_seg_idx: None,
                            dend_seg_idx: None,
                            bent: false,
                            stimuli: 1.0,
                        }));
                    }
                }
            }
        }

        // Synapses: Out (target_out_layer -> O)
        {
            if let Some(source_nodes) = topo_layers.get(out_l) {
                let h_out_count = source_nodes.len();
                let n_src = h_out_count.min(w_out.ncols());
                for k in 0..num_output_neurons.min(w_out.nrows()) {
                    for (j, w) in w_out.row(k).iter().take_while(|&(j, _)| j < n_src) {
                        let pre_node = &source_nodes[j];
                        let post_soma = out_pos.get(k).cloned().unwrap_or(Point3 {
                            x: 1.2,
                            y: 0.0,
                            z: 0.0,
                        });
                        let pre_soma = Point3 {
                            x: pre_node.x,
                            y: pre_node.y,
                            z: pre_node.z,
                        };
                        let dx = pre_soma.x - post_soma.x;
                        let dy = pre_soma.y - post_soma.y;
                        let dz = pre_soma.z - post_soma.z;
                        let mut pre = Point3 {
                            x: pre_soma.x - dx * 0.5,
                            y: pre_soma.y - dy * 0.5,
                            z: pre_soma.z - dz * 0.5,
                        };
                        let mut post = Point3 {
                            x: post_soma.x + dx * 0.5,
                            y: post_soma.y + dy * 0.5,
                            z: post_soma.z + dz * 0.5,
                        };
                        pre = ensure_unique_point(pre, ((j as u64) << 20) ^ (k as u64) ^ 0x41);
                        post = ensure_unique_point(post, ((j as u64) << 20) ^ (k as u64) ^ 0x42);
                        m.synapses.push(Synapse::from(SynapseSpec {
                            kind: SynKind::Out,
                            pre_layer: out_l as isize,
                            pre_id: j,
                            post_layer: topo_layers.len() as isize,
                            post_id: k,
                            pre_site: pre,
                            post_site: post,
                            axon_seg_idx: None,
                            dend_seg_idx: None,
                            bent: false,
                            stimuli: 1.0,
                        }));
                    }
                }
            }
        }

        // ------------------------------------------------------------------
        // Build branched dendrites and single-axon-with-branches per neuron.
        // AARNN requirement:
        //  - Dendrites: multiple branches that consolidate to the soma.
        //  - Axon: exactly one axon per neuron (from hillock) that may branch.
        // We keep public types unchanged and only enrich `segments`/`branches`.
        {
            // Gather incoming and outgoing synapse sites per neuron
            let mut incoming: Vec<Vec<Vec<(Point3, usize)>>> = vec![Vec::new(); topo_layers.len()];
            let mut outgoing: Vec<Vec<Vec<(Point3, usize)>>> = vec![Vec::new(); topo_layers.len()];
            for (l, nodes) in topo_layers.iter().enumerate() {
                incoming[l] = vec![Vec::new(); nodes.len()];
                outgoing[l] = vec![Vec::new(); nodes.len()];
            }
            for (si, s) in m.synapses.iter().enumerate() {
                match s.kind {
                    SynKind::In => {
                        // post is in hidden layer 0
                        if s.post_layer() >= 0 {
                            let l = s.post_layer() as usize;
                            if l < incoming.len() && s.post_id() < incoming[l].len() {
                                incoming[l][s.post_id()].push((s.post_site, si));
                            }
                        }
                    }
                    SynKind::HiddenFwd => {
                        // pre: layer l, post: l+1
                        if s.pre_layer() >= 0 {
                            let lpre = s.pre_layer() as usize;
                            if lpre < outgoing.len() && s.pre_id() < outgoing[lpre].len() {
                                outgoing[lpre][s.pre_id()].push((s.pre_site, si));
                            }
                        }
                        if s.post_layer() >= 0 {
                            let lpost = s.post_layer() as usize;
                            if lpost < incoming.len() && s.post_id() < incoming[lpost].len() {
                                incoming[lpost][s.post_id()].push((s.post_site, si));
                            }
                        }
                    }
                    SynKind::HiddenBwd | SynKind::HiddenRec => {
                        // pre: layer l+1 (Bwd) or l (Rec), post: l
                        if s.pre_layer() >= 0 {
                            let lpre = s.pre_layer() as usize;
                            if lpre < outgoing.len() && s.pre_id() < outgoing[lpre].len() {
                                outgoing[lpre][s.pre_id()].push((s.pre_site, si));
                            }
                        }
                        if s.post_layer() >= 0 {
                            let lpost = s.post_layer() as usize;
                            if lpost < incoming.len() && s.post_id() < incoming[lpost].len() {
                                incoming[lpost][s.post_id()].push((s.post_site, si));
                            }
                        }
                    }
                    SynKind::Out => {
                        // pre is last hidden layer neuron
                        if s.pre_layer() >= 0 {
                            let lpre = s.pre_layer() as usize;
                            if lpre < outgoing.len() && s.pre_id() < outgoing[lpre].len() {
                                outgoing[lpre][s.pre_id()].push((s.pre_site, si));
                            }
                        }
                    }
                }
            }
            // Rebuild axon and dendrite structures using hubs near soma
            for l in 0..topo_layers.len() {
                let nodes = &topo_layers[l];
                for j in 0..nodes.len() {
                    let soma = Point3 {
                        x: nodes[j].x,
                        y: nodes[j].y,
                        z: nodes[j].z,
                    };
                    // Axon: keep first small segment as trunk to hillock if exists; else create a tiny one
                    let hillock = {
                        let mut base = if let Some(ax) = m.axons.get(l).and_then(|v| v.get(j)) {
                            if let Some(seg0) = ax.segments.get(0) {
                                seg0.to
                            } else {
                                soma
                            }
                        } else {
                            soma
                        };
                        // ensure uniqueness (reuse seed scheme)
                        let seed = ((l as u64) << 32) ^ (j as u64) ^ 0xA1A2A3A4;
                        base = ensure_unique_point(base, seed);
                        base
                    };
                    let mut ax_segments: Vec<AxonSeg> = Vec::new();
                    if hillock.x != soma.x || hillock.y != soma.y || hillock.z != soma.z {
                        let dx = hillock.x - soma.x;
                        let dy = hillock.y - soma.y;
                        let dz = hillock.z - soma.z;
                        let len = (dx * dx + dy * dy + dz * dz).sqrt();
                        ax_segments.push(AxonSeg {
                            from: soma,
                            to: hillock,
                            length: len,
                            stimuli: 1.0,
                            parent_idx: None,
                            syn_index: None,
                            is_trunk: true,
                            myelin: 0.0,
                        });
                    }
                    // An empty AARNN arbor may have no separate hillock
                    // segment. In that case outgoing roots attach to the
                    // soma, never to themselves (or to the first sibling).
                    let trunk_idx = (!ax_segments.is_empty()).then_some(0);
                    for (k, &(p, si)) in outgoing[l][j].iter().enumerate() {
                        // connect hillock to each pre_site
                        // `p` is already a reserved synaptic attachment site.
                        // Reusing it exactly keeps the committed route and
                        // the display attachment position identical.
                        let endp = p;
                        let dx = endp.x - hillock.x;
                        let dy = endp.y - hillock.y;
                        let dz = endp.z - hillock.z;
                        let len = (dx * dx + dy * dy + dz * dz).sqrt();
                        let asi = ax_segments.len();
                        ax_segments.push(AxonSeg {
                            from: hillock,
                            to: endp,
                            length: len,
                            stimuli: 1.0,
                            parent_idx: trunk_idx,
                            syn_index: Some(si),
                            is_trunk: false,
                            myelin: 0.0,
                        });
                        if si < m.synapses.len() {
                            m.synapses[si].set_axon_seg_idx(Some(asi));
                        }
                    }
                    if let Some(layer_axons) = m.axons.get_mut(l) {
                        if let Some(ax) = layer_axons.get_mut(j) {
                            ax.segments = ax_segments;
                        }
                    }

                    // Dendrites: pick a consolidation hub slightly away from soma toward centroid of incoming sites
                    let dend_branches = {
                        let pts = &incoming[l][j];
                        let mut branches: Vec<DendSeg> = Vec::new();
                        if !pts.is_empty() {
                            // Distribute incoming sites among trunks based on neuron cell structure.
                            let layout = dendrite_layout_for_type(nodes[j].type_name.as_deref());
                            let num_trunks = layout.total_trunks().max(1);
                            for trunk_i in 0..num_trunks {
                                let dend_type = layout.trunk_type(trunk_i);
                                let group: Vec<_> = pts
                                    .iter()
                                    .enumerate()
                                    .filter(|(k, _)| k % num_trunks == trunk_i)
                                    .map(|(_, p)| p)
                                    .collect();
                                if group.is_empty() {
                                    continue;
                                }

                                let mut cx = 0.0;
                                let mut cy = 0.0;
                                let mut cz = 0.0;
                                for &(p, _) in &group {
                                    cx += p.x;
                                    cy += p.y;
                                    cz += p.z;
                                }
                                let invn = 1.0f32 / (group.len() as f32);
                                cx *= invn;
                                cy *= invn;
                                cz *= invn;

                                // Hub between soma and centroid
                                let alpha =
                                    (0.35f32 * trunk_scale_for(dend_type, config)).clamp(0.1, 0.85);
                                let mut hub = Point3 {
                                    x: soma.x * (1.0 - alpha) + cx * alpha,
                                    y: soma.y * (1.0 - alpha) + cy * alpha,
                                    z: soma.z * (1.0 - alpha) + cz * alpha,
                                };
                                hub = ensure_unique_point(
                                    hub,
                                    ((l as u64) << 32) ^ (j as u64) ^ 0xBEEFABCD ^ (trunk_i as u64),
                                );

                                let trunk_idx = branches.len();
                                let dx = soma.x - hub.x;
                                let dy = soma.y - hub.y;
                                let dz = soma.z - hub.z;
                                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                                branches.push(DendSeg {
                                    from: hub,
                                    to: soma,
                                    length: len,
                                    dendrite_type: dend_type,
                                    trunk_len_from_soma: len,
                                    stimuli: 1.0,
                                    parent_idx: None,
                                    syn_index: None,
                                    is_trunk: true,
                                });

                                for (k, &&(p, si)) in group.iter().enumerate() {
                                    // `p` is an existing reserved attachment
                                    // site; do not jitter it a second time.
                                    let start = p;
                                    let dx = hub.x - start.x;
                                    let dy = hub.y - start.y;
                                    let dz = hub.z - start.z;
                                    let len = (dx * dx + dy * dy + dz * dz).sqrt();
                                    let trunk_len = branches[trunk_idx].trunk_len_from_soma;
                                    let dsi = branches.len();
                                    branches.push(DendSeg {
                                        from: start,
                                        to: hub,
                                        length: len,
                                        dendrite_type: dend_type,
                                        trunk_len_from_soma: trunk_len,
                                        stimuli: 1.0,
                                        parent_idx: Some(trunk_idx),
                                        syn_index: Some(si),
                                        is_trunk: false,
                                    });
                                    if si < m.synapses.len() {
                                        m.synapses[si].set_dend_seg_idx(Some(dsi));
                                    }
                                }
                            }
                        } else {
                            // keep a minimal stub for visibility (existing first segment if present)
                            if let Some(d) = m.dendrites.get(l).and_then(|v| v.get(j)) {
                                branches.extend(d.tree.branches.iter().cloned());
                            }
                        }
                        branches
                    };
                    if let Some(layer_dends) = m.dendrites.get_mut(l) {
                        if let Some(d) = layer_dends.get_mut(j) {
                            d.tree.branches = dend_branches;
                        }
                    }
                }
            }

            // Peripheral arbors are constructed separately from hidden-layer
            // trees. Extend them to every committed input/output attachment so
            // those routes have the same segment-index contract as hidden
            // routes and cannot disappear from anatomical display.
            for (si, synapse) in m.synapses.iter_mut().enumerate() {
                match synapse.kind {
                    SynKind::In => {
                        let Some(soma) = m.sensory_somas.get(synapse.pre_id()).map(|s| s.pos)
                        else {
                            continue;
                        };
                        let Some(axon) = m.sensory_axons.get_mut(synapse.pre_id()) else {
                            continue;
                        };
                        let from = axon
                            .segments
                            .last()
                            .map(|segment| segment.to)
                            .unwrap_or(soma);
                        let to = synapse.pre_site;
                        let dx = to.x - from.x;
                        let dy = to.y - from.y;
                        let dz = to.z - from.z;
                        let index = axon.segments.len();
                        axon.segments.push(AxonSeg {
                            from,
                            to,
                            length: (dx * dx + dy * dy + dz * dz).sqrt(),
                            stimuli: 1.0,
                            parent_idx: index.checked_sub(1),
                            syn_index: Some(si),
                            is_trunk: false,
                            myelin: 0.0,
                        });
                        synapse.set_axon_seg_idx(Some(index));
                    }
                    SynKind::Out => {
                        let Some(soma) = m.output_somas.get(synapse.post_id()).map(|s| s.pos)
                        else {
                            continue;
                        };
                        let Some(dendrite) = m.output_dendrites.get_mut(synapse.post_id()) else {
                            continue;
                        };
                        let from = synapse.post_site;
                        let dx = from.x - soma.x;
                        let dy = from.y - soma.y;
                        let dz = from.z - soma.z;
                        let index = dendrite.tree.branches.len();
                        dendrite.tree.branches.push(DendSeg {
                            from,
                            to: soma,
                            length: (dx * dx + dy * dy + dz * dz).sqrt(),
                            dendrite_type: DendriteType::Generic,
                            trunk_len_from_soma: (dx * dx + dy * dy + dz * dz).sqrt(),
                            stimuli: 1.0,
                            parent_idx: None,
                            syn_index: Some(si),
                            is_trunk: false,
                        });
                        synapse.set_dend_seg_idx(Some(index));
                    }
                    SynKind::HiddenFwd | SynKind::HiddenBwd | SynKind::HiddenRec => {}
                }
            }
        }

        if enforce_uniqueness {
            // ------------------------------------------------------------------
            // Post-process to avoid connections occupying the same physical space.
            // Use existing synapse_offset as a base nudge scale; eps for distances
            let eps2 = eps * eps;
            let n_syn = m.synapses.len();

            // Parallel geometry enforcement: for each synapse i, check against all j.
            // Note: This is an approximation of the serial relaxation, but safe for parallel execution
            // if we only mutate synapse i.
            #[cfg(feature = "parallel")]
            if n_syn > 128 {
                // Each worker reads an immutable base. Reading the vector via
                // a raw pointer while par_iter_mut updates it was a data race.
                let other_syns = m.synapses.clone();
                // Broad phase: only the synapses the pass acts on, in the
                // ascending order of the full pairwise scan (which cost hours
                // for ~700k synapses, and a box grid still hung on a
                // complete fly brain's packing).
                let index = UniquenessIndex::build(
                    other_syns
                        .iter()
                        .map(|syn| (syn.pre_site, syn.post_site))
                        .collect(),
                    eps,
                );
                enforce_unique_synapse_segments(
                    &mut m.synapses,
                    &other_syns,
                    |i, found, keys| index.conflicts(i, found, keys),
                    eps2,
                    max_tries,
                    synapse_offset,
                    use_mid_bends,
                    &jitter2,
                );
            }

            #[cfg(not(feature = "parallel"))]
            for i in 0..n_syn {
                for j in 0..i {
                    let a0 = m.synapses[i].pre_site;
                    let a1 = m.synapses[i].post_site;
                    let b0 = m.synapses[j].pre_site;
                    let b1 = m.synapses[j].post_site;
                    if !aabb_overlap(&a0, &a1, &b0, &b1, eps) {
                        continue;
                    }
                    let dist2 = seg_seg_min_dist_sq(a0, a1, b0, b1);
                    if dist2 < eps2 || near_colinear_overlap(a0, a1, b0, b1) {
                        let seed = ((m.synapses[i].pre_id() as u64) << 20)
                            ^ (m.synapses[i].post_id() as u64)
                            ^ 0x55AACC55;
                        let (jx, jy) = jitter2(seed);
                        let mut fixed = false;
                        for t in 1..=max_tries {
                            let dz = jy * (synapse_offset * 0.25) * (t as f32 / max_tries as f32);
                            let dx = jx * (synapse_offset * 0.12) * (t as f32 / max_tries as f32);
                            let dy = jy * (synapse_offset * 0.12) * (t as f32 / max_tries as f32);
                            let mut new_post = m.synapses[i].post_site;
                            new_post.z = (new_post.z + dz).clamp(-1.0, 1.0);
                            new_post.x = (new_post.x + dx).clamp(-1.0, 1.0);
                            new_post.y = (new_post.y + dy).clamp(-1.0, 1.0);
                            let nd2 = seg_seg_min_dist_sq(a0, new_post, b0, b1);
                            if nd2 >= eps2 {
                                m.synapses[i].post_site = new_post;
                                fixed = true;
                                break;
                            }
                        }
                        if !fixed && use_mid_bends {
                            let seed2 = ((m.synapses[j].pre_id() as u64) << 20)
                                ^ (m.synapses[j].post_id() as u64)
                                ^ 0xAA55AA55;
                            let (jx2, jy2) = jitter2(seed2);
                            let mid = Point3 {
                                x: (a0.x + a1.x) * 0.5 + jx2 * synapse_offset * 0.25,
                                y: (a0.y + a1.y) * 0.5 + jy2 * synapse_offset * 0.25,
                                z: (a0.z + a1.z) * 0.5 + jy * synapse_offset * 0.2,
                            };
                            let nd1 = seg_seg_min_dist_sq(a0, mid, b0, b1)
                                .min(seg_seg_min_dist_sq(mid, a1, b0, b1));
                            if nd1 > dist2 {
                                m.synapses[i].set_bent(true);
                            }
                        }
                    }
                }
            }

            // Micro-relaxation: push very close synapse sites apart slightly
            if relax_iters > 0 {
                let step = relax_step.max(0.0);
                let eps_pt = (eps * 0.5).min(0.01).max(0.0001);
                for _ in 0..relax_iters {
                    #[cfg(feature = "parallel")]
                    if n_syn > 128 {
                        let other_syns = &m.synapses;
                        // Neighbour grids (cell = eps_pt): only sites closer than
                        // eps_pt contribute, so summing over the ascending grid
                        // candidates adds the same terms in the same order as
                        // the full pairwise scan.
                        let pre_grid =
                            PointGrid::build(other_syns.iter().map(|s| s.pre_site), eps_pt);
                        let post_grid =
                            PointGrid::build(other_syns.iter().map(|s| s.post_site), eps_pt);
                        let displacements: Vec<(Point3, Point3)> = m
                            .synapses
                            .par_iter()
                            .enumerate()
                            .map(|(a, syn_a)| {
                                let mut disp_pre = Point3::default();
                                let mut disp_post = Point3::default();
                                for b in pre_grid.neighbours(&syn_a.pre_site) {
                                    let b = b as usize;
                                    if a == b {
                                        continue;
                                    }
                                    let syn_b = &other_syns[b];

                                    // Pre sites
                                    let dx = syn_a.pre_site.x - syn_b.pre_site.x;
                                    let dy = syn_a.pre_site.y - syn_b.pre_site.y;
                                    let dz = syn_a.pre_site.z - syn_b.pre_site.z;
                                    let d2 = dx * dx + dy * dy + dz * dz;
                                    if d2 < eps_pt * eps_pt {
                                        let d = d2.sqrt().max(1e-6);
                                        let disp = step * 0.5;
                                        disp_pre.x += (dx / d) * disp;
                                        disp_pre.y += (dy / d) * disp;
                                        disp_pre.z += (dz / d) * disp;
                                    }
                                }
                                for b in post_grid.neighbours(&syn_a.post_site) {
                                    let b = b as usize;
                                    if a == b {
                                        continue;
                                    }
                                    let syn_b = &other_syns[b];

                                    // Post sites
                                    let dx = syn_a.post_site.x - syn_b.post_site.x;
                                    let dy = syn_a.post_site.y - syn_b.post_site.y;
                                    let dz = syn_a.post_site.z - syn_b.post_site.z;
                                    let d2 = dx * dx + dy * dy + dz * dz;
                                    if d2 < eps_pt * eps_pt {
                                        let d = d2.sqrt().max(1e-6);
                                        let disp = step * 0.5;
                                        disp_post.x += (dx / d) * disp;
                                        disp_post.y += (dy / d) * disp;
                                        disp_post.z += (dz / d) * disp;
                                    }
                                }
                                (disp_pre, disp_post)
                            })
                            .collect();

                        m.synapses
                            .iter_mut()
                            .zip(displacements.into_iter())
                            .for_each(|(syn, disp)| {
                                syn.pre_site.x = (syn.pre_site.x + disp.0.x).clamp(-1.0, 1.0);
                                syn.pre_site.y = (syn.pre_site.y + disp.0.y).clamp(-1.0, 1.0);
                                syn.pre_site.z = (syn.pre_site.z + disp.0.z).clamp(-1.0, 1.0);
                                syn.post_site.x = (syn.post_site.x + disp.1.x).clamp(-1.0, 1.0);
                                syn.post_site.y = (syn.post_site.y + disp.1.y).clamp(-1.0, 1.0);
                                syn.post_site.z = (syn.post_site.z + disp.1.z).clamp(-1.0, 1.0);
                            });
                        continue;
                    }

                    for a in 0..m.synapses.len() {
                        for b in (a + 1)..m.synapses.len() {
                            let pairs = [
                                (m.synapses[a].pre_site, m.synapses[b].pre_site, true),
                                (m.synapses[a].post_site, m.synapses[b].post_site, false),
                            ];
                            for (pa, pb, is_pre) in pairs {
                                let dx = pa.x - pb.x;
                                let dy = pa.y - pb.y;
                                let dz = pa.z - pb.z;
                                let d2 = dx * dx + dy * dy + dz * dz;
                                if d2 > eps_pt * eps_pt {
                                    continue;
                                }
                                let d = d2.sqrt().max(1e-6);
                                let ux = dx / d;
                                let uy = dy / d;
                                let uz = dz / d;
                                let disp = step * 0.5;
                                if is_pre {
                                    let mut va = m.synapses[a].pre_site;
                                    va.x = (va.x + ux * disp).clamp(-1.0, 1.0);
                                    va.y = (va.y + uy * disp).clamp(-1.0, 1.0);
                                    va.z = (va.z + uz * disp).clamp(-1.0, 1.0);
                                    let mut vb = m.synapses[b].pre_site;
                                    vb.x = (vb.x - ux * disp).clamp(-1.0, 1.0);
                                    vb.y = (vb.y - uy * disp).clamp(-1.0, 1.0);
                                    vb.z = (vb.z - uz * disp).clamp(-1.0, 1.0);
                                    m.synapses[a].pre_site = va;
                                    m.synapses[b].pre_site = vb;
                                } else {
                                    let mut va = m.synapses[a].post_site;
                                    va.x = (va.x + ux * disp).clamp(-1.0, 1.0);
                                    va.y = (va.y + uy * disp).clamp(-1.0, 1.0);
                                    va.z = (va.z + uz * disp).clamp(-1.0, 1.0);
                                    let mut vb = m.synapses[b].post_site;
                                    vb.x = (vb.x - ux * disp).clamp(-1.0, 1.0);
                                    vb.y = (vb.y - uy * disp).clamp(-1.0, 1.0);
                                    vb.z = (vb.z - uz * disp).clamp(-1.0, 1.0);
                                    m.synapses[a].post_site = va;
                                    m.synapses[b].post_site = vb;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Neuron topology by type (and biomimicry profile).
        m.topology_policy = TopologyPolicy::from_config(config);
        m.apply_neuron_topologies(synapse_offset);
        m
    }

    /// Lightweight consistency check (debug-only recommended in hot paths)
    pub fn assert_consistent(&self, topo_layers: &Vec<Vec<crate::topology::Node3D>>) {
        let l_topo = topo_layers.len();
        // Ensure soma layering matches topology
        assert_eq!(self.somas.len(), l_topo, "somas per layer mismatch");
        assert_eq!(self.axons.len(), l_topo, "axons per layer mismatch");
        assert_eq!(self.dendrites.len(), l_topo, "dendrites per layer mismatch");
        // Spot-check some synapse endpoints
        for s in self.synapses.iter().take(8) {
            match s.kind {
                SynKind::In => {
                    assert!(s.post_layer() >= 0 && (s.post_layer() as usize) < l_topo);
                }
                SynKind::HiddenFwd => {
                    assert!(s.pre_layer() >= 0 && (s.pre_layer() as usize) < l_topo);
                    assert!(s.post_layer() >= 0 && (s.post_layer() as usize) < l_topo);
                }
                SynKind::HiddenBwd | SynKind::HiddenRec => {
                    assert!(s.pre_layer() >= 0 && (s.pre_layer() as usize) < l_topo);
                    assert!(s.post_layer() >= 0 && (s.post_layer() as usize) < l_topo);
                }
                SynKind::Out => {
                    assert!(s.pre_layer() >= 0 && (s.pre_layer() as usize) < l_topo);
                }
            }
        }
    }

    /// Populates the spatial index for fast proximity lookups including synapses and boutons.
    pub fn populate_grid(&mut self, cell_size: f32) {
        let cs = cell_size.max(0.01);
        let dim = (2.0 / cs).ceil() as usize;
        let num_cells = dim * dim * dim;

        let mut entities: Vec<GridEntity> = Vec::with_capacity(self.synapses.len() * 2);

        // Helper to collect all points first (skip out-of-bounds)
        let mut add_entity = |p: Point3, s: f32| {
            if p.x < -1.0 || p.x > 1.0 || p.y < -1.0 || p.y > 1.0 || p.z < -1.0 || p.z > 1.0 {
                return;
            }
            entities.push(GridEntity { pos: p, stimuli: s });
        };

        // 1. Synapses
        for syn in &self.synapses {
            add_entity(syn.post_site, syn.stimuli as f32);
        }

        // 2. Axon Boutons
        for layer in &self.axons {
            for axon in layer {
                for seg in &axon.segments {
                    add_entity(seg.to, seg.stimuli);
                }
            }
        }
        for axon in &self.sensory_axons {
            for seg in &axon.segments {
                add_entity(seg.to, seg.stimuli);
            }
        }
        for axon in &self.output_axons {
            for seg in &axon.segments {
                add_entity(seg.to, seg.stimuli);
            }
        }

        // 3. Dendrite Boutons
        for layer in &self.dendrites {
            for dend in layer {
                for seg in &dend.tree.branches {
                    add_entity(seg.from, seg.stimuli);
                }
            }
        }
        for dend in &self.sensory_dendrites {
            for seg in &dend.tree.branches {
                add_entity(seg.from, seg.stimuli);
            }
        }
        for dend in &self.output_dendrites {
            for seg in &dend.tree.branches {
                add_entity(seg.from, seg.stimuli);
            }
        }

        // 4. Somas
        for layer in &self.somas {
            for soma in layer {
                add_entity(soma.pos, soma.stimuli);
            }
        }
        for soma in &self.sensory_somas {
            add_entity(soma.pos, soma.stimuli);
        }
        for soma in &self.output_somas {
            add_entity(soma.pos, soma.stimuli);
        }

        // Decide between uniform grid and octree based on density.
        let use_octree = num_cells > 2_000_000
            || (entities.len() > 512 && num_cells > entities.len().saturating_mul(64));

        if use_octree {
            self.spatial_index = Some(SpatialIndex::Octree(OctreeIndex::build(entities, cs)));
            return;
        }

        let mut raw_entities: Vec<(usize, GridEntity)> = Vec::with_capacity(entities.len());
        for entity in entities.into_iter() {
            let gx = ((entity.pos.x + 1.0) / cs).floor() as isize;
            let gy = ((entity.pos.y + 1.0) / cs).floor() as isize;
            let gz = ((entity.pos.z + 1.0) / cs).floor() as isize;
            if gx >= 0
                && gx < dim as isize
                && gy >= 0
                && gy < dim as isize
                && gz >= 0
                && gz < dim as isize
            {
                let key = (gx as usize * dim + gy as usize) * dim + gz as usize;
                raw_entities.push((key, entity));
            }
        }

        // Sort entities by key
        raw_entities.sort_by_key(|e| e.0);

        let mut sorted_entities = Vec::with_capacity(raw_entities.len());
        let mut cell_starts = vec![0u32; num_cells + 1];

        let mut current_key = 0usize;
        for (key, entity) in raw_entities {
            while current_key < key {
                current_key += 1;
                cell_starts[current_key] = sorted_entities.len() as u32;
            }
            sorted_entities.push(entity);
        }
        while current_key < num_cells {
            current_key += 1;
            cell_starts[current_key] = sorted_entities.len() as u32;
        }

        self.spatial_index = Some(SpatialIndex::Grid(SpatialGrid {
            entities: sorted_entities,
            cell_starts,
            dim,
            cell_size: cs,
        }));
    }

    /// Calculate synaptic energy density at point `p`.
    pub fn energy_at(&self, p: Point3, radius: f32, k: f32) -> f32 {
        let r2 = radius * radius;
        let mut total = 0.0;

        if let Some(ref index) = self.spatial_index {
            match index {
                SpatialIndex::Grid(grid) => {
                    let cs = grid.cell_size;
                    let gx = ((p.x + 1.0) / cs).floor() as isize;
                    let gy = ((p.y + 1.0) / cs).floor() as isize;
                    let gz = ((p.z + 1.0) / cs).floor() as isize;

                    let r_cells = (radius / cs).ceil() as isize;
                    for dx in -r_cells..=r_cells {
                        for dy in -r_cells..=r_cells {
                            for dz in -r_cells..=r_cells {
                                if let Some(key) =
                                    grid.get_key_from_indices(gx + dx, gy + dy, gz + dz)
                                {
                                    for entity in grid.cell_entities(key) {
                                        let d2 = p.dist_sq(entity.pos);
                                        if d2 < r2 {
                                            // Quadratic reducing effect: S / (1 + k * r^2)
                                            total += entity.stimuli / (1.0 + k * d2);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                SpatialIndex::Octree(octree) => {
                    total += octree.energy_at(p, radius, k);
                }
            }
        } else {
            // Unoptimized fallback if grid not present
            for syn in &self.synapses {
                let d2 = p.dist_sq(syn.post_site);
                if d2 < r2 {
                    total += syn.stimuli as f32 / (1.0 + k * d2);
                }
            }
        }

        total + self.skull_energy_at(p)
    }

    /// Return the ambient energy contribution that is independent of the
    /// spatial synapse/entity index.  Keeping this as a separate pure helper
    /// lets the GPU spatial kernel and the CPU reference compose the same
    /// morphology field without silently dropping skull energy on the device
    /// path.
    fn skull_energy_at(&self, p: Point3) -> f32 {
        let mut total = 0.0;
        if let Some(ref skull) = self.skull_membrane {
            let dx = p.x - skull.center.x;
            let dy = p.y - skull.center.y;
            let dz = p.z - skull.center.z;
            let (rx, ry, rz) = skull.radii.unwrap_or_else(|| {
                (
                    skull.radius.max(1e-4),
                    skull.radius.max(1e-4),
                    skull.radius.max(1e-4),
                )
            });
            let q2 = (dx * dx) / (rx * rx) + (dy * dy) / (ry * ry) + (dz * dz) / (rz * rz);
            if q2 < 1.0 {
                // Higher ambient energy towards the center, fluctuating
                total += skull.energy_fluctuation * (1.0 - q2.sqrt());
            }
        }
        total
    }

    /// Admit one bounded local movement in the procedural compatibility model.
    /// The cap applies after all activity/directional terms. Rejected membrane
    /// proposals stall; they are never projected onto a different physical path.
    fn bounded_growth_candidate(&self, old: Point3, proposed: Point3, max_step: f32) -> Point3 {
        if ![proposed.x, proposed.y, proposed.z, max_step]
            .iter()
            .all(|v| v.is_finite())
        {
            return old;
        }
        let delta = proposed.sub(old);
        let length = delta.mag();
        let step = max_step.max(0.0).min(0.02);
        let candidate = if length > step && length > 0.0 {
            old.add(delta.mul(step / length))
        } else {
            proposed
        };
        if let Some(skull) = self.skull_membrane {
            let (rx, ry, rz) = skull
                .radii
                .unwrap_or((skull.radius, skull.radius, skull.radius));
            let minimum = rx.min(ry).min(rz);
            // A conservative erosion contains a radius-0.01 neurite volume,
            // including the segment between samples in this convex membrane.
            let margin = 0.01;
            if minimum <= margin || !minimum.is_finite() {
                return old;
            }
            let d = candidate.sub(skull.center);
            let (qx, qy, qz) = (d.x / rx, d.y / ry, d.z / rz);
            let q = (qx * qx + qy * qy + qz * qz).sqrt();
            if !q.is_finite() || q > 1.0 - margin / minimum {
                return old;
            }
        }
        candidate
    }

    fn seek_energy_biased(
        &self,
        p: Point3,
        radius: f32,
        k: f32,
        max_dist: f32,
        preferred_dir: Point3,
        dir_weight: f32,
        anchor: Option<Point3>,
        anchor_weight: f32,
    ) -> Point3 {
        let pref = preferred_dir.normalize();
        let use_pref = pref.mag() > 1.0e-6 && dir_weight > 0.0;
        let use_anchor = anchor.is_some() && anchor_weight > 0.0;

        let mut best_p = p;
        let mut best_score = self.energy_at(p, radius, k);
        if use_anchor {
            if let Some(a) = anchor {
                best_score -= anchor_weight * p.dist(a);
            }
        }

        // Sample around the current endpoint with mild directional preference.
        // This is part of the authoritative growth calculation, so a process
        // global RNG is not admissible: async workers and thread scheduling
        // would choose different routes for the same biological state. Keep
        // the candidate step short as well; growth extends a committed tip
        // over successive ticks instead of teleporting it to a new energy
        // maximum and making the rendered pipe jump sideways.
        let sample_dist = max_dist.abs().min(0.02);
        let mut seed = u64::from(p.x.to_bits())
            ^ u64::from(p.y.to_bits()).rotate_left(17)
            ^ u64::from(p.z.to_bits()).rotate_left(31)
            ^ u64::from(radius.to_bits()).rotate_left(7)
            ^ u64::from(k.to_bits()).rotate_left(43)
            ^ u64::from(max_dist.to_bits()).rotate_left(53);
        let mut next_unit = || {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut value = seed;
            value ^= value >> 30;
            value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            value ^= value >> 27;
            value = value.wrapping_mul(0x94D0_49BB_1331_11EB);
            value ^= value >> 31;
            ((value >> 40) as f32) / 16_777_216.0
        };
        for _ in 0..14 {
            let dx = (next_unit() - 0.5) * sample_dist * 2.0;
            let dy = (next_unit() - 0.5) * sample_dist * 2.0;
            let dz = (next_unit() - 0.5) * sample_dist * 2.0;
            let cand = self.bounded_growth_candidate(
                p,
                Point3 {
                    x: p.x + dx,
                    y: p.y + dy,
                    z: p.z + dz,
                },
                sample_dist,
            );
            let mut score = self.energy_at(cand, radius, k);

            if use_pref {
                let step_dir = cand.sub(p).normalize();
                score += dir_weight * step_dir.dot(pref);
            }
            if use_anchor {
                if let Some(a) = anchor {
                    score -= anchor_weight * cand.dist(a);
                }
            }
            if let Some(skull) = &self.skull_membrane {
                let (rx, ry, rz) = skull.radii.unwrap_or_else(|| {
                    (
                        skull.radius.max(1.0e-4),
                        skull.radius.max(1.0e-4),
                        skull.radius.max(1.0e-4),
                    )
                });
                let dx = cand.x - skull.center.x;
                let dy = cand.y - skull.center.y;
                let dz = cand.z - skull.center.z;
                let q =
                    ((dx * dx) / (rx * rx) + (dy * dy) / (ry * ry) + (dz * dz) / (rz * rz)).sqrt();
                if q > 1.0 {
                    // Keep growth inside membrane; outside points are heavily disfavored.
                    score -= (q - 1.0) * 5.0;
                }
            }

            if score > best_score {
                best_score = score;
                best_p = cand;
            }
        }
        best_p
    }

    pub fn apply_spatial_forces(
        &mut self,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
        dt: f32,
    ) {
        observe_time!("morphology/spatial_forces");
        let min_sep = config.min_node_sep.max(0.0);
        let repulsion_strength = if min_sep > 0.0 {
            config.spatial_repulsion_strength * dt
        } else {
            0.0
        };
        let clumping_strength = config.spatial_clumping_strength * dt;
        let column_strength = if is_aarnn && config.columnar_enabled {
            config.columnar_strength * dt
        } else {
            0.0
        };
        let region_scale = crate::config::brain_region_space_scale(&config.brain_regions);
        let column_spacing = config.columnar_spacing.max(0.01);
        let column_jitter = config.columnar_jitter.clamp(0.0, 1.0);
        if repulsion_strength <= 0.0 && clumping_strength <= 0.0 && column_strength <= 0.0 {
            return;
        }

        // Calculate center of mass for hidden neurons to pull everything together
        let mut hidden_center = Point3::default();
        let mut hidden_count = 0;
        for layer in &self.somas {
            for s in layer {
                hidden_center = hidden_center.add(s.pos);
                hidden_count += 1;
            }
        }
        let avg_hidden_center = if hidden_count > 0 {
            hidden_center.mul(1.0 / hidden_count as f32)
        } else {
            Point3::default()
        };

        // 1. Collect all somas for a global repulsion pass
        let mut all_soma_refs = Vec::new();
        for l in 0..self.somas.len() {
            for i in 0..self.somas[l].len() {
                all_soma_refs.push((l as isize, i));
            }
        }
        for i in 0..self.sensory_somas.len() {
            all_soma_refs.push((-1, i));
        }
        for i in 0..self.output_somas.len() {
            all_soma_refs.push((-2, i));
        }

        if all_soma_refs.is_empty() {
            return;
        }

        // Build a spatial grid for somas to optimize N^2 repulsion to O(N)
        let cs = min_sep.max(0.01);
        let mut grid: FastHashMap<u64, Vec<usize>> = FastHashMap::default();
        for (idx, &(l, i)) in all_soma_refs.iter().enumerate() {
            let p = self.get_soma_pos(l, i);
            let gx = (p.x / cs).floor() as i64;
            let gy = (p.y / cs).floor() as i64;
            let gz = (p.z / cs).floor() as i64;
            let key = (((gx + 1048576) & 0x1FFFFF) as u64)
                | ((((gy + 1048576) & 0x1FFFFF) as u64) << 21)
                | ((((gz + 1048576) & 0x1FFFFF) as u64) << 42);
            grid.entry(key).or_default().push(idx);
        }

        // Parallelize displacement calculation
        let displacements: Vec<Point3> = (0..all_soma_refs.len())
            .into_par_iter()
            .map(|idx| {
                let (l1, _i1) = all_soma_refs[idx];
                let mut total_disp = Point3::default();
                let p1 = self.get_soma_pos(all_soma_refs[idx].0, all_soma_refs[idx].1);
                let center = self
                    .skull_membrane
                    .as_ref()
                    .map(|m| m.center)
                    .unwrap_or_default();

                // A. Clumping:
                // - Hidden: pull towards assigned brain region or hidden center of mass
                // - AARNN Anchors: pull towards the base of the skull
                if clumping_strength > 0.0 {
                    let mut clump_target = None;
                    let (rx, ry, _rz) = if let Some(m) = &self.skull_membrane {
                        m.radii.unwrap_or((m.radius, m.radius, m.radius))
                    } else {
                        (0.5, 0.5, 0.5)
                    };

                    if l1 >= 0 {
                        let soma1 = &self.somas[l1 as usize][_i1];
                        let mut found_region = false;
                        if let Some(rname) = &soma1.region_name {
                            if let Some(region) =
                                config.brain_regions.iter().find(|r| &r.name == rname)
                            {
                                clump_target = Some(Point3 {
                                    x: region.center[0] * region_scale,
                                    y: region.center[1] * region_scale,
                                    z: region.center[2] * region_scale,
                                });
                                found_region = true;
                            }
                        }
                        if !found_region {
                            clump_target = Some(avg_hidden_center);
                        }
                        // Also add a small pull to center to keep the clump from drifting off-center
                        // and ensure single neurons don't stay "anchored" if they started far away.
                        // Now that center is tied to COM, this force primarily stabilizes outliers.
                        let to_center = center.sub(p1);
                        if to_center.mag() > 1e-6 {
                            total_disp = total_disp.add(to_center.mul(clumping_strength * 0.1));
                        }
                    } else if is_aarnn {
                        // Pull to base ports near the "base" of the hidden clump
                        let base_x = if hidden_count > 0 {
                            avg_hidden_center.x
                        } else {
                            center.x
                        };
                        let base_z = if hidden_count > 0 {
                            avg_hidden_center.z
                        } else {
                            center.z
                        };

                        if l1 == -1 {
                            // Sensory base: slightly to the left of the clump base, at the bottom
                            clump_target = Some(Point3 {
                                x: base_x - rx * 0.15,
                                y: center.y - ry,
                                z: base_z,
                            });
                        } else if l1 == -2 {
                            // Output base: slightly to the right of the clump base, at the bottom
                            clump_target = Some(Point3 {
                                x: base_x + rx * 0.15,
                                y: center.y - ry,
                                z: base_z,
                            });
                        }
                    }

                    if let Some(target) = clump_target {
                        let diff = target.sub(p1);
                        if diff.mag() > 1e-6 {
                            total_disp = total_disp.add(diff.mul(clumping_strength));
                        }
                    }
                }

                // B. Columnar organization (AARNN): pull hidden somas laterally toward nearest column center
                if column_strength > 0.0 && l1 >= 0 {
                    let origin = if hidden_count > 0 {
                        avg_hidden_center
                    } else {
                        center
                    };
                    let dy = p1.y - origin.y;
                    let dz = p1.z - origin.z;
                    let col_y = (dy / column_spacing).round() as i32;
                    let col_z = (dz / column_spacing).round() as i32;
                    let mut cy = origin.y + (col_y as f32) * column_spacing;
                    let mut cz = origin.z + (col_z as f32) * column_spacing;
                    if column_jitter > 0.0 {
                        let mut h = (col_y as i64).wrapping_mul(73856093)
                            ^ (col_z as i64).wrapping_mul(19349663);
                        if h == 0 {
                            h = 1;
                        }
                        let mut x = h as u64;
                        x ^= x >> 33;
                        x = x.wrapping_mul(0xff51afd7ed558ccd);
                        x ^= x >> 33;
                        x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
                        x ^= x >> 33;
                        let j1 = ((x & 0xFFFF) as f32) / 32767.5 - 1.0;
                        let j2 = (((x >> 16) & 0xFFFF) as f32) / 32767.5 - 1.0;
                        let jitter = column_jitter * column_spacing * 0.35;
                        cy = (cy + j1 * jitter).clamp(-1.0, 1.0);
                        cz = (cz + j2 * jitter).clamp(-1.0, 1.0);
                    }
                    let diff = Point3 {
                        x: 0.0,
                        y: cy - p1.y,
                        z: cz - p1.z,
                    };
                    if diff.mag() > 1e-6 {
                        total_disp = total_disp.add(diff.mul(column_strength));
                    }
                }

                let gx = (p1.x / cs).floor() as i64;
                let gy = (p1.y / cs).floor() as i64;
                let gz = (p1.z / cs).floor() as i64;

                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            let key = (((gx + dx + 1048576) & 0x1FFFFF) as u64)
                                | ((((gy + dy + 1048576) & 0x1FFFFF) as u64) << 21)
                                | ((((gz + dz + 1048576) & 0x1FFFFF) as u64) << 42);
                            if let Some(indices) = grid.get(&key) {
                                for &j_idx in indices {
                                    if idx == j_idx {
                                        continue;
                                    }
                                    let (l2, _i2) = all_soma_refs[j_idx];
                                    let p2 = self.get_soma_pos(l2, _i2);
                                    let diff = p1.sub(p2);
                                    let d2 = diff.dist_sq(Point3::default());
                                    if d2 < min_sep * min_sep && d2 > 1e-9 {
                                        let dist = d2.sqrt();
                                        // Repulsion between all somas to maintain separation
                                        let force = diff
                                            .normalize()
                                            .mul(repulsion_strength * (min_sep - dist) / min_sep);
                                        total_disp = total_disp.add(force);
                                    }
                                }
                            }
                        }
                    }
                }
                total_disp
            })
            .collect();

        // 2. Apply displacements and update associated components using PID control for smoothing
        let kp = config.skull_pid_kp;
        let ki = config.skull_pid_ki;
        let kd = config.skull_pid_kd;

        for (idx, (l, i)) in all_soma_refs.into_iter().enumerate() {
            // Anchors (sensory/output) are static unless in AARNN mode
            if l < 0 && !is_aarnn {
                continue;
            }

            let error = displacements[idx]; // Desired displacement for this step

            let soma = match l {
                -1 => &mut self.sensory_somas[i],
                -2 => &mut self.output_somas[i],
                _ => &mut self.somas[l as usize][i],
            };

            // PID Control
            soma.integral_err = soma.integral_err.add(error.mul(dt));
            let max_integral = (min_sep * 4.0).clamp(0.02, 0.2);
            let integ_mag = soma.integral_err.mag();
            if integ_mag > max_integral {
                soma.integral_err = soma.integral_err.mul(max_integral / integ_mag);
            }
            let derivative = error.sub(soma.prev_err).mul(1.0 / dt.max(0.001));

            let mut smoothed_disp = error
                .mul(kp)
                .add(soma.integral_err.mul(ki))
                .add(derivative.mul(kd));

            // Clamp max displacement per step to avoid runaway drift
            let max_move = (min_sep * 0.25).clamp(0.001, 0.01);
            if smoothed_disp.mag() > max_move {
                smoothed_disp = smoothed_disp.normalize().mul(max_move);
            }

            soma.prev_err = error;

            if smoothed_disp.mag() > 1e-9 {
                observe_hit!("morphology/soma_moved");
                let old_pos = soma.pos;
                let mut new_pos = old_pos.add(smoothed_disp);

                // Enforce membrane containment
                if let Some(m) = &self.skull_membrane {
                    let center = m.center;
                    let (rx, ry, rz) = m.radii.unwrap_or((m.radius, m.radius, m.radius));
                    let dx = new_pos.x - center.x;
                    let dy = new_pos.y - center.y;
                    let dz = new_pos.z - center.z;

                    // Normalized distance squared (ellipsoid)
                    let q2 = (dx * dx) / (rx * rx) + (dy * dy) / (ry * ry) + (dz * dz) / (rz * rz);

                    if l >= 0 {
                        // Hidden: keep inside
                        if q2 > 1.0 {
                            let q = q2.sqrt();
                            new_pos = Point3 {
                                x: center.x + dx / q,
                                y: center.y + dy / q,
                                z: center.z + dz / q,
                            };
                        }
                    } else if is_aarnn {
                        // AARNN Anchors: snap to bottom surface
                        let q = q2.sqrt().max(1e-6);
                        // Force to surface
                        let mut surf_pos = Point3 {
                            x: center.x + dx / q,
                            y: center.y + dy / q,
                            z: center.z + dz / q,
                        };
                        // And especially ensure they stay in the bottom hemisphere
                        if surf_pos.y > center.y - ry * 0.2 {
                            surf_pos.y = center.y - ry * 0.2;
                            // re-snap to surface?
                            let ndx = surf_pos.x - center.x;
                            let ndy = surf_pos.y - center.y;
                            let ndz = surf_pos.z - center.z;
                            let nq = ((ndx * ndx) / (rx * rx)
                                + (ndy * ndy) / (ry * ry)
                                + (ndz * ndz) / (rz * rz))
                                .sqrt()
                                .max(1e-6);
                            surf_pos = Point3 {
                                x: center.x + ndx / nq,
                                y: center.y + ndy / nq,
                                z: center.z + ndz / nq,
                            };
                        }
                        new_pos = surf_pos;
                    }
                }

                if new_pos.dist_sq(old_pos) > 1e-12 {
                    let actual_disp = new_pos.sub(old_pos);
                    soma.pos = new_pos;
                    self.move_neuron_components(l, i, old_pos, new_pos, actual_disp);
                }
            }
        }
    }

    fn get_soma_pos(&self, layer: isize, id: usize) -> Point3 {
        match layer {
            -1 => self.sensory_somas[id].pos,
            -2 => self.output_somas[id].pos,
            l if l >= 0 => self.somas[l as usize][id].pos,
            _ => Point3::default(),
        }
    }

    #[allow(dead_code)]
    fn set_soma_pos(&mut self, layer: isize, id: usize, pos: Point3) {
        match layer {
            -1 => {
                self.sensory_somas[id].pos = pos;
            }
            -2 => {
                self.output_somas[id].pos = pos;
            }
            l if l >= 0 => {
                self.somas[l as usize][id].pos = pos;
            }
            _ => {}
        }
    }

    fn move_neuron_components(
        &mut self,
        layer: isize,
        id: usize,
        old_soma_pos: Point3,
        new_soma_pos: Point3,
        disp: Point3,
    ) {
        // Move organelles
        let organelles = match layer {
            -1 => &mut self.sensory_somas[id].organelles,
            -2 => &mut self.output_somas[id].organelles,
            l if l >= 0 => &mut self.somas[l as usize][id].organelles,
            _ => return,
        };
        for org in organelles {
            org.pos = org.pos.add(disp);
        }
        // A neurite junction off the soma moves with it.
        let old_root = match layer {
            l if l >= 0 => self.somas[l as usize][id].neurite_root,
            _ => None,
        };
        if let (Some(r), true) = (old_root, layer >= 0) {
            let new_r = r.add(disp);
            let soma = &mut self.somas[layer as usize][id];
            soma.neurite_root = Some(new_r);
            if let Some(site) = soma.initiation_site {
                if site.dist(r) < 1e-5 {
                    soma.initiation_site = Some(new_r);
                }
            }
            for seg in &mut self.axons[layer as usize][id].segments {
                if seg.from.dist(r) < 1e-5 {
                    seg.from = new_r;
                }
            }
            for seg in &mut self.dendrites[layer as usize][id].tree.branches {
                if seg.to.dist(r) < 1e-5 {
                    seg.to = new_r;
                }
            }
        }

        // Move roots of axons and dendrites
        let (axons, dendrites) = match layer {
            -1 => (
                std::slice::from_mut(&mut self.sensory_axons[id]),
                std::slice::from_mut(&mut self.sensory_dendrites[id]),
            ),
            -2 => (
                std::slice::from_mut(&mut self.output_axons[id]),
                std::slice::from_mut(&mut self.output_dendrites[id]),
            ),
            l if l >= 0 => (
                std::slice::from_mut(&mut self.axons[l as usize][id]),
                std::slice::from_mut(&mut self.dendrites[l as usize][id]),
            ),
            _ => return,
        };

        for ax in axons {
            for seg in &mut ax.segments {
                if seg.from.dist(old_soma_pos) < 1e-5 {
                    seg.from = new_soma_pos;
                }
                if seg.to.dist(old_soma_pos) < 1e-5 {
                    seg.to = new_soma_pos;
                }
            }
        }
        for den in dendrites {
            for seg in &mut den.tree.branches {
                if seg.from.dist(old_soma_pos) < 1e-5 {
                    seg.from = new_soma_pos;
                }
                if seg.to.dist(old_soma_pos) < 1e-5 {
                    seg.to = new_soma_pos;
                }
            }
        }
    }

    fn update_synapse_pos(&mut self, syn_idx: usize, new_pos: Point3, is_pre: bool) {
        if syn_idx >= self.synapses.len() {
            return;
        }
        if is_pre {
            self.synapses[syn_idx].pre_site = new_pos;
        } else {
            self.synapses[syn_idx].post_site = new_pos;
        }
    }

    fn energies_at_cpu(&self, points: &[Point3], radius: f32, k: f32) -> Vec<f32> {
        #[cfg(feature = "parallel")]
        {
            use rayon::prelude::*;
            points
                .par_iter()
                .map(|&p| self.energy_at(p, radius, k))
                .collect()
        }
        #[cfg(not(feature = "parallel"))]
        {
            points
                .iter()
                .map(|&p| self.energy_at(p, radius, k))
                .collect()
        }
    }

    #[cfg(feature = "opencl")]
    fn energies_at_gpu(
        &self,
        points: &[Point3],
        sources: Option<&[GridEntity]>,
        radius: f32,
        k: f32,
        cl: &OpenCLManager,
    ) -> Vec<f32> {
        use std::sync::atomic::{AtomicBool, Ordering};
        static GPU_ENERGY_DISABLED: AtomicBool = AtomicBool::new(false);

        let n_pts = points.len();
        if n_pts == 0 {
            return Vec::new();
        }

        // Never certified (cl_compute::GpuKernel::cpu_only): the CPU sums in
        // spatial-index order and the kernel cannot, so the energies stay on
        // the CPU, bit-exact.
        if GPU_ENERGY_DISABLED.load(Ordering::Relaxed)
            || !cl.certifies(&[crate::cl_compute::GpuKernel::MorphoEnergy])
        {
            return self.energies_at_cpu(points, radius, k);
        }

        let mut all_entities_fallback;
        let entities = if let Some(s) = sources {
            s
        } else {
            all_entities_fallback = Vec::new();
            if let Some(ref index) = self.spatial_index {
                all_entities_fallback.extend_from_slice(index.entities());
            } else {
                for syn in &self.synapses {
                    all_entities_fallback.push(GridEntity {
                        pos: syn.post_site,
                        stimuli: syn.stimuli as f32,
                    });
                }
            }
            &all_entities_fallback
        };

        let n_sources = entities.len();
        if n_sources == 0 {
            return points
                .iter()
                .map(|&point| self.skull_energy_at(point))
                .collect();
        }

        let points_f4: Vec<[f32; 4]> = points.iter().map(|p| [p.x, p.y, p.z, 0.0]).collect();
        let src_sites_f4: Vec<[f32; 4]> = entities
            .iter()
            .map(|e| [e.pos.x, e.pos.y, e.pos.z, 0.0])
            .collect();
        let src_stimuli: Vec<f32> = entities.iter().map(|e| e.stimuli).collect();

        let r2 = radius * radius;

        let try_gpu = || -> Result<Vec<f32>, ClError> {
            let mut pt_buf = unsafe {
                Buffer::create(
                    &cl.context,
                    CL_MEM_READ_ONLY,
                    n_pts * std::mem::size_of::<[f32; 4]>(),
                    std::ptr::null_mut(),
                )?
            };
            let mut src_site_buf = unsafe {
                Buffer::create(
                    &cl.context,
                    CL_MEM_READ_ONLY,
                    n_sources * std::mem::size_of::<[f32; 4]>(),
                    std::ptr::null_mut(),
                )?
            };
            let mut src_stim_buf = unsafe {
                Buffer::create(
                    &cl.context,
                    CL_MEM_READ_ONLY,
                    n_sources * std::mem::size_of::<f32>(),
                    std::ptr::null_mut(),
                )?
            };
            let mut energy_buf = unsafe {
                Buffer::create(
                    &cl.context,
                    CL_MEM_READ_WRITE,
                    n_pts * std::mem::size_of::<f32>(),
                    std::ptr::null_mut(),
                )?
            };

            unsafe {
                cl.queue
                    .enqueue_write_buffer(&mut pt_buf, CL_TRUE, 0, &points_f4, &[])?;
                cl.queue
                    .enqueue_write_buffer(&mut src_site_buf, CL_TRUE, 0, &src_sites_f4, &[])?;
                cl.queue
                    .enqueue_write_buffer(&mut src_stim_buf, CL_TRUE, 0, &src_stimuli, &[])?;
            }

            unsafe {
                let kernel = cl.kernel_morpho_energy.lock().unwrap();
                let _ = ExecuteKernel::new(&kernel)
                    .set_arg(&pt_buf)
                    .set_arg(&src_site_buf)
                    .set_arg(&src_stim_buf)
                    .set_arg(&energy_buf)
                    .set_arg(&(n_sources as i32))
                    .set_arg(&r2)
                    .set_arg(&k)
                    .set_global_work_size(n_pts)
                    .enqueue_nd_range(&cl.queue)?;
            }

            let mut energies = vec![0.0f32; n_pts];
            unsafe {
                cl.queue
                    .enqueue_read_buffer(&mut energy_buf, CL_TRUE, 0, &mut energies, &[])?;
            }
            // The accelerator computes the indexed synaptic/entity field.  The
            // skull membrane is a separate analytic field, so add the same
            // contribution used by `energy_at` before publishing the staged
            // result.  This keeps GPU and CPU morphology semantics identical
            // even when ambient energy is enabled.
            for (energy, &point) in energies.iter_mut().zip(points) {
                *energy += self.skull_energy_at(point);
            }
            Ok(energies)
        };

        match try_gpu() {
            Ok(energies) => energies,
            Err(e) => {
                nm_log!(
                    "[warn] OpenCL morpho_energy failed: {:?}; falling back to CPU",
                    e
                );
                GPU_ENERGY_DISABLED.store(true, Ordering::Relaxed);
                self.energies_at_cpu(points, radius, k)
            }
        }
    }

    pub fn update_skull_membrane(&mut self, config: &crate::config::NetworkConfig, dt: f32) {
        let mut min_p = Point3 {
            x: f32::MAX,
            y: f32::MAX,
            z: f32::MAX,
        };
        let mut max_p = Point3 {
            x: f32::MIN,
            y: f32::MIN,
            z: f32::MIN,
        };
        let mut sum_p = Point3::default();
        let mut count = 0;

        let r_soma = 0.05f32;
        let mut process_soma = |s: &Soma| {
            // Expand AABB by soma radius so membrane wraps outer soma surface, not centers
            min_p.x = min_p.x.min(s.pos.x - r_soma);
            min_p.y = min_p.y.min(s.pos.y - r_soma);
            min_p.z = min_p.z.min(s.pos.z - r_soma);
            max_p.x = max_p.x.max(s.pos.x + r_soma);
            max_p.y = max_p.y.max(s.pos.y + r_soma);
            max_p.z = max_p.z.max(s.pos.z + r_soma);
            sum_p = sum_p.add(s.pos);
            count += 1;
        };

        // Tightly wrap around hidden neurons only.
        for layer in &self.somas {
            for s in layer {
                process_soma(s);
            }
        }

        let (target_center, target_radii, target_radius_scalar) = if count > 0 {
            let center = sum_p.mul(1.0 / count as f32);
            // Radii should cover both extremes relative to the center
            let hx = (max_p.x - center.x).max(center.x - min_p.x).max(0.001);
            let hy = (max_p.y - center.y).max(center.y - min_p.y).max(0.001);
            let hz = (max_p.z - center.z).max(center.z - min_p.z).max(0.001);

            // Looseness factor: start loose for tiny networks, tighten as neuron count grows
            // s(count): n<=16 -> ~1.6x slack; n>=2000 -> ~1.05x slack (near snug)
            let n = count as f32;
            let s_max = 1.6f32;
            let s_min = 1.05f32;
            let n0 = 16.0f32;
            let n1 = 2000.0f32;
            let t = ((n - n0) / (n1 - n0)).clamp(0.0, 1.0);
            let slack = s_max + (s_min - s_max) * t; // decreases with size

            // Density-based isotropic expansion (heuristic)
            let target_density = config.density_target.max(0.001);
            let volume_per_soma =
                (4.0f32 / 3.0) * std::f32::consts::PI * (r_soma * (r_soma * r_soma));
            let desired_volume = (count as f32) * volume_per_soma / target_density;
            let iso_r =
                libm::cbrtf((desired_volume / ((4.0f32 / 3.0) * std::f32::consts::PI)).max(1e-6))
                    * slack;

            // Per-axis radii: cover half-extent plus margin and at least isotropic density radius
            let base_margin = 0.15f32 * slack;
            // AABB already includes soma radius; only add base margin and isotropic density radius
            let rx = (hx + base_margin).max(iso_r);
            let ry = (hy + base_margin).max(iso_r);
            let rz = (hz + base_margin).max(iso_r);
            let scalar = rx.max(ry).max(rz);
            (center, (rx, ry, rz), scalar)
        } else {
            (Point3::default(), (0.25, 0.25, 0.25), 0.25)
        };

        // Apply PID control to smooth center and radii by operating on scalar and center
        let kp = config.skull_pid_kp;
        let ki = config.skull_pid_ki;
        let kd = config.skull_pid_kd;

        let current = self.skull_membrane.get_or_insert(SkullMembrane {
            center: target_center,
            radius: target_radius_scalar,
            radii: Some(target_radii),
            alpha_radius: None,
            energy_fluctuation: 0.05,
        });

        // 1. Center PID
        let err_c = target_center.sub(current.center);
        self.skull_center_integral = self.skull_center_integral.add(err_c.mul(dt));
        let der_c = err_c
            .sub(self.skull_center_prev_err)
            .mul(1.0 / dt.max(0.001));
        let output_c = err_c
            .mul(kp)
            .add(self.skull_center_integral.mul(ki))
            .add(der_c.mul(kd));
        current.center = current.center.add(output_c);
        self.skull_center_prev_err = err_c;

        // 2. Scalar radius PID (kept for backward compatibility/UI sizing); radii follow target directly
        let err_r = target_radius_scalar - current.radius;
        self.skull_radius_integral += err_r * dt;
        let der_r = (err_r - self.skull_radius_prev_err) / dt.max(0.001);
        let output_r = err_r * kp + self.skull_radius_integral * ki + der_r * kd;
        current.radius += output_r;
        current.radii = Some(target_radii);
        current.alpha_radius = Some((0.15f32 + 0.05).max(target_radius_scalar * 0.25)); // Heuristic alpha
        self.skull_radius_prev_err = err_r;

        // This is a growth-energy term, not a visual boundary animation.
        // The procedural compatibility model uses deterministic ambient energy.
        let ambient = config.aarnn_ambient_energy_level;
        current.energy_fluctuation = ambient;
    }

    /// Evolve morphology: grow towards energy, detect axon contact, and shrink inactive components.
    /// Without a runner's context: elimination allowed, every contact
    /// effective.
    ///
    /// Its parallel phases run on the calling thread's rayon pool. A network
    /// evolves through [`run_on_evolve_pool`] or [`spawn_on_evolve_pool`],
    /// on a pool of the pass's own, so they never take the threads the
    /// networks step on.
    pub fn evolve(
        &mut self,
        state: &mut EvolveState,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
        dt: f32,
        #[cfg(feature = "opencl")] _cl: Option<&Arc<OpenCLManager>>,
    ) -> EvolutionResult {
        self.evolve_with(
            state,
            config,
            is_aarnn,
            dt,
            &EvolveContext::default(),
            #[cfg(feature = "opencl")]
            _cl,
        )
    }

    /// [`Self::evolve`] with the runner's view of the network: whether the
    /// development stage allows elimination, and which contacts carry no
    /// weight.
    pub fn evolve_with(
        &mut self,
        state: &mut EvolveState,
        config: &crate::config::NetworkConfig,
        is_aarnn: bool,
        dt: f32,
        ctx: &EvolveContext,
        #[cfg(feature = "opencl")] _cl: Option<&Arc<OpenCLManager>>,
    ) -> EvolutionResult {
        #[cfg(all(test, feature = "parallel"))]
        evolve_probe::record(dt);
        let should_log = state.calls % 100 == 99;
        state.calls = state.calls.wrapping_add(1);
        let is_trace = std::env::var("NM_TRACE").is_ok();
        let mut stats = MorphoStats::default();
        let mut phase_start = std::time::Instant::now();

        observe_time!("morphology/evolve");
        let mut res = EvolutionResult::default();
        if !config.morpho_growth_enabled {
            return res;
        }

        #[inline(always)]
        fn pack_neuron_pair(l1: isize, i1: usize, l2: isize, i2: usize) -> u64 {
            let p1 = (((l1 + 1) as u64 & 0xF) << 28) | (i1 as u64 & 0x0FFFFFFF);
            let p2 = (((l2 + 1) as u64 & 0xF) << 28) | (i2 as u64 & 0x0FFFFFFF);
            (p1 << 32) | p2
        }

        let (t_ema, t_dev, t_skip, t_cap) = if is_aarnn {
            let tuning = state.tuning;
            (tuning.ema, tuning.dev, tuning.skip_bias, tuning.cap_scale)
        } else {
            (0.0, 0.0, 1.0, 1.0)
        };
        // Ambient energy baseline used throughout this function
        let ambient: f32 = config.aarnn_ambient_energy_level.max(0.001);

        let num_layers = self.dendrites.len();

        let (in_l, out_l) = morphology_io_layers(config, is_aarnn, num_layers);

        let mut total_neurons = 0usize;
        let mut per_neuron_seg_cap = 0usize;
        let mut max_sample_segments = 0usize;
        let mut small_net_axon_by_neuron: Vec<Vec<(isize, usize, usize)>> = Vec::new();
        let mut contact_check_budget: Option<usize> = None;

        // 0. Spatial Awareness & Density Control (moved to end of evolve to avoid biasing contact/migration decisions)
        // self.apply_spatial_forces(config, is_aarnn, dt);
        // self.update_skull_membrane(config, dt);

        let decay_base = if config.component_decay_rate < 0.1 {
            if is_trace && should_log {
                nm_log!(
                    "[trace] WARNING: component_decay_rate ({:.6}) is very low, connections will prune almost immediately. Consider values > 0.9",
                    config.component_decay_rate
                );
            }
            config.component_decay_rate
        } else {
            config.component_decay_rate
        };
        let decay = libm::powf(decay_base, dt);
        if is_trace && should_log {
            nm_log!(
                "[trace] morphology evolve: dt={:.2}ms, decay_base={:.6}, decay_factor={:.6}, aarnn={}",
                dt,
                decay_base,
                decay,
                is_aarnn
            );
        }
        let sprout_p = config.dendrite_sprout_prob * dt;
        let attraction_r = config.energy_attraction_radius;
        let kernel_k = config.energy_kernel_k;
        let contact_dist = config.axon_contact_dist;

        // 1. Component Shrinkage & Pruning
        // First rebuild the grid to get accurate energy readings for stimuli update
        self.populate_grid(attraction_r);

        // Update stimuli based on quadratic energy field and decay
        let break_threshold = config.component_pruning_threshold;
        let consolidation = config.synaptic_consolidation_factor;
        let syn_tau_ms = config.synapse_stimuli_tau_ms;
        if !(syn_tau_ms.is_finite() && syn_tau_ms > 0.0) {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                nm_err!(
                    "[warn] synapse_stimuli_tau_ms = {syn_tau_ms}: contact maintenance traces do not \
                     decay, so no synapse is ever eliminated"
                );
            }
        }
        // Elapsed time the contact traces decay over on this call: none until
        // enough has gathered for f32 to represent the decrement.
        let syn_decay_ms = state.synapse_decay_due(dt, syn_tau_ms);

        // Attempt batched energy evaluation on GPU for stimuli updates
        #[cfg_attr(not(feature = "opencl"), allow(unused_mut))]
        let mut stimuli_updated_via_gpu = false;
        #[cfg(feature = "opencl")]
        if let Some(cl) = _cl {
            // Build list of points requiring energy evaluation in the same order we will apply updates
            let mut pts: Vec<Point3> = Vec::new();
            pts.reserve(
                self.synapses.len()
                    + self
                        .sensory_axons
                        .iter()
                        .map(|a| a.segments.len())
                        .sum::<usize>()
                    + self
                        .output_axons
                        .iter()
                        .map(|a| a.segments.len())
                        .sum::<usize>()
                    + self
                        .axons
                        .iter()
                        .map(|layer| layer.iter().map(|a| a.segments.len()).sum::<usize>())
                        .sum::<usize>()
                    + self
                        .sensory_dendrites
                        .iter()
                        .map(|d| d.tree.branches.len())
                        .sum::<usize>()
                    + self
                        .output_dendrites
                        .iter()
                        .map(|d| d.tree.branches.len())
                        .sum::<usize>()
                    + self
                        .dendrites
                        .iter()
                        .map(|layer| layer.iter().map(|d| d.tree.branches.len()).sum::<usize>())
                        .sum::<usize>(),
            );

            // Offsets
            let off_syn = pts.len();
            for s in &self.synapses {
                pts.push(s.post_site);
            }
            let off_ax_s = pts.len();
            for ax in &self.sensory_axons {
                for seg in &ax.segments {
                    pts.push(seg.to);
                }
            }
            let off_ax_o = pts.len();
            for ax in &self.output_axons {
                for seg in &ax.segments {
                    pts.push(seg.to);
                }
            }
            let mut off_ax_h: Vec<usize> = Vec::with_capacity(self.axons.len());
            for l in 0..self.axons.len() {
                off_ax_h.push(pts.len());
                for ax in &self.axons[l] {
                    for seg in &ax.segments {
                        pts.push(seg.to);
                    }
                }
            }
            let off_den_s = pts.len();
            for den in &self.sensory_dendrites {
                for seg in &den.tree.branches {
                    pts.push(seg.from);
                }
            }
            let off_den_o = pts.len();
            for den in &self.output_dendrites {
                for seg in &den.tree.branches {
                    pts.push(seg.from);
                }
            }
            let mut off_den_h: Vec<usize> = Vec::with_capacity(self.dendrites.len());
            for l in 0..self.dendrites.len() {
                off_den_h.push(pts.len());
                for den in &self.dendrites[l] {
                    for seg in &den.tree.branches {
                        pts.push(seg.from);
                    }
                }
            }

            // Build sources list from current spatial index (already populated)
            let mut sources_buf: Option<Vec<GridEntity>> = None;
            if let Some(ref index) = self.spatial_index {
                sources_buf = Some(index.entities().to_vec());
            }
            let src_slice = sources_buf.as_ref().map(|v| v.as_slice());

            // Compute
            let energies = self.energies_at_gpu(&pts, src_slice, attraction_r, kernel_k, cl);

            // Apply updates using energies
            if let Some(syn_dt) = syn_decay_ms {
                for (syn, &e) in self.synapses.iter_mut().zip(&energies[off_syn..]) {
                    syn.stimuli =
                        synapse_stimuli_after(syn.stimuli, e, syn_dt, syn_tau_ms, consolidation);
                }
            }
            let mut i = off_ax_s;
            for ax in &mut self.sensory_axons {
                for seg in &mut ax.segments {
                    let e = energies[i];
                    i += 1;
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            let mut i2 = off_ax_o;
            for ax in &mut self.output_axons {
                for seg in &mut ax.segments {
                    let e = energies[i2];
                    i2 += 1;
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            for (l, off) in off_ax_h.iter().enumerate() {
                let mut k = *off;
                for ax in &mut self.axons[l] {
                    for seg in &mut ax.segments {
                        let e = energies[k];
                        k += 1;
                        let energy_factor = (0.9 + e * 0.2).min(1.05);
                        let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                        seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                    }
                }
            }
            let mut j = off_den_s;
            for den in &mut self.sensory_dendrites {
                for seg in &mut den.tree.branches {
                    let e = energies[j];
                    j += 1;
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            let mut j2 = off_den_o;
            for den in &mut self.output_dendrites {
                for seg in &mut den.tree.branches {
                    let e = energies[j2];
                    j2 += 1;
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            for (l, off) in off_den_h.iter().enumerate() {
                let mut k = *off;
                for den in &mut self.dendrites[l] {
                    for seg in &mut den.tree.branches {
                        let e = energies[k];
                        k += 1;
                        let energy_factor = (0.9 + e * 0.2).min(1.05);
                        let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                        seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                    }
                }
            }

            stimuli_updated_via_gpu = true;
        }

        if !stimuli_updated_via_gpu {
            // A. Synapses
            // Synaptic contacts decay with their own time constant (hours,
            // `synapse_stimuli_tau_ms`). Arbor segments and somas keep the
            // per-ms `component_decay_rate` below: a segment that carries a
            // contact is never pruned (synaptotropic growth: synapses
            // stabilise the branches they sit on; Niell, Meyer & Smith 2004,
            // Nat Neurosci 7:254, doi:10.1038/nn1191), so their decay does
            // not remove synapses.
            if let Some(syn_dt) = syn_decay_ms {
                #[cfg(feature = "parallel")]
                let syn_energies: Vec<f32> = self
                    .synapses
                    .par_iter()
                    .map(|s| self.energy_at(s.post_site, attraction_r, kernel_k))
                    .collect();
                #[cfg(not(feature = "parallel"))]
                let syn_energies: Vec<f32> = self
                    .synapses
                    .iter()
                    .map(|s| self.energy_at(s.post_site, attraction_r, kernel_k))
                    .collect();
                for (syn, e) in self.synapses.iter_mut().zip(syn_energies) {
                    syn.stimuli =
                        synapse_stimuli_after(syn.stimuli, e, syn_dt, syn_tau_ms, consolidation);
                }
            }

            // B. Axons (sensory, output, hidden)
            #[cfg(feature = "parallel")]
            let axon_energies_s: Vec<Vec<f32>> = self
                .sensory_axons
                .par_iter()
                .map(|ax| {
                    ax.segments
                        .iter()
                        .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            #[cfg(not(feature = "parallel"))]
            let axon_energies_s: Vec<Vec<f32>> = self
                .sensory_axons
                .iter()
                .map(|ax| {
                    ax.segments
                        .iter()
                        .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            for (ax, energies) in self.sensory_axons.iter_mut().zip(axon_energies_s) {
                for (seg, e) in ax.segments.iter_mut().zip(energies) {
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            #[cfg(feature = "parallel")]
            let axon_energies_o: Vec<Vec<f32>> = self
                .output_axons
                .par_iter()
                .map(|ax| {
                    ax.segments
                        .iter()
                        .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            #[cfg(not(feature = "parallel"))]
            let axon_energies_o: Vec<Vec<f32>> = self
                .output_axons
                .iter()
                .map(|ax| {
                    ax.segments
                        .iter()
                        .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            for (ax, energies) in self.output_axons.iter_mut().zip(axon_energies_o) {
                for (seg, e) in ax.segments.iter_mut().zip(energies) {
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            for l in 0..self.axons.len() {
                #[cfg(feature = "parallel")]
                let axon_energies_h: Vec<Vec<f32>> = self.axons[l]
                    .par_iter()
                    .map(|ax| {
                        ax.segments
                            .iter()
                            .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                            .collect()
                    })
                    .collect();
                #[cfg(not(feature = "parallel"))]
                let axon_energies_h: Vec<Vec<f32>> = self.axons[l]
                    .iter()
                    .map(|ax| {
                        ax.segments
                            .iter()
                            .map(|seg| self.energy_at(seg.to, attraction_r, kernel_k))
                            .collect()
                    })
                    .collect();
                for (ax, energies) in self.axons[l].iter_mut().zip(axon_energies_h) {
                    for (seg, e) in ax.segments.iter_mut().zip(energies) {
                        let energy_factor = (0.9 + e * 0.2).min(1.05);
                        let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                        seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                    }
                }
            }

            // C. Dendrites (sensory, output, hidden)
            #[cfg(feature = "parallel")]
            let dend_energies_s: Vec<Vec<f32>> = self
                .sensory_dendrites
                .par_iter()
                .map(|den| {
                    den.tree
                        .branches
                        .iter()
                        .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            #[cfg(not(feature = "parallel"))]
            let dend_energies_s: Vec<Vec<f32>> = self
                .sensory_dendrites
                .iter()
                .map(|den| {
                    den.tree
                        .branches
                        .iter()
                        .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            for (den, energies) in self.sensory_dendrites.iter_mut().zip(dend_energies_s) {
                for (seg, e) in den.tree.branches.iter_mut().zip(energies) {
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            #[cfg(feature = "parallel")]
            let dend_energies_o: Vec<Vec<f32>> = self
                .output_dendrites
                .par_iter()
                .map(|den| {
                    den.tree
                        .branches
                        .iter()
                        .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            #[cfg(not(feature = "parallel"))]
            let dend_energies_o: Vec<Vec<f32>> = self
                .output_dendrites
                .iter()
                .map(|den| {
                    den.tree
                        .branches
                        .iter()
                        .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                        .collect()
                })
                .collect();
            for (den, energies) in self.output_dendrites.iter_mut().zip(dend_energies_o) {
                for (seg, e) in den.tree.branches.iter_mut().zip(energies) {
                    let energy_factor = (0.9 + e * 0.2).min(1.05);
                    let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                    seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                }
            }
            for l in 0..self.dendrites.len() {
                #[cfg(feature = "parallel")]
                let dend_energies_h: Vec<Vec<f32>> = self.dendrites[l]
                    .par_iter()
                    .map(|den| {
                        den.tree
                            .branches
                            .iter()
                            .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                            .collect()
                    })
                    .collect();
                #[cfg(not(feature = "parallel"))]
                let dend_energies_h: Vec<Vec<f32>> = self.dendrites[l]
                    .iter()
                    .map(|den| {
                        den.tree
                            .branches
                            .iter()
                            .map(|seg| self.energy_at(seg.from, attraction_r, kernel_k))
                            .collect()
                    })
                    .collect();
                for (den, energies) in self.dendrites[l].iter_mut().zip(dend_energies_h) {
                    for (seg, e) in den.tree.branches.iter_mut().zip(energies) {
                        let energy_factor = (0.9 + e * 0.2).min(1.05);
                        let eff_decay = decay + (1.0 - decay) * seg.stimuli * consolidation;
                        seg.stimuli = (seg.stimuli * energy_factor * eff_decay).min(1.0);
                    }
                }
            }
        } // end CPU stimuli update fallback

        // D. Somas (sensory, output, hidden)
        for layer in &mut self.somas {
            for soma in layer {
                soma.stimuli = (soma.stimuli * decay).clamp(0.1, 1.0);
            }
        }
        for soma in &mut self.sensory_somas {
            soma.stimuli = (soma.stimuli * decay).clamp(0.1, 1.0);
        }
        for soma in &mut self.output_somas {
            soma.stimuli = (soma.stimuli * decay).clamp(0.1, 1.0);
        }

        crate::obs::Metrics::global()
            .record("morphology/evolve/grid_energy", phase_start.elapsed());
        phase_start = std::time::Instant::now();

        // Identify broken synapses: none before the refinement stage, and
        // never a cell's last effective afferent contact.
        let effective_before: Vec<bool> = (0..self.synapses.len())
            .map(|i| !ctx.ineffective.get(i).copied().unwrap_or(false))
            .collect();
        let breaking = synapse_elimination_mask(
            &self.synapses,
            &effective_before,
            break_threshold,
            ctx.synapse_elimination_allowed,
        );
        // Effectiveness of the surviving contacts, aligned with
        // `self.synapses` after the retain (contacts added later on this call
        // are effective: the runner gives their pairs a weight).
        let mut synapse_effective: Vec<bool> = Vec::with_capacity(self.synapses.len());
        let mut old_idx = 0;
        let mut new_idx = 0;
        let mut old_to_new = vec![None; self.synapses.len()];

        self.synapses.retain(|syn| {
            let keep = !breaking[old_idx];
            if keep {
                old_to_new[old_idx] = Some(new_idx);
                synapse_effective.push(effective_before[old_idx]);
                new_idx += 1;
            } else {
                if is_trace {
                    let pre_name = if syn.pre_layer() == -1 {
                        "sensory".to_string()
                    } else {
                        format!("hidden {}", syn.pre_layer())
                    };
                    let post_name = if syn.post_layer() == -1 {
                        "sensory".to_string()
                    } else if (syn.post_layer() as usize) == num_layers {
                        "output".to_string()
                    } else {
                        format!("hidden {}", syn.post_layer())
                    };
                    nm_log!(
                        "[trace] synapse pruned: {}:{} -> {}:{} - stimuli {:.4} < {:.4}",
                        pre_name,
                        syn.pre_id(),
                        post_name,
                        syn.post_id(),
                        syn.stimuli,
                        break_threshold
                    );
                }
                res.broken_connections.push((
                    syn.pre_layer(),
                    syn.pre_id(),
                    syn.post_layer(),
                    syn.post_id(),
                ));
                res.eliminated.push(old_idx);
                observe_hit!("morphology/synapse_pruned");
            }
            old_idx += 1;
            keep
        });

        // Prune Axon segments (bottom-up)
        // A segment is pruned if it loses its bouton, or if it is a leaf with low stimuli.
        // Shrinkage continues to parent if parent also has no bouton.
        let mut layers_axons_prune = vec![&mut self.sensory_axons, &mut self.output_axons];
        layers_axons_prune.extend(self.axons.iter_mut());
        for layer in layers_axons_prune {
            for axon in layer {
                let segment_count = axon.segments.len();
                let mut to_remove = vec![false; segment_count];
                let mut active_children = vec![0usize; segment_count];
                for seg in &axon.segments {
                    if let Some(parent) = seg.parent_idx.filter(|&p| p < segment_count) {
                        active_children[parent] += 1;
                    }
                }
                let original_children = active_children.clone();

                // The previous implementation repeatedly scanned every child
                // list and used a HashSet for each pass.  A queue plus child
                // counts preserves the same upward-pruning rule in linear time
                // while keeping the original stable segment order.
                let mut pending = std::collections::VecDeque::with_capacity(segment_count);
                pending.extend(0..segment_count);
                while let Some(i) = pending.pop_front() {
                    if to_remove[i] {
                        continue;
                    }
                    let seg = &axon.segments[i];

                    // Root of trunk is protected.
                    if seg.is_trunk && seg.parent_idx.is_none() {
                        continue;
                    }

                    let has_bouton = seg
                        .syn_index
                        .map(|syn_idx| old_to_new[syn_idx].is_some())
                        .unwrap_or(false);
                    let lost_bouton = seg.syn_index.is_some() && !has_bouton;
                    let is_original_leaf = original_children[i] == 0;

                    // Pruning triggers:
                    // - Just lost bouton
                    // - Is a leaf with low stimuli (failed to find contact)
                    // - Was a parent but all children are pruned
                    if !has_bouton
                        && (lost_bouton
                            || (active_children[i] == 0
                                && (seg.stimuli < break_threshold || !is_original_leaf)))
                    {
                        to_remove[i] = true;
                        if let Some(parent) = seg.parent_idx.filter(|&p| p < segment_count) {
                            active_children[parent] = active_children[parent].saturating_sub(1);
                            pending.push_back(parent);
                        }
                    }
                }

                if to_remove.iter().any(|removed| *removed) {
                    let mut new_segs = Vec::new();
                    let mut seg_old_to_new = vec![None; segment_count];
                    for (i, seg) in axon.segments.drain(..).enumerate() {
                        if !to_remove[i] {
                            seg_old_to_new[i] = Some(new_segs.len());
                            new_segs.push(seg);
                        }
                    }
                    for seg in &mut new_segs {
                        if let Some(pidx) = seg.parent_idx {
                            seg.parent_idx = seg_old_to_new.get(pidx).copied().flatten();
                        }
                    }
                    axon.segments = new_segs;
                }
            }
        }

        // Prune Dendrite segments (bottom-up)
        let mut layers_dends_prune = vec![&mut self.sensory_dendrites, &mut self.output_dendrites];
        layers_dends_prune.extend(self.dendrites.iter_mut());
        for layer in layers_dends_prune {
            for dend in layer {
                let segment_count = dend.tree.branches.len();
                let mut to_remove = vec![false; segment_count];
                let mut active_children = vec![0usize; segment_count];
                for seg in &dend.tree.branches {
                    if let Some(parent) = seg.parent_idx.filter(|&p| p < segment_count) {
                        active_children[parent] += 1;
                    }
                }
                let original_children = active_children.clone();
                let mut pending = std::collections::VecDeque::with_capacity(segment_count);
                pending.extend(0..segment_count);
                while let Some(i) = pending.pop_front() {
                    if to_remove[i] {
                        continue;
                    }
                    let seg = &dend.tree.branches[i];
                    if seg.is_trunk && seg.parent_idx.is_none() {
                        continue;
                    }

                    let has_bouton = seg
                        .syn_index
                        .map(|syn_idx| old_to_new[syn_idx].is_some())
                        .unwrap_or(false);
                    let lost_bouton = seg.syn_index.is_some() && !has_bouton;
                    let is_original_leaf = original_children[i] == 0;
                    if !has_bouton
                        && (lost_bouton
                            || (active_children[i] == 0
                                && (seg.stimuli < break_threshold || !is_original_leaf)))
                    {
                        to_remove[i] = true;
                        if let Some(parent) = seg.parent_idx.filter(|&p| p < segment_count) {
                            active_children[parent] = active_children[parent].saturating_sub(1);
                            pending.push_back(parent);
                        }
                    }
                }

                if to_remove.iter().any(|removed| *removed) {
                    let mut new_segs = Vec::new();
                    let mut seg_old_to_new = vec![None; segment_count];
                    for (i, seg) in dend.tree.branches.drain(..).enumerate() {
                        if !to_remove[i] {
                            seg_old_to_new[i] = Some(new_segs.len());
                            new_segs.push(seg);
                        }
                    }
                    for seg in &mut new_segs {
                        if let Some(pidx) = seg.parent_idx {
                            seg.parent_idx = seg_old_to_new.get(pidx).copied().flatten();
                        }
                    }
                    dend.tree.branches = new_segs;
                }
            }
        }

        // Update syn_index in all remaining segments and reciprocal indices in synapses to avoid stale indices
        for layer_idx in -1..=(self.axons.len() as isize) {
            let layer = if layer_idx == -1 {
                &mut self.sensory_axons
            } else if layer_idx == self.axons.len() as isize {
                &mut self.output_axons
            } else {
                &mut self.axons[layer_idx as usize]
            };
            for (_j, axon) in layer.iter_mut().enumerate() {
                for (asi, seg) in axon.segments.iter_mut().enumerate() {
                    if let Some(idx) = seg.syn_index {
                        if let Some(real_si) = old_to_new[idx] {
                            seg.syn_index = Some(real_si);
                            self.synapses[real_si].set_axon_seg_idx(Some(asi));
                        } else {
                            seg.syn_index = None;
                        }
                    }
                }
            }
        }
        for layer_idx in -1..=(self.dendrites.len() as isize) {
            let layer = if layer_idx == -1 {
                &mut self.sensory_dendrites
            } else if layer_idx == self.dendrites.len() as isize {
                &mut self.output_dendrites
            } else {
                &mut self.dendrites[layer_idx as usize]
            };
            for (_j, dendrite) in layer.iter_mut().enumerate() {
                for (dsi, seg) in dendrite.tree.branches.iter_mut().enumerate() {
                    if let Some(idx) = seg.syn_index {
                        if let Some(real_si) = old_to_new[idx] {
                            seg.syn_index = Some(real_si);
                            self.synapses[real_si].set_dend_seg_idx(Some(dsi));
                        } else {
                            seg.syn_index = None;
                        }
                    }
                }
            }
        }

        crate::obs::Metrics::global().record("morphology/evolve/pruning", phase_start.elapsed());
        phase_start = std::time::Instant::now();

        // Re-rebuild spatial grid for energy_at queries in growth loop
        self.populate_grid(attraction_r);

        // Pre-build existence set for fast contact detection
        let mut pair_counts: FastHashMap<u64, usize> = FastHashMap::default();
        for syn in &self.synapses {
            let key = pack_neuron_pair(
                syn.pre_layer(),
                syn.pre_id(),
                syn.post_layer(),
                syn.post_id(),
            );
            *pair_counts.entry(key).or_insert(0) += 1;
        }
        // Keep final insertion deduplication O(1). `pair_counts` is also
        // updated by exploratory contact/migration logic, so use a separate
        // set for the endpoint pairs that have actually been accepted into
        // `self.synapses`.
        let mut accepted_pairs: FastHashMap<u64, ()> =
            pair_counts.keys().copied().map(|key| (key, ())).collect();
        let mut pair_cap: usize = 1;

        // Track sensory connection counts to enforce the 6-connection limit
        let mut sensory_conn_counts = vec![0usize; config.num_sensory_neurons];
        let mut sensory_syn_indices = vec![Vec::<usize>::new(); config.num_sensory_neurons];
        let mut output_conn_counts = vec![0usize; config.num_output_neurons];
        let mut output_syn_indices = vec![Vec::<usize>::new(); config.num_output_neurons];

        for (si, syn) in self.synapses.iter().enumerate() {
            if syn.pre_layer() == -1 && syn.pre_id() < sensory_conn_counts.len() {
                sensory_conn_counts[syn.pre_id()] += 1;
                sensory_syn_indices[syn.pre_id()].push(si);
            }
            if syn.post_layer() == num_layers as isize && syn.post_id() < output_conn_counts.len() {
                output_conn_counts[syn.post_id()] += 1;
                output_syn_indices[syn.post_id()].push(si);
            }
        }

        // AARNN: cap connections per neuron and bias 75% toward closest neighbors.
        let mut max_conn_per_neuron = usize::MAX;
        let mut close_neighbor_target = 0usize;
        let mut close_neighbors: Vec<Vec<usize>> = Vec::new();
        let mut conn_counts: Vec<usize> = Vec::new();
        let mut close_conn_counts: Vec<usize> = Vec::new();
        let mut neuron_index_sensory: Vec<usize> = Vec::new();
        let mut neuron_index_hidden: Vec<Vec<usize>> = Vec::new();
        let mut neuron_index_output: Vec<usize> = Vec::new();
        let mut neuron_positions: Vec<Point3> = Vec::new();
        let mut neuron_ref_by_index: Vec<(isize, usize)> = Vec::new();
        let mut connected_pre_by_post: Vec<FastHashMap<usize, usize>> = Vec::new();
        let is_close_neighbor =
            |list: &[usize], other: usize| -> bool { list.binary_search(&other).is_ok() };

        if is_aarnn {
            neuron_index_sensory = vec![usize::MAX; self.sensory_somas.len()];

            for (i, soma) in self.sensory_somas.iter().enumerate() {
                neuron_index_sensory[i] = neuron_positions.len();
                neuron_positions.push(soma.pos);
                neuron_ref_by_index.push((-1, i));
            }
            neuron_index_hidden = Vec::with_capacity(self.somas.len());
            for layer in &self.somas {
                let mut idxs = Vec::with_capacity(layer.len());
                for soma in layer {
                    idxs.push(neuron_positions.len());
                    neuron_positions.push(soma.pos);
                    neuron_ref_by_index.push((soma.layer as isize, soma.id));
                }
                neuron_index_hidden.push(idxs);
            }
            neuron_index_output = vec![usize::MAX; self.output_somas.len()];
            for (i, soma) in self.output_somas.iter().enumerate() {
                neuron_index_output[i] = neuron_positions.len();
                neuron_positions.push(soma.pos);
                neuron_ref_by_index.push((num_layers as isize, i));
            }
        }

        let index_of = |layer: isize, id: usize| -> Option<usize> {
            if layer == -1 {
                neuron_index_sensory.get(id).copied()
            } else if layer == num_layers as isize {
                neuron_index_output.get(id).copied()
            } else {
                neuron_index_hidden
                    .get(layer as usize)
                    .and_then(|layer_ids| layer_ids.get(id).copied())
            }
        };

        if is_aarnn {
            total_neurons = neuron_positions.len();
            if total_neurons > 0 {
                let base = (total_neurons * total_neurons).max(1);
                contact_check_budget = Some((base * 40).clamp(200, 8000));
                per_neuron_seg_cap =
                    (8.0 + libm::logf(total_neurons as f32).max(1.0) * 6.0).round() as usize;
                per_neuron_seg_cap = per_neuron_seg_cap.clamp(8, 64);
                max_sample_segments = (total_neurons.saturating_mul(8)).clamp(256, 8192);
                pair_cap = (2.0 + libm::logf(total_neurons as f32).max(1.0))
                    .round()
                    .clamp(1.0, 4.0) as usize;
                small_net_axon_by_neuron = vec![Vec::new(); total_neurons.max(1)];
                connected_pre_by_post = vec![FastHashMap::default(); total_neurons.max(1)];
                for syn in &self.synapses {
                    if let (Some(pre_i), Some(post_i)) = (
                        index_of(syn.pre_layer(), syn.pre_id()),
                        index_of(syn.post_layer(), syn.post_id()),
                    ) {
                        let entry = connected_pre_by_post[post_i].entry(pre_i).or_insert(0);
                        *entry += 1;
                    }
                }
            }
            if total_neurons > 1 {
                // Use proximity_degree_cap if set, otherwise fallback to a percentage of neurons
                max_conn_per_neuron = if config.proximity_degree_cap > 0 {
                    config.proximity_degree_cap
                } else {
                    ((total_neurons as f32) * 0.80 + 2.0).ceil() as usize
                };
                max_conn_per_neuron = max_conn_per_neuron.max(2);
                let max_cap = total_neurons.saturating_sub(1).saturating_mul(2);
                if max_cap > 0 {
                    max_conn_per_neuron = max_conn_per_neuron.min(max_cap);
                }
                close_neighbor_target = ((max_conn_per_neuron as f32) * 0.75).ceil() as usize;
                close_neighbor_target = close_neighbor_target.min(total_neurons.saturating_sub(1));
            } else {
                max_conn_per_neuron = 0;
                close_neighbor_target = 0;
            }

            close_neighbors = vec![Vec::new(); total_neurons];
            if close_neighbor_target > 0 {
                for i in 0..total_neurons {
                    let mut distances: Vec<(usize, f32)> = (0..total_neurons)
                        .filter(|&j| j != i)
                        .map(|j| (j, neuron_positions[i].dist(neuron_positions[j])))
                        .collect();
                    distances
                        .sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
                    let mut neighbors: Vec<usize> = distances
                        .into_iter()
                        .take(close_neighbor_target)
                        .map(|(j, _)| j)
                        .collect();
                    neighbors.sort_unstable();
                    close_neighbors[i] = neighbors;
                }
            }

            conn_counts = vec![0usize; total_neurons];
            close_conn_counts = vec![0usize; total_neurons];

            for syn in &self.synapses {
                let pre_idx = if syn.pre_layer() == -1 {
                    neuron_index_sensory.get(syn.pre_id()).copied()
                } else if syn.pre_layer() == num_layers as isize {
                    neuron_index_output.get(syn.pre_id()).copied()
                } else {
                    neuron_index_hidden
                        .get(syn.pre_layer() as usize)
                        .and_then(|layer| layer.get(syn.pre_id()).copied())
                };
                let post_idx = if syn.post_layer() == -1 {
                    neuron_index_sensory.get(syn.post_id()).copied()
                } else if syn.post_layer() == num_layers as isize {
                    neuron_index_output.get(syn.post_id()).copied()
                } else {
                    neuron_index_hidden
                        .get(syn.post_layer() as usize)
                        .and_then(|layer| layer.get(syn.post_id()).copied())
                };
                if let (Some(pre_i), Some(post_i)) = (pre_idx, post_idx) {
                    conn_counts[pre_i] += 1;
                    conn_counts[post_i] += 1;
                    if close_neighbor_target > 0 {
                        if is_close_neighbor(&close_neighbors[pre_i], post_i) {
                            close_conn_counts[pre_i] += 1;
                        }
                        if is_close_neighbor(&close_neighbors[post_i], pre_i) {
                            close_conn_counts[post_i] += 1;
                        }
                    }
                }
            }
        }
        let mean_conn = if total_neurons > 0 {
            conn_counts.iter().sum::<usize>() as f32 / total_neurons as f32
        } else {
            0.0
        };
        let target_conn = if max_conn_per_neuron > 0 {
            mean_conn.clamp(1.0, (max_conn_per_neuron as f32) * 0.85)
        } else {
            mean_conn.max(1.0)
        };
        if is_aarnn && max_conn_per_neuron > 0 {
            let max_conn_f = max_conn_per_neuron as f32;
            let sparsity = ((max_conn_f - mean_conn) / max_conn_f).clamp(0.0, 1.0);
            pair_cap = ((pair_cap as f32) * (1.0 + 0.8 * sparsity))
                .round()
                .clamp(1.0, 6.0) as usize;
        }

        // 2. Growth & Seeking: Tiered rates and whole-length dendritic growth
        let num_layers = self.dendrites.len();
        let _trunk_rate = config.trunk_growth_rate * dt;
        let _branch_rate = config.branch_growth_rate * dt;
        let bouton_rate = config.bouton_growth_rate * dt;

        let mut synapse_pos_updates = Vec::new();
        let soma_centroid = |somas: &[Soma]| -> Point3 {
            if somas.is_empty() {
                return Point3::default();
            }
            let mut acc = Point3::default();
            for s in somas {
                acc = acc.add(s.pos);
            }
            acc.mul(1.0 / somas.len() as f32)
        };
        let layer_centers: Vec<Point3> = self
            .somas
            .iter()
            .map(|layer| soma_centroid(layer))
            .collect();
        let sensory_center = soma_centroid(&self.sensory_somas);
        let output_center = soma_centroid(&self.output_somas);
        let has_sensory = !self.sensory_somas.is_empty();
        let has_output = !self.output_somas.is_empty();
        let preferred_growth_dir =
            |layer_idx: isize, soma_pos: Point3, is_dendrite: bool| -> Point3 {
                if !is_aarnn {
                    return Point3::default();
                }
                let mut target = Point3::default();
                let mut weight = 0.0f32;

                if is_dendrite {
                    if layer_idx == num_layers as isize {
                        if out_l < layer_centers.len() {
                            target = target.add(layer_centers[out_l].mul(1.3));
                            weight += 1.3;
                        }
                    } else if layer_idx == -1 {
                        if in_l < layer_centers.len() {
                            target = target.add(layer_centers[in_l].mul(1.1));
                            weight += 1.1;
                        }
                    } else if layer_idx >= 0 {
                        let l = layer_idx as usize;
                        if l > 0 && (l - 1) < layer_centers.len() {
                            target = target.add(layer_centers[l - 1]);
                            weight += 1.0;
                        }
                        if l == in_l && has_sensory {
                            target = target.add(sensory_center.mul(1.4));
                            weight += 1.4;
                        }
                        if (l + 1) < layer_centers.len() {
                            target = target.add(layer_centers[l + 1].mul(0.35));
                            weight += 0.35;
                        }
                    }
                } else {
                    if layer_idx == -1 {
                        if in_l < layer_centers.len() {
                            target = target.add(layer_centers[in_l].mul(1.4));
                            weight += 1.4;
                        }
                    } else if layer_idx >= 0 {
                        let l = layer_idx as usize;
                        if (l + 1) < layer_centers.len() {
                            target = target.add(layer_centers[l + 1]);
                            weight += 1.0;
                        }
                        if l == out_l && has_output {
                            target = target.add(output_center.mul(1.3));
                            weight += 1.3;
                        }
                        if weight <= 0.0 && has_output {
                            target = target.add(output_center);
                            weight += 1.0;
                        }
                    }
                }

                if weight <= 0.0 {
                    return Point3::default();
                }
                target.mul(1.0 / weight).sub(soma_pos).normalize()
            };

        for l in 0..num_layers {
            let soma_layer = &self.somas[l];

            #[cfg(feature = "parallel")]
            let neuron_results: Vec<(
                usize,
                Vec<DendSeg>,
                Vec<AxonSeg>,
                Vec<(usize, Point3, bool)>,
            )> = self.dendrites[l]
                .par_iter()
                .zip(self.axons[l].par_iter())
                .enumerate()
                .map(|(j, (dendrite, axon))| {
                    let soma = &soma_layer[j];
                    let mut local_trunk_rate = config.trunk_growth_rate;
                    let mut local_branch_rate = config.branch_growth_rate;
                    if let Some(tname) = &soma.type_name {
                        if let Some(ntype) = config.neuron_types.iter().find(|t| &t.name == tname) {
                            let factor = growth_gain_factor(config, ntype.bio_params.synaptic_gain);
                            local_trunk_rate *= factor;
                            local_branch_rate *= factor;
                        }
                    }
                    let trunk_rate = (local_trunk_rate * dt).clamp(0.0, 1.0);
                    let branch_rate = local_branch_rate * dt;

                    let soma_pos = soma.pos;
                    let dend_pref = preferred_growth_dir(l as isize, soma_pos, true);
                    let axon_pref = preferred_growth_dir(l as isize, soma_pos, false);
                    let mut d_branches = dendrite.tree.branches.clone();
                    let mut a_segments = axon.segments.clone();
                    let mut updates = Vec::new();

                    // --- Dendrite Tree Evolution ---
                    if !d_branches.is_empty() {
                        let mut hub_pos = d_branches[0].from;
                        let mut moved = false;
                        let mut branch_updates = Vec::new();

                        for seg_idx in 0..d_branches.len() {
                            if d_branches[seg_idx].parent_idx.is_some() {
                                let old_p = d_branches[seg_idx].from;
                                let stimuli = d_branches[seg_idx].stimuli;
                                let syn_idx = d_branches[seg_idx].syn_index;

                                let best_p = self.seek_energy_biased(
                                    old_p,
                                    attraction_r,
                                    kernel_k,
                                    bouton_rate,
                                    dend_pref,
                                    if is_aarnn { 0.55 } else { 0.0 },
                                    if is_aarnn { Some(soma_pos) } else { None },
                                    if is_aarnn { 0.08 } else { 0.0 },
                                );
                                let hub_diff = hub_pos.sub(best_p);
                                let delta_l =
                                    (stimuli - config.synaptic_growth_threshold) * branch_rate;
                                let new_p = self.bounded_growth_candidate(
                                    old_p,
                                    best_p.add(hub_diff.normalize().mul(-delta_l)),
                                    0.02,
                                );

                                branch_updates.push((seg_idx, new_p, syn_idx));
                                moved = true;
                            }
                        }

                        if moved {
                            for &(seg_idx, new_p, syn_idx) in &branch_updates {
                                d_branches[seg_idx].from = new_p;
                                if let Some(si) = syn_idx {
                                    updates.push((si, new_p, false));
                                }
                            }

                            let mut target_hub = soma_pos;
                            let mut count = 1.0;
                            for seg in &d_branches {
                                if seg.parent_idx.is_some() {
                                    target_hub = target_hub.add(seg.from);
                                    count += 1.0;
                                }
                            }
                            target_hub = target_hub.mul(1.0 / count);
                            hub_pos = hub_pos.lerp(target_hub, trunk_rate);

                            d_branches[0].from = hub_pos;
                            d_branches[0].to = soma_pos;
                            for seg in &mut d_branches {
                                seg.length = seg.from.dist(seg.to);
                                if seg.length > config.max_segment_length {
                                    let dir = seg.from.sub(seg.to).normalize();
                                    seg.from = seg.to.add(dir.mul(config.max_segment_length));
                                    seg.length = config.max_segment_length;
                                    if let Some(si) = seg.syn_index {
                                        updates.push((si, seg.from, false));
                                    }
                                }
                            }
                        }
                    }

                    // --- Axon Tree Evolution ---
                    if !a_segments.is_empty() {
                        let mut hillock_pos = a_segments[0].to;
                        let mut moved = false;
                        let mut terminal_updates = Vec::new();

                        for seg_idx in 0..a_segments.len() {
                            if a_segments[seg_idx].parent_idx.is_some() {
                                let old_p = a_segments[seg_idx].to;
                                let stimuli = a_segments[seg_idx].stimuli;
                                let syn_idx = a_segments[seg_idx].syn_index;

                                let best_p = self.seek_energy_biased(
                                    old_p,
                                    attraction_r,
                                    kernel_k,
                                    bouton_rate,
                                    axon_pref,
                                    if is_aarnn { 0.65 } else { 0.0 },
                                    if is_aarnn { Some(soma_pos) } else { None },
                                    if is_aarnn { 0.03 } else { 0.0 },
                                );
                                let h_diff = best_p.sub(hillock_pos);
                                let delta_l =
                                    (stimuli - config.synaptic_growth_threshold) * branch_rate;
                                let new_p = self.bounded_growth_candidate(
                                    old_p,
                                    best_p.add(h_diff.normalize().mul(delta_l)),
                                    0.02,
                                );

                                terminal_updates.push((seg_idx, new_p, syn_idx));
                                moved = true;
                            }
                        }

                        if moved {
                            for &(seg_idx, new_p, syn_idx) in &terminal_updates {
                                a_segments[seg_idx].to = new_p;
                                if let Some(si) = syn_idx {
                                    updates.push((si, new_p, true));
                                }
                            }

                            let mut target_hillock = soma_pos;
                            let mut count = 1.0;
                            for seg in &a_segments {
                                if seg.parent_idx.is_some() {
                                    target_hillock = target_hillock.add(seg.to);
                                    count += 1.0;
                                }
                            }
                            target_hillock = target_hillock.mul(1.0 / count);
                            hillock_pos = hillock_pos.lerp(target_hillock, trunk_rate);

                            a_segments[0].to = hillock_pos;
                            for seg in &mut a_segments {
                                seg.length = seg.from.dist(seg.to);
                                if seg.length > config.max_segment_length {
                                    let dir = seg.to.sub(seg.from).normalize();
                                    seg.to = seg.from.add(dir.mul(config.max_segment_length));
                                    seg.length = config.max_segment_length;
                                    if let Some(si) = seg.syn_index {
                                        updates.push((si, seg.to, true));
                                    }
                                }
                            }
                        }
                    }
                    retain_dendrite_attachments(&dendrite.tree.branches, &mut d_branches);
                    retain_axon_attachments(&axon.segments, &mut a_segments);
                    (j, d_branches, a_segments, updates)
                })
                .collect();

            #[cfg(feature = "parallel")]
            for (j, d_branches, a_segments, updates) in neuron_results {
                self.dendrites[l][j].tree.branches = d_branches;
                self.axons[l][j].segments = a_segments;
                synapse_pos_updates.extend(updates);
            }

            #[cfg(not(feature = "parallel"))]
            for j in 0..self.dendrites[l].len() {
                let original_dendrites = self.dendrites[l][j].tree.branches.clone();
                let original_axons = self.axons[l][j].segments.clone();
                let soma = &self.somas[l][j];
                let mut local_trunk_rate = config.trunk_growth_rate;
                let mut local_branch_rate = config.branch_growth_rate;
                if let Some(tname) = &soma.type_name {
                    if let Some(ntype) = config.neuron_types.iter().find(|t| &t.name == tname) {
                        let factor = growth_gain_factor(config, ntype.bio_params.synaptic_gain);
                        local_trunk_rate *= factor;
                        local_branch_rate *= factor;
                    }
                }
                let trunk_rate = (local_trunk_rate * dt).clamp(0.0, 1.0);
                let branch_rate = local_branch_rate * dt;

                let soma_pos = soma.pos;
                let dend_pref = preferred_growth_dir(l as isize, soma_pos, true);
                let axon_pref = preferred_growth_dir(l as isize, soma_pos, false);
                // --- Dendrite Tree Evolution ---
                if !self.dendrites[l][j].tree.branches.is_empty() {
                    let mut hub_pos = self.dendrites[l][j].tree.branches[0].from;
                    let mut moved = false;
                    let mut branch_updates = Vec::new();
                    for seg_idx in 0..self.dendrites[l][j].tree.branches.len() {
                        if self.dendrites[l][j].tree.branches[seg_idx]
                            .parent_idx
                            .is_some()
                        {
                            let old_p = self.dendrites[l][j].tree.branches[seg_idx].from;
                            let stimuli = self.dendrites[l][j].tree.branches[seg_idx].stimuli;
                            let syn_idx = self.dendrites[l][j].tree.branches[seg_idx].syn_index;
                            let best_p = self.seek_energy_biased(
                                old_p,
                                attraction_r,
                                kernel_k,
                                bouton_rate,
                                dend_pref,
                                if is_aarnn { 0.55 } else { 0.0 },
                                if is_aarnn { Some(soma_pos) } else { None },
                                if is_aarnn { 0.08 } else { 0.0 },
                            );
                            let hub_diff = hub_pos.sub(best_p);
                            let delta_l =
                                (stimuli - config.synaptic_growth_threshold) * branch_rate;
                            let new_p = self.bounded_growth_candidate(
                                old_p,
                                best_p.add(hub_diff.normalize().mul(-delta_l)),
                                0.02,
                            );
                            branch_updates.push((seg_idx, new_p, syn_idx));
                            moved = true;
                        }
                    }
                    if moved {
                        let dend = &mut self.dendrites[l][j];
                        for (seg_idx, new_p, syn_idx) in branch_updates {
                            dend.tree.branches[seg_idx].from = new_p;
                            if let Some(si) = syn_idx {
                                synapse_pos_updates.push((si, new_p, false));
                            }
                        }
                        let mut target_hub = soma_pos;
                        let mut count = 1.0;
                        for seg in &dend.tree.branches {
                            if seg.parent_idx.is_some() {
                                target_hub = target_hub.add(seg.from);
                                count += 1.0;
                            }
                        }
                        target_hub = target_hub.mul(1.0 / count);
                        hub_pos = hub_pos.lerp(target_hub, trunk_rate);
                        dend.tree.branches[0].from = hub_pos;
                        dend.tree.branches[0].to = soma_pos;
                        for seg in &mut dend.tree.branches {
                            seg.length = seg.from.dist(seg.to);
                            if seg.length > config.max_segment_length {
                                let dir = seg.from.sub(seg.to).normalize();
                                seg.from = seg.to.add(dir.mul(config.max_segment_length));
                                seg.length = config.max_segment_length;
                                if let Some(si) = seg.syn_index {
                                    synapse_pos_updates.push((si, seg.from, false));
                                }
                            }
                        }
                    }
                }
                // --- Axon Tree Evolution ---
                if !self.axons[l][j].segments.is_empty() {
                    let mut hillock_pos = self.axons[l][j].segments[0].to;
                    let mut moved = false;
                    let mut terminal_updates = Vec::new();
                    for seg_idx in 0..self.axons[l][j].segments.len() {
                        if self.axons[l][j].segments[seg_idx].parent_idx.is_some() {
                            let old_p = self.axons[l][j].segments[seg_idx].to;
                            let stimuli = self.axons[l][j].segments[seg_idx].stimuli;
                            let syn_idx = self.axons[l][j].segments[seg_idx].syn_index;
                            let best_p = self.seek_energy_biased(
                                old_p,
                                attraction_r,
                                kernel_k,
                                bouton_rate,
                                axon_pref,
                                if is_aarnn { 0.65 } else { 0.0 },
                                if is_aarnn { Some(soma_pos) } else { None },
                                if is_aarnn { 0.03 } else { 0.0 },
                            );
                            let h_diff = best_p.sub(hillock_pos);
                            let delta_l =
                                (stimuli - config.synaptic_growth_threshold) * branch_rate;
                            let new_p = self.bounded_growth_candidate(
                                old_p,
                                best_p.add(h_diff.normalize().mul(delta_l)),
                                0.02,
                            );
                            terminal_updates.push((seg_idx, new_p, syn_idx));
                            moved = true;
                        }
                    }
                    if moved {
                        let ax = &mut self.axons[l][j];
                        for (seg_idx, new_p, syn_idx) in terminal_updates {
                            ax.segments[seg_idx].to = new_p;
                            if let Some(si) = syn_idx {
                                synapse_pos_updates.push((si, new_p, true));
                            }
                        }
                        let mut target_hillock = soma_pos;
                        let mut count = 1.0;
                        for seg in &ax.segments {
                            if seg.parent_idx.is_some() {
                                target_hillock = target_hillock.add(seg.to);
                                count += 1.0;
                            }
                        }
                        target_hillock = target_hillock.mul(1.0 / count);
                        hillock_pos = hillock_pos.lerp(target_hillock, trunk_rate);
                        ax.segments[0].to = hillock_pos;
                        for seg in &mut ax.segments {
                            seg.length = seg.from.dist(seg.to);
                            if seg.length > config.max_segment_length {
                                let dir = seg.to.sub(seg.from).normalize();
                                seg.to = seg.from.add(dir.mul(config.max_segment_length));
                                seg.length = config.max_segment_length;
                                if let Some(si) = seg.syn_index {
                                    synapse_pos_updates.push((si, seg.to, true));
                                }
                            }
                        }
                    }
                }
                retain_dendrite_attachments(
                    &original_dendrites,
                    &mut self.dendrites[l][j].tree.branches,
                );
                retain_axon_attachments(&original_axons, &mut self.axons[l][j].segments);
            }
        }

        // Apply position updates to the central synapse repository
        for (si, pos, is_pre) in synapse_pos_updates {
            self.update_synapse_pos(si, pos, is_pre);
        }

        crate::obs::Metrics::global()
            .record("morphology/evolve/growth_movement", phase_start.elapsed());
        phase_start = std::time::Instant::now();

        // 3. Sprouting & Contact Detection
        let axon_sprouting_start = std::time::Instant::now();
        let mut new_dendrite_branches = Vec::new();
        let mut new_axon_branches = Vec::new();
        let mut new_syns = Vec::new();
        // Migrations are admitted while they are planned, before they move
        // any pair or per-cell count (see `MigrationGate`).
        let mut migration_gate = MigrationGate::new(
            config.morpho_synapse_migration_enabled && ctx.synapse_elimination_allowed,
        );

        // Axon Sprouting (Refined: tree root style, space-aware)
        for l_idx in -1..=(num_layers as isize) {
            let axons = if l_idx == -1 {
                &self.sensory_axons
            } else if l_idx == num_layers as isize {
                &self.output_axons
            } else {
                &self.axons[l_idx as usize]
            };

            for j in 0..axons.len() {
                let soma = if l_idx == -1 {
                    &self.sensory_somas[j]
                } else if l_idx == num_layers as isize {
                    &self.output_somas[j]
                } else {
                    &self.somas[l_idx as usize][j]
                };
                let soma_pos = soma.pos;
                let axon_pref = preferred_growth_dir(l_idx, soma_pos, false);
                let local_e = self.energy_at(soma_pos, attraction_r, kernel_k);
                stats.axon_sprout_attempts += 1;

                let mut local_sprout_p = sprout_p;
                if let Some(tname) = &soma.type_name {
                    if let Some(ntype) = config.neuron_types.iter().find(|t| &t.name == tname) {
                        local_sprout_p *=
                            growth_gain_factor(config, ntype.bio_params.synaptic_gain);
                    }
                }
                let effective_sprout_p = local_sprout_p * (0.4 + local_e * 2.0);

                if fastrand::f32() < effective_sprout_p {
                    stats.axon_sprout_successes += 1;
                    let axon = &axons[j];

                    // Sprout from end of a segment OR midway along a segment OR from soma if empty
                    let (p, parent_idx) = if axon.segments.is_empty() {
                        (soma_pos, None)
                    } else {
                        let pidx = fastrand::usize(..axon.segments.len());
                        let parent_seg = &axon.segments[pidx];
                        let pos = if fastrand::f32() < 0.5 {
                            parent_seg.to // end of axon branch
                        } else {
                            parent_seg.from.lerp(parent_seg.to, fastrand::f32())
                            // midway
                        };
                        (pos, Some(pidx))
                    };

                    // Space occupancy check: ensure no two branches sprout from same/near origin
                    let mut too_near = false;
                    for s in &axon.segments {
                        if s.from.dist(p) < 0.015 {
                            too_near = true;
                            break;
                        }
                    }

                    if !too_near {
                        let best_p = self.seek_energy_biased(
                            p,
                            attraction_r,
                            kernel_k,
                            attraction_r * 0.35,
                            axon_pref,
                            if is_aarnn { 0.70 } else { 0.0 },
                            if is_aarnn { Some(soma_pos) } else { None },
                            if is_aarnn { 0.02 } else { 0.0 },
                        );
                        if best_p.dist(p) > 0.005 {
                            if is_trace {
                                let name = if l_idx == -1 {
                                    "sensory".to_string()
                                } else if l_idx == num_layers as isize {
                                    "output".to_string()
                                } else {
                                    format!("hidden {}", l_idx)
                                };
                                nm_log!(
                                    "[trace] axon sprouted: {}:{} at {:?} -> {:?} - energy {:.4}",
                                    name,
                                    j,
                                    p,
                                    best_p,
                                    local_e
                                );
                            }
                            new_axon_branches.push((
                                l_idx,
                                j,
                                AxonSeg {
                                    from: p,
                                    to: best_p,
                                    length: p.dist(best_p),
                                    stimuli: 0.5,
                                    parent_idx,
                                    syn_index: None,
                                    is_trunk: axon.segments.is_empty(),
                                    myelin: 0.0,
                                },
                            ));
                        }
                    }
                }
            }
        }

        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/axon_sprouting",
            axon_sprouting_start.elapsed(),
        );

        // Build a spatial index for axon segments to optimize contact detection from O(N^2) to O(N)
        let axon_cs = contact_dist.max(0.01);
        let index_build_start = std::time::Instant::now();
        let mut seg_refs: Vec<SegRef> = Vec::new();
        let mut small_net_segments: Vec<(isize, usize, usize)> = Vec::new();
        let mut segments_seen = 0usize;
        if max_sample_segments > 0 {
            small_net_segments.reserve(max_sample_segments.min(4096));
        }
        // Hidden axons
        for al in 0..self.axons.len() {
            for aj in 0..self.axons[al].len() {
                for (asi, aseg) in self.axons[al][aj].segments.iter().enumerate() {
                    if max_sample_segments > 0 {
                        segments_seen += 1;
                        if small_net_segments.len() < max_sample_segments {
                            small_net_segments.push((al as isize, aj, asi));
                        } else {
                            let j = fastrand::usize(..segments_seen);
                            if j < max_sample_segments {
                                small_net_segments[j] = (al as isize, aj, asi);
                            }
                        }
                        if let Some(layer) = neuron_index_hidden.get(al) {
                            if let Some(&idx) = layer.get(aj) {
                                if idx < small_net_axon_by_neuron.len() {
                                    let list = &mut small_net_axon_by_neuron[idx];
                                    if list.len() < per_neuron_seg_cap {
                                        list.push((al as isize, aj, asi));
                                    }
                                }
                            }
                        }
                    }
                    let min = Point3 {
                        x: aseg.from.x.min(aseg.to.x),
                        y: aseg.from.y.min(aseg.to.y),
                        z: aseg.from.z.min(aseg.to.z),
                    };
                    let max = Point3 {
                        x: aseg.from.x.max(aseg.to.x),
                        y: aseg.from.y.max(aseg.to.y),
                        z: aseg.from.z.max(aseg.to.z),
                    };
                    seg_refs.push(SegRef {
                        l: al as isize,
                        j: aj,
                        si: asi,
                        min,
                        max,
                    });
                }
            }
        }
        // Sensory axons
        for (aj, ax) in self.sensory_axons.iter().enumerate() {
            for (asi, aseg) in ax.segments.iter().enumerate() {
                if max_sample_segments > 0 {
                    segments_seen += 1;
                    if small_net_segments.len() < max_sample_segments {
                        small_net_segments.push((-1, aj, asi));
                    } else {
                        let j = fastrand::usize(..segments_seen);
                        if j < max_sample_segments {
                            small_net_segments[j] = (-1, aj, asi);
                        }
                    }
                    if let Some(&idx) = neuron_index_sensory.get(aj) {
                        if idx < small_net_axon_by_neuron.len() {
                            let list = &mut small_net_axon_by_neuron[idx];
                            if list.len() < per_neuron_seg_cap {
                                list.push((-1, aj, asi));
                            }
                        }
                    }
                }
                let min = Point3 {
                    x: aseg.from.x.min(aseg.to.x),
                    y: aseg.from.y.min(aseg.to.y),
                    z: aseg.from.z.min(aseg.to.z),
                };
                let max = Point3 {
                    x: aseg.from.x.max(aseg.to.x),
                    y: aseg.from.y.max(aseg.to.y),
                    z: aseg.from.z.max(aseg.to.z),
                };
                seg_refs.push(SegRef {
                    l: -1,
                    j: aj,
                    si: asi,
                    min,
                    max,
                });
            }
        }

        let axon_index = AxonSegIndex::build(seg_refs, axon_cs, contact_dist);
        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/index_build",
            index_build_start.elapsed(),
        );

        let mut budget_exhausted = false;
        let mut probe_rr = 0usize;
        fn is_pair_full(pair_counts: &FastHashMap<u64, usize>, key: u64, pair_cap: usize) -> bool {
            pair_counts.get(&key).copied().unwrap_or(0) >= pair_cap
        }
        fn allow_conn_soft(count: usize, max_conn: usize) -> bool {
            if max_conn == 0 || count < max_conn {
                return true;
            }
            let over = count.saturating_sub(max_conn.saturating_sub(1)) as f32;
            let base = (max_conn as f32).max(1.0);
            let allow_p = libm::expf(-over / base);
            fastrand::f32() < allow_p
        }
        let mut pre_full_marks: Vec<u32> = Vec::new();
        let mut tip_mark: u32 = 1;
        if total_neurons > 0 {
            pre_full_marks = vec![0u32; total_neurons];
        }
        let mut trace_synapse_count = 0usize;
        let mut axon_candidates: Vec<SegRef> = Vec::with_capacity(96);
        let mut candidate_seen: FastHashMap<u64, ()> = FastHashMap::default();
        candidate_seen.reserve(96);
        let mut pre_probe_time = std::time::Duration::ZERO;
        let mut candidate_collection_time = std::time::Duration::ZERO;
        let mut candidate_evaluation_time = std::time::Duration::ZERO;
        let mut fallback_probe_time = std::time::Duration::ZERO;
        'contact_all: for l_idx in -1..=(num_layers as isize) {
            let (skip_threshold, cap_base) = if is_aarnn {
                let dyn_skip_base = (t_ema - t_dev * 0.5).max(ambient * 1.1);
                let dyn_skip = (dyn_skip_base * t_skip).min(t_ema + t_dev * 1.5);
                let base =
                    (24.0 * (t_ema / (ambient + 0.05)).clamp(0.6, 1.6)).clamp(16.0, 48.0) * t_cap;
                (dyn_skip, base)
            } else {
                (ambient * 1.5, 32.0)
            };
            let is_output = l_idx == num_layers as isize;
            let is_sensory = l_idx == -1;
            let dendrites_layer = if is_sensory {
                &self.sensory_dendrites
            } else if is_output {
                &self.output_dendrites
            } else {
                &self.dendrites[l_idx as usize]
            };
            let somas_layer = if is_sensory {
                &self.sensory_somas
            } else if is_output {
                &self.output_somas
            } else {
                &self.somas[l_idx as usize]
            };

            for j in 0..dendrites_layer.len() {
                let soma_pos = somas_layer[j].pos;
                let local_e = self.energy_at(soma_pos, attraction_r, kernel_k);
                let post_idx = if l_idx == -1 {
                    neuron_index_sensory.get(j).copied()
                } else if l_idx == num_layers as isize {
                    neuron_index_output.get(j).copied()
                } else {
                    neuron_index_hidden
                        .get(l_idx as usize)
                        .and_then(|layer| layer.get(j).copied())
                };
                let mut homeo_boost = 1.0;
                if is_aarnn && target_conn > 0.0 {
                    let conn = post_idx
                        .and_then(|idx| conn_counts.get(idx).copied())
                        .unwrap_or(0);
                    let deficit = ((target_conn - conn as f32) / target_conn).clamp(0.0, 1.0);
                    homeo_boost = 1.0 + deficit * 0.4;
                }
                let mut local_sprout_p = sprout_p;
                let soma = &somas_layer[j];
                if let Some(tname) = &soma.type_name {
                    if let Some(ntype) = config.neuron_types.iter().find(|t| &t.name == tname) {
                        local_sprout_p *=
                            growth_gain_factor(config, ntype.bio_params.synaptic_gain);
                    }
                }
                let effective_sprout_p = local_sprout_p * (1.0 + local_e * 5.0) * homeo_boost;

                // Sprouting: Triggered by nearby synaptic energy peaks (Refined: tree root style, space-aware)
                stats.dendrite_sprout_attempts += 1;
                if fastrand::f32() < effective_sprout_p {
                    let dend = &dendrites_layer[j];
                    let dend_pref = preferred_growth_dir(l_idx, soma_pos, true);
                    // Decide: new trunk from soma OR branch from existing segment
                    let (base_pos, parent_idx, is_trunk) =
                        if fastrand::f32() < 0.2 || dend.tree.branches.is_empty() {
                            (soma_pos, None, true)
                        } else {
                            let idx = fastrand::usize(..dend.tree.branches.len());
                            let pseg = &dend.tree.branches[idx];
                            let p = if fastrand::f32() < 0.5 {
                                pseg.from // end of dendrite branch
                            } else {
                                pseg.from.lerp(pseg.to, fastrand::f32()) // midway
                            };
                            (p, Some(idx), false)
                        };

                    // Space occupancy check: ensure no two branches sprout from same/near origin
                    let mut too_near = false;
                    for s in &dend.tree.branches {
                        // Allow multiple trunks to originate from soma, but check other origins
                        if base_pos.dist(soma_pos) > 1e-4 && s.to.dist(base_pos) < 0.015 {
                            too_near = true;
                            break;
                        }
                    }

                    if too_near {
                        stats.dendrite_sprout_too_near += 1;
                    } else {
                        let mut best_p = self.seek_energy_biased(
                            base_pos,
                            attraction_r,
                            kernel_k,
                            attraction_r * 0.85,
                            dend_pref,
                            if is_aarnn { 0.60 } else { 0.0 },
                            if is_aarnn { Some(soma_pos) } else { None },
                            if is_aarnn { 0.10 } else { 0.0 },
                        );
                        let max_e = self.energy_at(best_p, attraction_r, kernel_k);

                        if max_e > 0.1 {
                            let mut len = base_pos.dist(best_p);
                            if len <= 0.001 && is_aarnn {
                                let step = (attraction_r * 0.1).clamp(0.001, 0.01);
                                let step_dir = if dend_pref.mag() > 1.0e-6 {
                                    dend_pref
                                } else {
                                    let mut dx = fastrand::f32() - 0.5;
                                    let mut dy = fastrand::f32() - 0.5;
                                    let mut dz = fastrand::f32() - 0.5;
                                    let inv = 1.0 / (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                                    dx *= inv;
                                    dy *= inv;
                                    dz *= inv;
                                    Point3 {
                                        x: dx,
                                        y: dy,
                                        z: dz,
                                    }
                                };
                                best_p = Point3 {
                                    x: (base_pos.x + step_dir.x * step).clamp(-1.0, 1.0),
                                    y: (base_pos.y + step_dir.y * step).clamp(-1.0, 1.0),
                                    z: (base_pos.z + step_dir.z * step).clamp(-1.0, 1.0),
                                };
                                len = step;
                            }
                            if len > 0.001 {
                                let (dend_type, trunk_len_from_soma) = if is_trunk {
                                    let layout =
                                        dendrite_layout_for_type(soma.type_name.as_deref());
                                    let dtype = if layout.apical_trunks > 0 {
                                        if fastrand::f32() < 0.35 {
                                            DendriteType::Apical
                                        } else {
                                            DendriteType::Basal
                                        }
                                    } else if layout.basal_trunks > 0 {
                                        DendriteType::Basal
                                    } else {
                                        DendriteType::Generic
                                    };
                                    (dtype, len)
                                } else if let Some(pi) = parent_idx {
                                    let dtype = dend
                                        .tree
                                        .branches
                                        .get(pi)
                                        .map(|s| s.dendrite_type)
                                        .unwrap_or(DendriteType::Generic);
                                    let trunk_len = dend
                                        .tree
                                        .branches
                                        .get(pi)
                                        .map(|s| s.trunk_len_from_soma.max(1.0e-6))
                                        .unwrap_or(len);
                                    (dtype, trunk_len)
                                } else {
                                    (DendriteType::Generic, len)
                                };
                                stats.dendrite_sprout_successes += 1;
                                if is_trace {
                                    let name = if is_sensory {
                                        "sensory".to_string()
                                    } else if is_output {
                                        "output".to_string()
                                    } else {
                                        format!("hidden {}", l_idx)
                                    };
                                    nm_log!(
                                        "[trace] dendrite sprouted: {}:{} at {:?} -> {:?} - energy {:.4}",
                                        name,
                                        j,
                                        best_p,
                                        base_pos,
                                        local_e
                                    );
                                }
                                // Sprout a new branch/trunk towards the energy peak
                                new_dendrite_branches.push((
                                    l_idx,
                                    j,
                                    DendSeg {
                                        from: best_p,
                                        to: base_pos,
                                        length: len,
                                        dendrite_type: dend_type,
                                        trunk_len_from_soma,
                                        stimuli: 0.5,
                                        parent_idx,
                                        syn_index: None,
                                        is_trunk,
                                    },
                                ));
                                observe_hit!("morphology/dendrite_sprouted");
                            }
                        } else {
                            stats.dendrite_sprout_low_energy += 1;
                        }
                    }
                }

                // Contact Detection for all existing dendrite tips using the grid
                for seg_idx in 0..dendrites_layer[j].tree.branches.len() {
                    let tip = dendrites_layer[j].tree.branches[seg_idx].from;
                    let tip_energy = self.energy_at(tip, attraction_r, kernel_k);
                    stats.contact_tip_energy_sum += tip_energy;
                    stats.contact_tip_energy_count += 1;
                    if stats.contact_tip_energy_count == 1 {
                        stats.contact_tip_energy_min = tip_energy;
                        stats.contact_tip_energy_max = tip_energy;
                    } else {
                        stats.contact_tip_energy_min = stats.contact_tip_energy_min.min(tip_energy);
                        stats.contact_tip_energy_max = stats.contact_tip_energy_max.max(tip_energy);
                    }

                    let mut low_energy_probe = false;
                    if tip_energy < skip_threshold {
                        stats.contact_skipped_low_energy += 1;
                        if is_aarnn && tip_energy > ambient * 1.2 {
                            // Low-energy tips still do a small exploratory sample.
                            low_energy_probe = true;
                        } else {
                            continue;
                        }
                    }
                    let energy_scale = if is_aarnn {
                        (tip_energy / (t_ema + t_dev + 0.05)).clamp(0.2, 2.2)
                    } else {
                        (tip_energy / (ambient * 2.0 + 0.05)).clamp(0.2, 2.2)
                    };
                    if !pre_full_marks.is_empty() {
                        tip_mark = tip_mark.wrapping_add(1);
                        if tip_mark == 0 {
                            pre_full_marks.fill(0);
                            tip_mark = 1;
                        }
                    }
                    let mut made_connection = false;
                    if is_aarnn {
                        if let Some(post_i) = post_idx {
                            if max_conn_per_neuron > 0
                                && !allow_conn_soft(conn_counts[post_i], max_conn_per_neuron)
                            {
                                stats.contact_post_cap_skips += 1;
                                continue;
                            }
                        }
                    }
                    let pre_probe_start = std::time::Instant::now();
                    if !small_net_axon_by_neuron.is_empty() {
                        let total = small_net_axon_by_neuron.len();
                        let max_pre = 4usize.min(total.saturating_sub(1));
                        let mut picked_pre = 0usize;
                        let mut scan = 0usize;
                        while picked_pre < max_pre && scan < total {
                            let pre_idx = probe_rr % total;
                            probe_rr = probe_rr.wrapping_add(1);
                            scan += 1;
                            if Some(pre_idx) == post_idx {
                                continue;
                            }
                            if !pre_full_marks.is_empty() && pre_full_marks[pre_idx] == tip_mark {
                                continue;
                            }
                            if let Some(post_i) = post_idx {
                                if let Some(list) = connected_pre_by_post.get(post_i) {
                                    if list.get(&pre_idx).copied().unwrap_or(0) >= pair_cap {
                                        continue;
                                    }
                                }
                            }
                            picked_pre += 1;
                            let segs = &small_net_axon_by_neuron[pre_idx];
                            if segs.is_empty() {
                                if let Some(&(al, aj)) = neuron_ref_by_index.get(pre_idx) {
                                    if let Some(budget) = contact_check_budget {
                                        if stats.contact_checks >= budget {
                                            budget_exhausted = true;
                                            break;
                                        }
                                    }
                                    if !is_output && al == l_idx && aj == j {
                                        stats.contact_self_skips += 1;
                                        continue;
                                    }
                                    stats.contact_checks += 1;
                                    if let Some(post_i) = post_idx {
                                        if let Some(list) = connected_pre_by_post.get(post_i) {
                                            if list.get(&pre_idx).copied().unwrap_or(0) >= pair_cap
                                            {
                                                stats.contact_existing_skips += 1;
                                                continue;
                                            }
                                        }
                                    }
                                    if is_pair_full(
                                        &pair_counts,
                                        pack_neuron_pair(al, aj, l_idx, j),
                                        pair_cap,
                                    ) {
                                        stats.contact_existing_skips += 1;
                                        if !pre_full_marks.is_empty() {
                                            pre_full_marks[pre_idx] = tip_mark;
                                        }
                                        continue;
                                    }
                                    stats.contact_probe_checks += 1;
                                    stats.contact_candidates += 1;
                                    let mut migration_idx: Option<usize> = None;
                                    let compatible = if al == -1 {
                                        if l_idx != in_l as isize {
                                            false
                                        } else if aj < sensory_conn_counts.len()
                                            && sensory_conn_counts[aj]
                                                >= config.max_sensory_connections
                                        {
                                            let mut best_si = None;
                                            let mut max_d2 = -1.0;
                                            for &si in &sensory_syn_indices[aj] {
                                                let d2 = self.synapses[si]
                                                    .pre_site
                                                    .dist_sq(self.synapses[si].post_site);
                                                if d2 > max_d2 {
                                                    max_d2 = d2;
                                                    best_si = Some(si);
                                                }
                                            }
                                            if let Some(si) = best_si {
                                                let pre_pos = neuron_positions[pre_idx];
                                                let new_d2 = tip.dist_sq(pre_pos);
                                                let tip_e = tip_energy;
                                                if tip_e > 0.2
                                                    && new_d2 < max_d2 * 0.7
                                                    && migration_gate.admits(
                                                        &self.synapses,
                                                        &synapse_effective,
                                                        si,
                                                        l_idx,
                                                        j,
                                                    )
                                                {
                                                    migration_idx = Some(si);
                                                    true
                                                } else {
                                                    false
                                                }
                                            } else {
                                                false
                                            }
                                        } else {
                                            l_idx == in_l as isize
                                        }
                                    } else if is_output {
                                        if al != out_l as isize {
                                            false
                                        } else if j < output_conn_counts.len()
                                            && output_conn_counts[j]
                                                >= config.max_output_connections
                                        {
                                            let mut best_si = None;
                                            let mut max_d2 = -1.0;
                                            for &si in &output_syn_indices[j] {
                                                let d2 = self.synapses[si]
                                                    .pre_site
                                                    .dist_sq(self.synapses[si].post_site);
                                                if d2 > max_d2 {
                                                    max_d2 = d2;
                                                    best_si = Some(si);
                                                }
                                            }
                                            if let Some(si) = best_si {
                                                let pre_pos = neuron_positions[pre_idx];
                                                let new_d2 = tip.dist_sq(pre_pos);
                                                let tip_e = tip_energy;
                                                if tip_e > 0.2
                                                    && new_d2 < max_d2 * 0.7
                                                    && migration_gate.admits(
                                                        &self.synapses,
                                                        &synapse_effective,
                                                        si,
                                                        l_idx,
                                                        j,
                                                    )
                                                {
                                                    migration_idx = Some(si);
                                                    true
                                                } else {
                                                    false
                                                }
                                            } else {
                                                false
                                            }
                                        } else {
                                            true
                                        }
                                    } else {
                                        (l_idx == al + 1)
                                            || (al == l_idx + 1)
                                            || (is_aarnn && l_idx == al)
                                    };
                                    if !compatible {
                                        stats.contact_incompatible += 1;
                                        continue;
                                    }
                                    if let Some(pre_pos) = neuron_positions.get(pre_idx) {
                                        let contact2 = contact_dist * contact_dist;
                                        let d2 = tip.dist_sq(*pre_pos);
                                        if d2 < contact2 {
                                            let pre_i = pre_idx;
                                            let post_i = post_idx.unwrap_or(pre_idx);
                                            if is_aarnn && max_conn_per_neuron > 0 {
                                                let pre_ok = allow_conn_soft(
                                                    conn_counts[pre_i],
                                                    max_conn_per_neuron,
                                                );
                                                let post_ok = allow_conn_soft(
                                                    conn_counts[post_i],
                                                    max_conn_per_neuron,
                                                );
                                                if !(pre_ok && post_ok) && migration_idx.is_none() {
                                                    stats.contact_rejected_cap += 1;
                                                    continue;
                                                }

                                                if let Some(si) = migration_idx {
                                                    let old_pre_l = self.synapses[si].pre_layer();
                                                    let old_pre_id = self.synapses[si].pre_id();
                                                    let old_post_l = self.synapses[si].post_layer();
                                                    let old_post_id = self.synapses[si].post_id();

                                                    let old_pair_key = pack_neuron_pair(
                                                        old_pre_l,
                                                        old_pre_id,
                                                        old_post_l,
                                                        old_post_id,
                                                    );
                                                    if let Some(count) =
                                                        pair_counts.get_mut(&old_pair_key)
                                                    {
                                                        if *count > 0 {
                                                            *count -= 1;
                                                        }
                                                    }

                                                    if let (Some(pre_idx_old), Some(post_idx_old)) = (
                                                        index_of(old_pre_l, old_pre_id),
                                                        index_of(old_post_l, old_post_id),
                                                    ) {
                                                        conn_counts[pre_idx_old] = conn_counts
                                                            [pre_idx_old]
                                                            .saturating_sub(1);
                                                        conn_counts[post_idx_old] = conn_counts
                                                            [post_idx_old]
                                                            .saturating_sub(1);
                                                    }

                                                    migration_gate.record(
                                                        &self.synapses,
                                                        &synapse_effective,
                                                        si,
                                                        l_idx,
                                                        j,
                                                    );
                                                    res.migrations.push(MigrationInfo {
                                                        syn_idx: si,
                                                        new_pre_l: al,
                                                        new_pre_id: aj,
                                                        new_post_l: l_idx,
                                                        new_post_id: j,
                                                        new_dsi: seg_idx,
                                                        new_asi: 0, // Soma probe has no segment
                                                        new_pre_site: *pre_pos,
                                                        new_post_site: tip,
                                                    });

                                                    if al == -1 {
                                                        nm_log!(
                                                            "[info] sensory connection migration planned (soma): sensory:{} moves to hidden {}:{} (closer target)",
                                                            aj,
                                                            l_idx,
                                                            j
                                                        );
                                                    } else if is_output {
                                                        nm_log!(
                                                            "[info] output connection migration planned (soma): hidden {}:{} moves to output:{} (closer target)",
                                                            al,
                                                            aj,
                                                            j
                                                        );
                                                    } else {
                                                        nm_log!(
                                                            "[info] synapse migration planned (soma): {}:{} -> {}:{} (closer target)",
                                                            al,
                                                            aj,
                                                            l_idx,
                                                            j
                                                        );
                                                    }
                                                }

                                                conn_counts[pre_i] += 1;
                                                conn_counts[post_i] += 1;
                                            }
                                            stats.contact_successes += 1;
                                            let w = config.initial_synaptic_weight;

                                            if migration_idx.is_none() {
                                                res.new_connections.push((al, aj, l_idx, j, w));
                                                if al == -1 && aj < sensory_conn_counts.len() {
                                                    sensory_conn_counts[aj] += 1;
                                                }
                                                if is_output && j < output_conn_counts.len() {
                                                    output_conn_counts[j] += 1;
                                                }
                                                if is_trace && trace_synapse_count < 100 {
                                                    trace_synapse_count += 1;
                                                    let pre_name = if al == -1 {
                                                        "sensory".to_string()
                                                    } else {
                                                        format!("hidden {}", al)
                                                    };
                                                    let post_name = if is_output {
                                                        "output".to_string()
                                                    } else {
                                                        format!("hidden {}", l_idx)
                                                    };
                                                    nm_log!(
                                                        "[trace] synapse made (soma-probe): {}:{} -> {}:{} - soma proximity",
                                                        pre_name,
                                                        aj,
                                                        post_name,
                                                        j
                                                    );
                                                }
                                                observe_hit!("morphology/synapse_formed");
                                                new_syns.push(Synapse::from(SynapseSpec {
                                                    kind: if al == -1 {
                                                        SynKind::In
                                                    } else if is_output {
                                                        SynKind::Out
                                                    } else if al < l_idx {
                                                        SynKind::HiddenFwd
                                                    } else if al > l_idx {
                                                        SynKind::HiddenBwd
                                                    } else {
                                                        SynKind::HiddenRec
                                                    },
                                                    pre_layer: al,
                                                    pre_id: aj,
                                                    post_layer: l_idx,
                                                    post_id: j,
                                                    pre_site: *pre_pos,
                                                    post_site: tip,
                                                    axon_seg_idx: None,
                                                    dend_seg_idx: Some(seg_idx),
                                                    bent: false,
                                                    stimuli: 1.0,
                                                }));
                                                *pair_counts
                                                    .entry(pack_neuron_pair(al, aj, l_idx, j))
                                                    .or_insert(0) += 1;
                                                if let Some(post_i) = post_idx {
                                                    if let Some(list) =
                                                        connected_pre_by_post.get_mut(post_i)
                                                    {
                                                        *list.entry(pre_i).or_insert(0) += 1;
                                                    }
                                                }
                                            }
                                            made_connection = true;
                                            break;
                                        } else {
                                            stats.contact_too_far += 1;
                                        }
                                    }
                                }
                                if made_connection || budget_exhausted {
                                    break;
                                }
                                continue;
                            }
                            let max_segs = 2usize.min(segs.len());
                            for _ in 0..max_segs {
                                if let Some(budget) = contact_check_budget {
                                    if stats.contact_checks >= budget {
                                        budget_exhausted = true;
                                        break;
                                    }
                                }
                                let seg_idx = fastrand::usize(..segs.len());
                                let (al, aj, asi) = segs[seg_idx];
                                if !is_output && al == l_idx && aj == j {
                                    stats.contact_self_skips += 1;
                                    continue;
                                }
                                stats.contact_checks += 1;
                                let pre_neuron_idx = if al == -1 {
                                    neuron_index_sensory.get(aj).copied()
                                } else if al == num_layers as isize {
                                    neuron_index_output.get(aj).copied()
                                } else {
                                    neuron_index_hidden
                                        .get(al as usize)
                                        .and_then(|layer| layer.get(aj).copied())
                                };
                                if let (Some(pre_i), Some(post_i)) = (pre_neuron_idx, post_idx) {
                                    if !pre_full_marks.is_empty()
                                        && pre_full_marks[pre_i] == tip_mark
                                    {
                                        continue;
                                    }
                                    if let Some(list) = connected_pre_by_post.get(post_i) {
                                        if list.get(&pre_i).copied().unwrap_or(0) >= pair_cap {
                                            stats.contact_existing_skips += 1;
                                            if !pre_full_marks.is_empty() {
                                                pre_full_marks[pre_i] = tip_mark;
                                            }
                                            continue;
                                        }
                                    }
                                }
                                if is_pair_full(
                                    &pair_counts,
                                    pack_neuron_pair(al, aj, l_idx, j),
                                    pair_cap,
                                ) {
                                    stats.contact_existing_skips += 1;
                                    if let Some(pre_i) = pre_neuron_idx {
                                        if !pre_full_marks.is_empty() {
                                            pre_full_marks[pre_i] = tip_mark;
                                        }
                                    }
                                    continue;
                                }
                                stats.contact_probe_checks += 1;
                                stats.contact_candidates += 1;

                                let mut migration_idx: Option<usize> = None;
                                let compatible = if al == -1 {
                                    if l_idx != in_l as isize {
                                        false
                                    } else if aj < sensory_conn_counts.len()
                                        && sensory_conn_counts[aj] >= config.max_sensory_connections
                                    {
                                        let mut best_si = None;
                                        let mut max_d2 = -1.0;
                                        for &si in &sensory_syn_indices[aj] {
                                            let d2 = self.synapses[si]
                                                .pre_site
                                                .dist_sq(self.synapses[si].post_site);
                                            if d2 > max_d2 {
                                                max_d2 = d2;
                                                best_si = Some(si);
                                            }
                                        }
                                        if let Some(si) = best_si {
                                            // Use the synapse's current pre_site as the reference for proximity (robust for degenerate segments)
                                            let new_d2 = tip.dist_sq(self.synapses[si].pre_site);
                                            let tip_e = tip_energy;
                                            let near_thresh = (max_d2 * 0.7)
                                                .max(contact_dist * contact_dist * 0.25);
                                            if tip_e > 0.2
                                                && new_d2 < near_thresh
                                                && migration_gate.admits(
                                                    &self.synapses,
                                                    &synapse_effective,
                                                    si,
                                                    l_idx,
                                                    j,
                                                )
                                            {
                                                migration_idx = Some(si);
                                                true
                                            } else {
                                                nm_log!(
                                                    "[DEBUG] sensory migration rejected: aj={}, si={}, tip_e={:.4}, new_d2={:.4}, thresh={:.4} (max_d2*0.7={:.4})",
                                                    aj,
                                                    si,
                                                    tip_e,
                                                    new_d2,
                                                    near_thresh,
                                                    max_d2 * 0.7
                                                );
                                                false
                                            }
                                        } else {
                                            false
                                        }
                                    } else {
                                        true
                                    }
                                } else if is_output {
                                    if al != out_l as isize {
                                        false
                                    } else if j < output_conn_counts.len()
                                        && output_conn_counts[j] >= config.max_output_connections
                                    {
                                        let mut best_si = None;
                                        let mut max_d2 = -1.0;
                                        for &si in &output_syn_indices[j] {
                                            let d2 = self.synapses[si]
                                                .pre_site
                                                .dist_sq(self.synapses[si].post_site);
                                            if d2 > max_d2 {
                                                max_d2 = d2;
                                                best_si = Some(si);
                                            }
                                        }
                                        if let Some(si) = best_si {
                                            // Use the synapse's current pre_site as the reference for proximity (robust for degenerate segments)
                                            let new_d2 = tip.dist_sq(self.synapses[si].pre_site);
                                            let tip_e = tip_energy;
                                            let near_thresh = (max_d2 * 0.7)
                                                .max(contact_dist * contact_dist * 0.25);
                                            if tip_e > 0.2
                                                && new_d2 < near_thresh
                                                && migration_gate.admits(
                                                    &self.synapses,
                                                    &synapse_effective,
                                                    si,
                                                    l_idx,
                                                    j,
                                                )
                                            {
                                                migration_idx = Some(si);
                                                true
                                            } else {
                                                nm_log!(
                                                    "[DEBUG] output migration rejected: j={}, si={}, tip_e={:.4}, new_d2={:.4}, thresh={:.4} (max_d2*0.7={:.4})",
                                                    j,
                                                    si,
                                                    tip_e,
                                                    new_d2,
                                                    near_thresh,
                                                    max_d2 * 0.7
                                                );
                                                false
                                            }
                                        } else {
                                            false
                                        }
                                    } else {
                                        true
                                    }
                                } else {
                                    (l_idx == al + 1)
                                        || (al == l_idx + 1)
                                        || (is_aarnn && l_idx == al)
                                };
                                if !compatible {
                                    stats.contact_incompatible += 1;
                                    continue;
                                }

                                let aseg = if al == -1 {
                                    &self.sensory_axons[aj].segments[asi]
                                } else {
                                    &self.axons[al as usize][aj].segments[asi]
                                };
                                let contact2 = contact_dist * contact_dist;
                                let (d2, proj) = dist2_point_to_segment(tip, aseg.from, aseg.to);
                                if d2 < contact2 {
                                    let pre_i = pre_idx;
                                    let post_i = post_idx.unwrap_or(pre_idx);
                                    if is_aarnn && max_conn_per_neuron > 0 {
                                        let pre_ok = allow_conn_soft(
                                            conn_counts[pre_i],
                                            max_conn_per_neuron,
                                        );
                                        let post_ok = allow_conn_soft(
                                            conn_counts[post_i],
                                            max_conn_per_neuron,
                                        );
                                        if !(pre_ok && post_ok) && migration_idx.is_none() {
                                            stats.contact_rejected_cap += 1;
                                            continue;
                                        }

                                        if let Some(si) = migration_idx {
                                            let old_pre_l = self.synapses[si].pre_layer();
                                            let old_pre_id = self.synapses[si].pre_id();
                                            let old_post_l = self.synapses[si].post_layer();
                                            let old_post_id = self.synapses[si].post_id();

                                            let old_pair_key = pack_neuron_pair(
                                                old_pre_l,
                                                old_pre_id,
                                                old_post_l,
                                                old_post_id,
                                            );
                                            if let Some(count) = pair_counts.get_mut(&old_pair_key)
                                            {
                                                if *count > 0 {
                                                    *count -= 1;
                                                }
                                            }

                                            if let (Some(pre_idx_old), Some(post_idx_old)) = (
                                                index_of(old_pre_l, old_pre_id),
                                                index_of(old_post_l, old_post_id),
                                            ) {
                                                conn_counts[pre_idx_old] =
                                                    conn_counts[pre_idx_old].saturating_sub(1);
                                                conn_counts[post_idx_old] =
                                                    conn_counts[post_idx_old].saturating_sub(1);
                                            }

                                            migration_gate.record(
                                                &self.synapses,
                                                &synapse_effective,
                                                si,
                                                l_idx,
                                                j,
                                            );
                                            res.migrations.push(MigrationInfo {
                                                syn_idx: si,
                                                new_pre_l: al,
                                                new_pre_id: aj,
                                                new_post_l: l_idx,
                                                new_post_id: j,
                                                new_dsi: seg_idx,
                                                new_asi: asi,
                                                new_pre_site: proj,
                                                new_post_site: tip,
                                            });

                                            if al == -1 {
                                                nm_log!(
                                                    "[info] sensory connection migration planned: sensory:{} moves to hidden {}:{} (closer target)",
                                                    aj,
                                                    l_idx,
                                                    j
                                                );
                                            } else if is_output {
                                                nm_log!(
                                                    "[info] output connection migration planned: hidden {}:{} moves to output:{} (closer target)",
                                                    al,
                                                    aj,
                                                    j
                                                );
                                            } else {
                                                nm_log!(
                                                    "[info] synapse migration planned: {}:{} -> {}:{} (closer target)",
                                                    al,
                                                    aj,
                                                    l_idx,
                                                    j
                                                );
                                            }
                                        }

                                        conn_counts[pre_i] += 1;
                                        conn_counts[post_i] += 1;
                                    }
                                    stats.contact_successes += 1;
                                    let w = config.initial_synaptic_weight;

                                    if migration_idx.is_none() {
                                        res.new_connections.push((al, aj, l_idx, j, w));
                                        if al == -1 && aj < sensory_conn_counts.len() {
                                            sensory_conn_counts[aj] += 1;
                                        }
                                        if is_output && j < output_conn_counts.len() {
                                            output_conn_counts[j] += 1;
                                        }
                                        if is_trace && trace_synapse_count < 100 {
                                            trace_synapse_count += 1;
                                            let pre_name = if al == -1 {
                                                "sensory".to_string()
                                            } else {
                                                format!("hidden {}", al)
                                            };
                                            let post_name = if is_output {
                                                "output".to_string()
                                            } else {
                                                format!("hidden {}", l_idx)
                                            };
                                            nm_log!(
                                                "[trace] synapse made (distributed): {}:{} -> {}:{} - contact",
                                                pre_name,
                                                aj,
                                                post_name,
                                                j
                                            );
                                        }
                                        observe_hit!("morphology/synapse_formed");
                                        new_syns.push(Synapse::from(SynapseSpec {
                                            kind: if al == -1 {
                                                SynKind::In
                                            } else if is_output {
                                                SynKind::Out
                                            } else if al < l_idx {
                                                SynKind::HiddenFwd
                                            } else if al > l_idx {
                                                SynKind::HiddenBwd
                                            } else {
                                                SynKind::HiddenRec
                                            },
                                            pre_layer: al,
                                            pre_id: aj,
                                            post_layer: l_idx,
                                            post_id: j,
                                            pre_site: proj,
                                            post_site: tip,
                                            axon_seg_idx: Some(asi),
                                            dend_seg_idx: Some(seg_idx),
                                            bent: false,
                                            stimuli: 1.0,
                                        }));
                                        *pair_counts
                                            .entry(pack_neuron_pair(al, aj, l_idx, j))
                                            .or_insert(0) += 1;
                                        if let Some(post_i) = post_idx {
                                            if let Some(list) =
                                                connected_pre_by_post.get_mut(post_i)
                                            {
                                                *list.entry(pre_i).or_insert(0) += 1;
                                            }
                                        }
                                    }
                                    made_connection = true;
                                    break;
                                } else {
                                    stats.contact_too_far += 1;
                                }
                            }
                            if made_connection || budget_exhausted {
                                break;
                            }
                        }
                    }
                    pre_probe_time += pre_probe_start.elapsed();
                    if made_connection {
                        continue;
                    }

                    let max_checks_upper = if total_neurons > 0 {
                        (16.0 + libm::logf(total_neurons as f32).max(1.0) * 12.0).clamp(16.0, 96.0)
                    } else {
                        96.0
                    };
                    let cap_f: f32 = (cap_base * energy_scale).round();
                    let max_checks_per_tip = if low_energy_probe {
                        cap_f.clamp(2.0_f32, (max_checks_upper * 0.35).max(6.0_f32)) as usize
                    } else {
                        cap_f.clamp(8.0_f32, max_checks_upper) as usize
                    };
                    let mut checks_for_tip = 0usize;
                    let prev_candidates = stats.contact_candidates;
                    let candidate_collection_start = std::time::Instant::now();
                    axon_index.collect_candidates_bounded(
                        tip,
                        contact_dist,
                        max_checks_per_tip,
                        &mut axon_candidates,
                        &mut candidate_seen,
                    );
                    candidate_collection_time += candidate_collection_start.elapsed();

                    let candidate_evaluation_start = std::time::Instant::now();
                    'contact_search: for seg in axon_candidates.iter() {
                        let al = seg.l;
                        let aj = seg.j;
                        let asi = seg.si;
                        if let Some(budget) = contact_check_budget {
                            if stats.contact_checks >= budget {
                                budget_exhausted = true;
                                break 'contact_search;
                            }
                        }
                        stats.contact_checks += 1;
                        checks_for_tip += 1;
                        if checks_for_tip >= max_checks_per_tip {
                            stats.contact_tip_cap_hits += 1;
                            break 'contact_search;
                        }
                        if !is_output && al == l_idx && aj == j {
                            stats.contact_self_skips += 1;
                            continue;
                        }
                        let pre_neuron_idx = if al == -1 {
                            neuron_index_sensory.get(aj).copied()
                        } else if al == num_layers as isize {
                            neuron_index_output.get(aj).copied()
                        } else {
                            neuron_index_hidden
                                .get(al as usize)
                                .and_then(|layer| layer.get(aj).copied())
                        };
                        if let (Some(pre_i), Some(post_i)) = (pre_neuron_idx, post_idx) {
                            if !pre_full_marks.is_empty() && pre_full_marks[pre_i] == tip_mark {
                                continue;
                            }
                            if let Some(list) = connected_pre_by_post.get(post_i) {
                                if list.get(&pre_i).copied().unwrap_or(0) >= pair_cap {
                                    stats.contact_existing_skips += 1;
                                    if !pre_full_marks.is_empty() {
                                        pre_full_marks[pre_i] = tip_mark;
                                    }
                                    continue;
                                }
                            }
                        }
                        if is_pair_full(&pair_counts, pack_neuron_pair(al, aj, l_idx, j), pair_cap)
                        {
                            stats.contact_existing_skips += 1;
                            if let Some(pre_i) = pre_neuron_idx {
                                if !pre_full_marks.is_empty() {
                                    pre_full_marks[pre_i] = tip_mark;
                                }
                            }
                            continue;
                        }
                        stats.contact_candidates += 1;

                        // Only allow connections between compatible layers based on current topology mapping
                        let mut migration_idx: Option<usize> = None;
                        let compatible = if al == -1 {
                            if l_idx != in_l as isize {
                                false
                            } else if aj < sensory_conn_counts.len()
                                && sensory_conn_counts[aj] >= config.max_sensory_connections
                            {
                                let mut best_si = None;
                                let mut max_d2 = -1.0;
                                for &si in &sensory_syn_indices[aj] {
                                    let d2 = self.synapses[si]
                                        .pre_site
                                        .dist_sq(self.synapses[si].post_site);
                                    if d2 > max_d2 {
                                        max_d2 = d2;
                                        best_si = Some(si);
                                    }
                                }
                                if let Some(si) = best_si {
                                    let aseg = &self.sensory_axons[aj].segments[asi];
                                    let (new_d2, _) =
                                        dist2_point_to_segment(tip, aseg.from, aseg.to);
                                    let tip_e = self.energy_at(tip, attraction_r, kernel_k);
                                    if tip_e > 0.2
                                        && new_d2 < max_d2 * 0.7
                                        && migration_gate.admits(
                                            &self.synapses,
                                            &synapse_effective,
                                            si,
                                            l_idx,
                                            j,
                                        )
                                    {
                                        migration_idx = Some(si);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                l_idx == in_l as isize
                            }
                        } else if is_output {
                            if al != out_l as isize {
                                false
                            } else if j < output_conn_counts.len()
                                && output_conn_counts[j] >= config.max_output_connections
                            {
                                let mut best_si = None;
                                let mut max_d2 = -1.0;
                                for &si in &output_syn_indices[j] {
                                    let d2 = self.synapses[si]
                                        .pre_site
                                        .dist_sq(self.synapses[si].post_site);
                                    if d2 > max_d2 {
                                        max_d2 = d2;
                                        best_si = Some(si);
                                    }
                                }
                                if let Some(si) = best_si {
                                    let aseg = &self.axons[al as usize][aj].segments[asi];
                                    let (new_d2, _) =
                                        dist2_point_to_segment(tip, aseg.from, aseg.to);
                                    let tip_e = self.energy_at(tip, attraction_r, kernel_k);
                                    if tip_e > 0.2
                                        && new_d2 < max_d2 * 0.7
                                        && migration_gate.admits(
                                            &self.synapses,
                                            &synapse_effective,
                                            si,
                                            l_idx,
                                            j,
                                        )
                                    {
                                        migration_idx = Some(si);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                true
                            }
                        } else {
                            (l_idx == al + 1) || (al == l_idx + 1) || (is_aarnn && l_idx == al)
                        };
                        if !compatible {
                            stats.contact_incompatible += 1;
                            continue;
                        }

                        let aseg = if al == -1 {
                            &self.sensory_axons[aj].segments[asi]
                        } else {
                            &self.axons[al as usize][aj].segments[asi]
                        };
                        let contact2 = contact_dist * contact_dist;
                        let (d2, proj) = dist2_point_to_segment(tip, aseg.from, aseg.to);
                        if d2 < contact2 {
                            let pre_neuron_idx = if al == -1 {
                                neuron_index_sensory.get(aj).copied()
                            } else if al == num_layers as isize {
                                neuron_index_output.get(aj).copied()
                            } else {
                                neuron_index_hidden
                                    .get(al as usize)
                                    .and_then(|layer| layer.get(aj).copied())
                            };
                            let post_neuron_idx = if l_idx == -1 {
                                neuron_index_sensory.get(j).copied()
                            } else if l_idx == num_layers as isize {
                                neuron_index_output.get(j).copied()
                            } else {
                                neuron_index_hidden
                                    .get(l_idx as usize)
                                    .and_then(|layer| layer.get(j).copied())
                            };
                            if is_aarnn && max_conn_per_neuron > 0 {
                                if let (Some(pre_i), Some(post_i)) =
                                    (pre_neuron_idx, post_neuron_idx)
                                {
                                    let pre_ok =
                                        allow_conn_soft(conn_counts[pre_i], max_conn_per_neuron);
                                    let post_ok =
                                        allow_conn_soft(conn_counts[post_i], max_conn_per_neuron);
                                    if !(pre_ok && post_ok) && migration_idx.is_none() {
                                        stats.contact_rejected_cap += 1;
                                        continue;
                                    }
                                    let pre_needs_close = close_neighbor_target > 0
                                        && close_conn_counts[pre_i] < close_neighbor_target;
                                    let post_needs_close = close_neighbor_target > 0
                                        && close_conn_counts[post_i] < close_neighbor_target;
                                    if !migration_idx.is_some()
                                        && ((pre_needs_close
                                            && !is_close_neighbor(&close_neighbors[pre_i], post_i))
                                            || (post_needs_close
                                                && !is_close_neighbor(
                                                    &close_neighbors[post_i],
                                                    pre_i,
                                                )))
                                    {
                                        stats.contact_rejected_close += 1;
                                        continue;
                                    }

                                    if let Some(si) = migration_idx {
                                        let old_pre_l = self.synapses[si].pre_layer();
                                        let old_pre_id = self.synapses[si].pre_id();
                                        let old_post_l = self.synapses[si].post_layer();
                                        let old_post_id = self.synapses[si].post_id();

                                        let old_pair_key = pack_neuron_pair(
                                            old_pre_l,
                                            old_pre_id,
                                            old_post_l,
                                            old_post_id,
                                        );
                                        if let Some(count) = pair_counts.get_mut(&old_pair_key) {
                                            if *count > 0 {
                                                *count -= 1;
                                            }
                                        }

                                        if let (Some(pre_idx_old), Some(post_idx_old)) = (
                                            index_of(old_pre_l, old_pre_id),
                                            index_of(old_post_l, old_post_id),
                                        ) {
                                            conn_counts[pre_idx_old] =
                                                conn_counts[pre_idx_old].saturating_sub(1);
                                            conn_counts[post_idx_old] =
                                                conn_counts[post_idx_old].saturating_sub(1);
                                        }

                                        migration_gate.record(
                                            &self.synapses,
                                            &synapse_effective,
                                            si,
                                            l_idx,
                                            j,
                                        );
                                        res.migrations.push(MigrationInfo {
                                            syn_idx: si,
                                            new_pre_l: al,
                                            new_pre_id: aj,
                                            new_post_l: l_idx,
                                            new_post_id: j,
                                            new_dsi: seg_idx,
                                            new_asi: asi,
                                            new_pre_site: proj,
                                            new_post_site: tip,
                                        });

                                        if al == -1 {
                                            nm_log!(
                                                "[info] sensory connection migration planned (spatial): sensory:{} moves to hidden {}:{} (closer target)",
                                                aj,
                                                l_idx,
                                                j
                                            );
                                        } else if is_output {
                                            nm_log!(
                                                "[info] output connection migration planned (spatial): hidden {}:{} moves to output:{} (closer target)",
                                                al,
                                                aj,
                                                j
                                            );
                                        } else {
                                            nm_log!(
                                                "[info] synapse migration planned (spatial): {}:{} -> {}:{} (closer target)",
                                                al,
                                                aj,
                                                l_idx,
                                                j
                                            );
                                        }
                                    }

                                    conn_counts[pre_i] += 1;
                                    conn_counts[post_i] += 1;
                                    if close_neighbor_target > 0 {
                                        if is_close_neighbor(&close_neighbors[pre_i], post_i) {
                                            close_conn_counts[pre_i] += 1;
                                        }
                                        if is_close_neighbor(&close_neighbors[post_i], pre_i) {
                                            close_conn_counts[post_i] += 1;
                                        }
                                    }
                                }
                            }

                            stats.contact_successes += 1;
                            let w = config.initial_synaptic_weight;

                            if migration_idx.is_none() {
                                res.new_connections.push((al, aj, l_idx, j, w));

                                if al == -1 && aj < sensory_conn_counts.len() {
                                    sensory_conn_counts[aj] += 1;
                                }
                                if is_output && j < output_conn_counts.len() {
                                    output_conn_counts[j] += 1;
                                }

                                let pre_name = if al == -1 {
                                    "sensory".to_string()
                                } else {
                                    format!("hidden {}", al)
                                };
                                let post_name = if is_output {
                                    "output".to_string()
                                } else {
                                    format!("hidden {}", l_idx)
                                };
                                nm_log!(
                                    "[trace] synapse made: {}:{} -> {}:{} - physical contact detected",
                                    pre_name,
                                    aj,
                                    post_name,
                                    j
                                );

                                observe_hit!("morphology/synapse_formed");
                                new_syns.push(Synapse::from(SynapseSpec {
                                    kind: if al == -1 {
                                        SynKind::In
                                    } else if is_output {
                                        SynKind::Out
                                    } else if al < l_idx {
                                        SynKind::HiddenFwd
                                    } else if al > l_idx {
                                        SynKind::HiddenBwd
                                    } else {
                                        SynKind::HiddenRec
                                    },
                                    pre_layer: al,
                                    pre_id: aj,
                                    post_layer: l_idx,
                                    post_id: j,
                                    pre_site: proj,
                                    post_site: tip,
                                    axon_seg_idx: Some(asi),
                                    dend_seg_idx: Some(seg_idx),
                                    bent: false,
                                    stimuli: 1.0,
                                }));
                                *pair_counts
                                    .entry(pack_neuron_pair(al, aj, l_idx, j))
                                    .or_insert(0) += 1;
                                if let (Some(pre_i), Some(post_i)) =
                                    (pre_neuron_idx, post_neuron_idx)
                                {
                                    if let Some(list) = connected_pre_by_post.get_mut(post_i) {
                                        *list.entry(pre_i).or_insert(0) += 1;
                                    }
                                }
                            }
                            break 'contact_search;
                        } else {
                            stats.contact_too_far += 1;
                        }
                    }
                    candidate_evaluation_time += candidate_evaluation_start.elapsed();
                    let fallback_probe_start = std::time::Instant::now();
                    if stats.contact_candidates == prev_candidates && !small_net_segments.is_empty()
                    {
                        let probe_limit = 4usize;
                        let probe_contact2 = contact_dist * contact_dist * 6.25;
                        let mut probes = 0usize;
                        while probes < probe_limit {
                            let mut picked = None;
                            let post_idx = if l_idx == -1 {
                                neuron_index_sensory.get(j).copied()
                            } else if l_idx == num_layers as isize {
                                neuron_index_output.get(j).copied()
                            } else {
                                neuron_index_hidden
                                    .get(l_idx as usize)
                                    .and_then(|layer| layer.get(j).copied())
                            };
                            if let Some(total) =
                                Some(small_net_axon_by_neuron.len()).filter(|v| *v > 1)
                            {
                                for _ in 0..total {
                                    let idx = probe_rr % total;
                                    probe_rr = probe_rr.wrapping_add(1);
                                    if Some(idx) == post_idx {
                                        continue;
                                    }
                                    if let Some(post_i) = post_idx {
                                        if let Some(list) = connected_pre_by_post.get(post_i) {
                                            if list.get(&idx).copied().unwrap_or(0) >= pair_cap {
                                                continue;
                                            }
                                        }
                                    }
                                    if small_net_axon_by_neuron[idx].is_empty() {
                                        continue;
                                    }
                                    let segs = &small_net_axon_by_neuron[idx];
                                    let seg_idx = fastrand::usize(..segs.len());
                                    picked = Some(segs[seg_idx]);
                                    break;
                                }
                            }
                            let (al, aj, asi) = picked.unwrap_or_else(|| {
                                let idx = fastrand::usize(..small_net_segments.len());
                                small_net_segments[idx]
                            });
                            if !is_output && al == l_idx && aj == j {
                                stats.contact_self_skips += 1;
                                probes += 1;
                                continue;
                            }
                            stats.contact_checks += 1;
                            stats.contact_probe_checks += 1;
                            let pre_neuron_idx = if al == -1 {
                                neuron_index_sensory.get(aj).copied()
                            } else if al == num_layers as isize {
                                neuron_index_output.get(aj).copied()
                            } else {
                                neuron_index_hidden
                                    .get(al as usize)
                                    .and_then(|layer| layer.get(aj).copied())
                            };
                            if let (Some(pre_i), Some(post_i)) = (pre_neuron_idx, post_idx) {
                                if !pre_full_marks.is_empty() && pre_full_marks[pre_i] == tip_mark {
                                    probes += 1;
                                    continue;
                                }
                                if let Some(list) = connected_pre_by_post.get(post_i) {
                                    if list.get(&pre_i).copied().unwrap_or(0) >= pair_cap {
                                        stats.contact_existing_skips += 1;
                                        if !pre_full_marks.is_empty() {
                                            pre_full_marks[pre_i] = tip_mark;
                                        }
                                        probes += 1;
                                        continue;
                                    }
                                }
                            }
                            if is_pair_full(
                                &pair_counts,
                                pack_neuron_pair(al, aj, l_idx, j),
                                pair_cap,
                            ) {
                                stats.contact_existing_skips += 1;
                                if let Some(pre_i) = pre_neuron_idx {
                                    if !pre_full_marks.is_empty() {
                                        pre_full_marks[pre_i] = tip_mark;
                                    }
                                }
                                probes += 1;
                                continue;
                            }
                            stats.contact_candidates += 1;

                            let mut migration_idx: Option<usize> = None;
                            let compatible = if al == -1 {
                                if l_idx != in_l as isize {
                                    false
                                } else if aj < sensory_conn_counts.len()
                                    && sensory_conn_counts[aj] >= config.max_sensory_connections
                                {
                                    let mut best_si = None;
                                    let mut max_d2 = -1.0;
                                    for &si in &sensory_syn_indices[aj] {
                                        let d2 = self.synapses[si]
                                            .pre_site
                                            .dist_sq(self.synapses[si].post_site);
                                        if d2 > max_d2 {
                                            max_d2 = d2;
                                            best_si = Some(si);
                                        }
                                    }
                                    if let Some(si) = best_si {
                                        let aseg = &self.sensory_axons[aj].segments[asi];
                                        let (new_d2, _) =
                                            dist2_point_to_segment(tip, aseg.from, aseg.to);
                                        let tip_e = self.energy_at(tip, attraction_r, kernel_k);
                                        if tip_e > 0.2
                                            && new_d2 < max_d2 * 0.7
                                            && migration_gate.admits(
                                                &self.synapses,
                                                &synapse_effective,
                                                si,
                                                l_idx,
                                                j,
                                            )
                                        {
                                            migration_idx = Some(si);
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    true
                                }
                            } else if is_output {
                                if al != out_l as isize {
                                    false
                                } else if j < output_conn_counts.len()
                                    && output_conn_counts[j] >= config.max_output_connections
                                {
                                    let mut best_si = None;
                                    let mut max_d2 = -1.0;
                                    for &si in &output_syn_indices[j] {
                                        let d2 = self.synapses[si]
                                            .pre_site
                                            .dist_sq(self.synapses[si].post_site);
                                        if d2 > max_d2 {
                                            max_d2 = d2;
                                            best_si = Some(si);
                                        }
                                    }
                                    if let Some(si) = best_si {
                                        let aseg = &self.axons[al as usize][aj].segments[asi];
                                        let (new_d2, _) =
                                            dist2_point_to_segment(tip, aseg.from, aseg.to);
                                        let tip_e = self.energy_at(tip, attraction_r, kernel_k);
                                        if tip_e > 0.2
                                            && new_d2 < max_d2 * 0.7
                                            && migration_gate.admits(
                                                &self.synapses,
                                                &synapse_effective,
                                                si,
                                                l_idx,
                                                j,
                                            )
                                        {
                                            migration_idx = Some(si);
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    true
                                }
                            } else {
                                (l_idx == al + 1) || (al == l_idx + 1) || (is_aarnn && l_idx == al)
                            };
                            if !compatible {
                                stats.contact_incompatible += 1;
                                probes += 1;
                                continue;
                            }

                            let aseg = if al == -1 {
                                &self.sensory_axons[aj].segments[asi]
                            } else {
                                &self.axons[al as usize][aj].segments[asi]
                            };
                            let (d2, proj) = dist2_point_to_segment(tip, aseg.from, aseg.to);
                            if d2 < probe_contact2 {
                                let pre_neuron_idx = if al == -1 {
                                    neuron_index_sensory.get(aj).copied()
                                } else if al == num_layers as isize {
                                    neuron_index_output.get(aj).copied()
                                } else {
                                    neuron_index_hidden
                                        .get(al as usize)
                                        .and_then(|layer| layer.get(aj).copied())
                                };
                                let post_neuron_idx = if l_idx == -1 {
                                    neuron_index_sensory.get(j).copied()
                                } else if l_idx == num_layers as isize {
                                    neuron_index_output.get(j).copied()
                                } else {
                                    neuron_index_hidden
                                        .get(l_idx as usize)
                                        .and_then(|layer| layer.get(j).copied())
                                };

                                if is_aarnn && max_conn_per_neuron > 0 {
                                    if let (Some(pre_i), Some(post_i)) =
                                        (pre_neuron_idx, post_neuron_idx)
                                    {
                                        let pre_ok = allow_conn_soft(
                                            conn_counts[pre_i],
                                            max_conn_per_neuron,
                                        );
                                        let post_ok = allow_conn_soft(
                                            conn_counts[post_i],
                                            max_conn_per_neuron,
                                        );
                                        if !(pre_ok && post_ok) && migration_idx.is_none() {
                                            // Reject
                                            probes += 1;
                                            continue;
                                        }

                                        if let Some(si) = migration_idx {
                                            let old_pre_l = self.synapses[si].pre_layer();
                                            let old_pre_id = self.synapses[si].pre_id();
                                            let old_post_l = self.synapses[si].post_layer();
                                            let old_post_id = self.synapses[si].post_id();

                                            let old_pair_key = pack_neuron_pair(
                                                old_pre_l,
                                                old_pre_id,
                                                old_post_l,
                                                old_post_id,
                                            );
                                            if let Some(count) = pair_counts.get_mut(&old_pair_key)
                                            {
                                                if *count > 0 {
                                                    *count -= 1;
                                                }
                                            }

                                            if let (Some(pre_idx_old), Some(post_idx_old)) = (
                                                index_of(old_pre_l, old_pre_id),
                                                index_of(old_post_l, old_post_id),
                                            ) {
                                                conn_counts[pre_idx_old] =
                                                    conn_counts[pre_idx_old].saturating_sub(1);
                                                conn_counts[post_idx_old] =
                                                    conn_counts[post_idx_old].saturating_sub(1);
                                            }

                                            migration_gate.record(
                                                &self.synapses,
                                                &synapse_effective,
                                                si,
                                                l_idx,
                                                j,
                                            );
                                            res.migrations.push(MigrationInfo {
                                                syn_idx: si,
                                                new_pre_l: al,
                                                new_pre_id: aj,
                                                new_post_l: l_idx,
                                                new_post_id: j,
                                                new_dsi: seg_idx,
                                                new_asi: asi,
                                                new_pre_site: proj,
                                                new_post_site: tip,
                                            });

                                            if al == -1 {
                                                nm_log!(
                                                    "[info] sensory connection migration planned (exploratory): sensory:{} moves to hidden {}:{} (closer target)",
                                                    aj,
                                                    l_idx,
                                                    j
                                                );
                                            } else if is_output {
                                                nm_log!(
                                                    "[info] output connection migration planned (exploratory): hidden {}:{} moves to output:{} (closer target)",
                                                    al,
                                                    aj,
                                                    j
                                                );
                                            } else {
                                                nm_log!(
                                                    "[info] synapse migration planned (exploratory): {}:{} -> {}:{} (closer target)",
                                                    al,
                                                    aj,
                                                    l_idx,
                                                    j
                                                );
                                            }
                                        }

                                        conn_counts[pre_i] += 1;
                                        conn_counts[post_i] += 1;
                                    }
                                }

                                stats.contact_successes += 1;
                                let w = config.initial_synaptic_weight;

                                if migration_idx.is_none() {
                                    res.new_connections.push((al, aj, l_idx, j, w));
                                    if al == -1 && aj < sensory_conn_counts.len() {
                                        sensory_conn_counts[aj] += 1;
                                    }
                                    if is_output && j < output_conn_counts.len() {
                                        output_conn_counts[j] += 1;
                                    }
                                    if is_trace && trace_synapse_count < 100 {
                                        trace_synapse_count += 1;
                                        let pre_name = if al == -1 {
                                            "sensory".to_string()
                                        } else {
                                            format!("hidden {}", al)
                                        };
                                        let post_name = if is_output {
                                            "output".to_string()
                                        } else {
                                            format!("hidden {}", l_idx)
                                        };
                                        nm_log!(
                                            "[trace] synapse made (probe): {}:{} -> {}:{} - exploratory contact",
                                            pre_name,
                                            aj,
                                            post_name,
                                            j
                                        );
                                    }
                                    observe_hit!("morphology/synapse_formed");
                                    new_syns.push(Synapse::from(SynapseSpec {
                                        kind: if al == -1 {
                                            SynKind::In
                                        } else if is_output {
                                            SynKind::Out
                                        } else if al < l_idx {
                                            SynKind::HiddenFwd
                                        } else if al > l_idx {
                                            SynKind::HiddenBwd
                                        } else {
                                            SynKind::HiddenRec
                                        },
                                        pre_layer: al,
                                        pre_id: aj,
                                        post_layer: l_idx,
                                        post_id: j,
                                        pre_site: proj,
                                        post_site: tip,
                                        axon_seg_idx: Some(asi),
                                        dend_seg_idx: Some(seg_idx),
                                        bent: false,
                                        stimuli: 1.0,
                                    }));
                                    *pair_counts
                                        .entry(pack_neuron_pair(al, aj, l_idx, j))
                                        .or_insert(0) += 1;
                                    if let (Some(pre_i), Some(post_i)) =
                                        (pre_neuron_idx, post_neuron_idx)
                                    {
                                        if let Some(list) = connected_pre_by_post.get_mut(post_i) {
                                            *list.entry(pre_i).or_insert(0) += 1;
                                        }
                                    }
                                }
                                break;
                            } else {
                                stats.contact_too_far += 1;
                            }
                            probes += 1;
                        }
                    }
                    fallback_probe_time += fallback_probe_start.elapsed();
                    if budget_exhausted {
                        break;
                    }
                }
                if budget_exhausted {
                    break;
                }
            }
            if budget_exhausted {
                break 'contact_all;
            }
        }

        crate::obs::Metrics::global()
            .record("morphology/evolve/contact_detection", phase_start.elapsed());
        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/index_collection",
            candidate_collection_time,
        );
        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/pre_probe",
            pre_probe_time,
        );
        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/candidate_evaluation",
            candidate_evaluation_time,
        );
        crate::obs::Metrics::global().record(
            "morphology/evolve/contact_detection/fallback_probe",
            fallback_probe_time,
        );
        phase_start = std::time::Instant::now();

        // Apply sprouting and new connections
        for (l, j, branch) in new_dendrite_branches {
            if l == -1 {
                self.sensory_dendrites[j].tree.branches.push(branch);
            } else if l == num_layers as isize {
                self.output_dendrites[j].tree.branches.push(branch);
            } else {
                self.dendrites[l as usize][j].tree.branches.push(branch);
            }
        }
        for (l, j, seg) in new_axon_branches {
            if l == -1 {
                self.sensory_axons[j].segments.push(seg);
            } else if l == num_layers as isize {
                self.output_axons[j].segments.push(seg);
            } else {
                self.axons[l as usize][j].segments.push(seg);
            }
        }
        for syn in new_syns {
            // Final deduplication before adding to flat vector
            let pair_key = pack_neuron_pair(
                syn.pre_layer(),
                syn.pre_id(),
                syn.post_layer(),
                syn.post_id(),
            );
            if accepted_pairs.insert(pair_key, ()).is_none() {
                let si = self.synapses.len();
                // Link segment to synapse
                if let Some(asi) = syn.axon_seg_idx() {
                    if syn.pre_layer() == -1 {
                        if syn.pre_id() < self.sensory_axons.len()
                            && asi < self.sensory_axons[syn.pre_id()].segments.len()
                        {
                            self.sensory_axons[syn.pre_id()].segments[asi].syn_index = Some(si);
                        }
                    } else if syn.pre_layer() == num_layers as isize {
                        if syn.pre_id() < self.output_axons.len()
                            && asi < self.output_axons[syn.pre_id()].segments.len()
                        {
                            self.output_axons[syn.pre_id()].segments[asi].syn_index = Some(si);
                        }
                    } else if syn.pre_layer() >= 0 && (syn.pre_layer() as usize) < self.axons.len()
                    {
                        let l = syn.pre_layer() as usize;
                        if syn.pre_id() < self.axons[l].len()
                            && asi < self.axons[l][syn.pre_id()].segments.len()
                        {
                            self.axons[l][syn.pre_id()].segments[asi].syn_index = Some(si);
                        }
                    }
                }
                if let Some(dsi) = syn.dend_seg_idx() {
                    if syn.post_layer() == -1 {
                        if syn.post_id() < self.sensory_dendrites.len()
                            && dsi < self.sensory_dendrites[syn.post_id()].tree.branches.len()
                        {
                            self.sensory_dendrites[syn.post_id()].tree.branches[dsi].syn_index =
                                Some(si);
                        }
                    } else if syn.post_layer() == num_layers as isize {
                        if syn.post_id() < self.output_dendrites.len()
                            && dsi < self.output_dendrites[syn.post_id()].tree.branches.len()
                        {
                            self.output_dendrites[syn.post_id()].tree.branches[dsi].syn_index =
                                Some(si);
                        }
                    } else if syn.post_layer() >= 0
                        && (syn.post_layer() as usize) < self.dendrites.len()
                    {
                        let l = syn.post_layer() as usize;
                        if syn.post_id() < self.dendrites[l].len()
                            && dsi < self.dendrites[l][syn.post_id()].tree.branches.len()
                        {
                            self.dendrites[l][syn.post_id()].tree.branches[dsi].syn_index =
                                Some(si);
                        }
                    }
                }
                migration_gate.note_new_contact(syn.post_layer(), syn.post_id());
                self.synapses.push(syn);
            }
        }

        // Post-pass conservative migration repair for capped sensory/output connections
        // If an existing synapse has a much closer eligible partner, plan a migration.
        {
            let contact2 = contact_dist * contact_dist;
            // Sensory -> Hidden layer
            let syn_by_sens = sensory_contacts_by_sensor(&self.synapses);

            // Pre-calculate dendrite candidate positions for in_l
            let dend_cands_in = if in_l < self.dendrites.len() {
                self.dendrites[in_l]
                    .iter()
                    .enumerate()
                    .map(|(j, d)| {
                        d.tree
                            .branches
                            .get(0)
                            .map(|b| b.from)
                            .unwrap_or(self.somas[in_l][j].pos)
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };

            for (sens_id, sis) in syn_by_sens {
                if sis.is_empty() {
                    continue;
                }
                // Only consider when at cap (or above)
                if config.max_sensory_connections > 0 && sis.len() >= config.max_sensory_connections
                {
                    for &si in &sis {
                        let s = &self.synapses[si];
                        if s.post_layer() != in_l as isize {
                            continue;
                        }
                        let pre_p = s.pre_site;
                        let cur_post = s.post_id();
                        let cur_post_p = if cur_post < dend_cands_in.len() {
                            dend_cands_in[cur_post]
                        } else {
                            self.somas[in_l][cur_post].pos
                        };
                        let cur_d2 = pre_p.dist_sq(cur_post_p);
                        let mut best_j = cur_post;
                        let mut best_d2 = cur_d2;

                        for (j, &cand_p) in dend_cands_in.iter().enumerate() {
                            if j == cur_post {
                                continue;
                            }
                            let d2 = pre_p.dist_sq(cand_p);
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best_j = j;
                            }
                        }
                        let tip_e = self.energy_at(pre_p, attraction_r, kernel_k);
                        // nm_log!("[DEBUG] post-fallback sensory eval: si={} cur_post={} cur_d2={:.6} best_j={} best_d2={:.6} contact2={:.6} tip_e={:.4}", si, cur_post, cur_d2, best_j, best_d2, contact2, tip_e);
                        if best_j != cur_post
                            && best_d2 < cur_d2 * 0.7
                            && best_d2 < contact2
                            && tip_e > 0.2
                            && migration_gate.admit(
                                &self.synapses,
                                &synapse_effective,
                                si,
                                in_l as isize,
                                best_j,
                            )
                        {
                            // Plan migration
                            let new_dsi = 0usize.min(
                                self.dendrites[in_l][best_j]
                                    .tree
                                    .branches
                                    .len()
                                    .saturating_sub(1),
                            );
                            let new_post_site = if let Some(seg) =
                                self.dendrites[in_l][best_j].tree.branches.get(new_dsi)
                            {
                                seg.from
                            } else {
                                self.somas[in_l][best_j].pos
                            };
                            SENSORY_MIGRATION_LOG.note(si, cur_post, best_j, (cur_d2, best_d2));
                            res.migrations.push(MigrationInfo {
                                syn_idx: si,
                                new_pre_l: -1,
                                new_pre_id: sens_id,
                                new_post_l: in_l as isize,
                                new_post_id: best_j,
                                new_dsi,
                                new_asi: s.axon_seg_idx().unwrap_or(0),
                                new_pre_site: pre_p,
                                new_post_site,
                            });
                        }
                    }
                }
            }
            // Output <- Hidden layer
            let syn_by_out = output_contacts_by_output(&self.synapses, num_layers);

            // Pre-calculate axon candidate positions for all hidden layers
            let axon_cands_by_layer: Vec<Vec<Point3>> = self
                .axons
                .iter()
                .enumerate()
                .map(|(l, layer)| {
                    layer
                        .iter()
                        .enumerate()
                        .map(|(i, ax)| {
                            ax.segments
                                .get(0)
                                .map(|seg| seg.to)
                                .unwrap_or(self.somas[l][i].pos)
                        })
                        .collect()
                })
                .collect();

            for (out_id, sis) in syn_by_out {
                if sis.is_empty() {
                    continue;
                }
                if config.max_output_connections > 0 && sis.len() >= config.max_output_connections {
                    for &si in &sis {
                        let s = &self.synapses[si];
                        if s.pre_layer() < 0 {
                            continue;
                        }
                        let pre_l = s.pre_layer() as usize;
                        let pre_id = s.pre_id();
                        let post_p = s.post_site;

                        let cur_pre_p = if pre_l < axon_cands_by_layer.len()
                            && pre_id < axon_cands_by_layer[pre_l].len()
                        {
                            axon_cands_by_layer[pre_l][pre_id]
                        } else {
                            // Growth/pruning can invalidate a legacy synapse's
                            // hidden-neuron index before the maintenance pass
                            // migrates it. Preserve its last known endpoint
                            // instead of crashing the distributed worker.
                            self.somas
                                .get(pre_l)
                                .and_then(|layer| layer.get(pre_id))
                                .map(|soma| soma.pos)
                                .unwrap_or(s.pre_site)
                        };

                        let cur_d2 = post_p.dist_sq(cur_pre_p);
                        let mut best_i = pre_id;
                        let mut best_d2 = cur_d2;

                        if pre_l < axon_cands_by_layer.len() {
                            for (i, &cand_p) in axon_cands_by_layer[pre_l].iter().enumerate() {
                                if i == pre_id {
                                    continue;
                                }
                                let d2 = post_p.dist_sq(cand_p);
                                if d2 < best_d2 {
                                    best_d2 = d2;
                                    best_i = i;
                                }
                            }
                        }
                        let tip_e = self.energy_at(post_p, attraction_r, kernel_k);
                        // nm_log!("[DEBUG] post-fallback output eval: si={} cur_pre={} cur_d2={:.6} best_i={} best_d2={:.6} contact2={:.6} tip_e={:.4}", si, pre_id, cur_d2, best_i, best_d2, contact2, tip_e);
                        if best_i != pre_id
                            && best_d2 < cur_d2 * 0.7
                            && best_d2 < contact2
                            && tip_e > 0.2
                            && migration_gate.admit(
                                &self.synapses,
                                &synapse_effective,
                                si,
                                num_layers as isize,
                                out_id,
                            )
                        {
                            let new_asi = 0usize
                                .min(self.axons[pre_l][best_i].segments.len().saturating_sub(1));
                            let new_pre_site = if let Some(seg) =
                                self.axons[pre_l][best_i].segments.get(new_asi)
                            {
                                seg.to
                            } else {
                                self.somas[pre_l][best_i].pos
                            };
                            OUTPUT_MIGRATION_LOG.note(si, pre_id, best_i, (cur_d2, best_d2));
                            res.migrations.push(MigrationInfo {
                                syn_idx: si,
                                new_pre_l: pre_l as isize,
                                new_pre_id: best_i,
                                new_post_l: num_layers as isize,
                                new_post_id: out_id,
                                new_dsi: s.dend_seg_idx().unwrap_or(0),
                                new_asi,
                                new_pre_site,
                                new_post_site: post_p,
                            });
                        }
                    }
                }
            }
        }

        if should_log {
            let total_axons: usize = self.axons.iter().map(|l| l.len()).sum::<usize>()
                + self.sensory_axons.len()
                + self.output_axons.len();
            let total_dendrites: usize = self.dendrites.iter().map(|l| l.len()).sum::<usize>()
                + self.sensory_dendrites.len()
                + self.output_dendrites.len();
            let tip_avg = if stats.contact_tip_energy_count == 0 {
                0.0
            } else {
                stats.contact_tip_energy_sum / stats.contact_tip_energy_count as f32
            };
            if is_aarnn && stats.contact_tip_energy_count > 0 {
                let tuning = &mut state.tuning;
                let alpha = 0.05;
                let prev = tuning.ema;
                tuning.ema = prev * (1.0 - alpha) + tip_avg * alpha;
                tuning.dev = tuning.dev * 0.9 + (tip_avg - prev).abs() * 0.1;
                let tip_count = stats.contact_tip_energy_count.max(1) as f32;
                let cap_pressure = (stats.contact_tip_cap_hits as f32 / tip_count).clamp(0.0, 1.0);
                let too_far_ratio = if stats.contact_candidates == 0 {
                    0.0
                } else {
                    stats.contact_too_far as f32 / stats.contact_candidates as f32
                };
                let no_success = stats.contact_successes == 0;
                let zero_checks = stats.contact_checks == 0 || stats.contact_candidates == 0;
                let cap_reject_ratio = if stats.contact_candidates == 0 {
                    0.0
                } else {
                    stats.contact_rejected_cap as f32 / stats.contact_candidates as f32
                };
                if no_success && cap_reject_ratio > 0.05 {
                    tuning.cap_scale = (tuning.cap_scale * 1.05).clamp(0.3, 1.2);
                    tuning.skip_bias = (tuning.skip_bias * 0.98).clamp(1.0, 2.0);
                }
                let high_cap_pressure = cap_pressure > 0.6;
                let high_too_far = too_far_ratio > 0.4;
                if no_success && high_cap_pressure && high_too_far && tip_avg > ambient * 1.2 {
                    // Under-connected: allow deeper probing and relax skip bias.
                    tuning.cap_scale = (tuning.cap_scale * 1.10).clamp(0.3, 1.2);
                    tuning.skip_bias = (tuning.skip_bias * 0.98).clamp(1.0, 2.0);
                } else if zero_checks && stats.contact_skipped_low_energy > 0 {
                    // Over-skipping: relax to allow some contact search.
                    tuning.cap_scale = (tuning.cap_scale * 1.25).clamp(0.3, 1.2);
                    tuning.skip_bias = (tuning.skip_bias * 0.90).clamp(1.0, 2.0);
                } else if no_success
                    && (cap_pressure > 0.4
                        || too_far_ratio > 0.6
                        || stats.dendrite_sprout_successes == 0)
                {
                    tuning.cap_scale = (tuning.cap_scale * 0.85).clamp(0.3, 1.2);
                    tuning.skip_bias = (tuning.skip_bias * 1.05).clamp(1.0, 2.0);
                } else {
                    tuning.cap_scale = (tuning.cap_scale * 1.02).clamp(0.3, 1.2);
                    tuning.skip_bias = (tuning.skip_bias * 0.99).clamp(1.0, 2.0);
                }
            }
            let (t_ema, t_dev, t_cap, t_skip) = if is_aarnn {
                let tuning = state.tuning;
                (tuning.ema, tuning.dev, tuning.cap_scale, tuning.skip_bias)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            nm_log!(
                "[morpho] evolve {} - Axons: {} (sprouted {}/{}), Dendrites: {} (sprouted {}/{}, too_near {}, low_e {}), Synapses: {} (checks {}, candidates {}, incompatible {}, too_far {}, successes {}, rejected_cap {}, rejected_close {}, self_skips {}, exist_skips {}, post_cap_skips {}, probe_checks {}, skipped_low_e {}, cap_hits {}, tip_e avg {:.3} min {:.3} max {:.3}, tune_ema {:.3} tune_dev {:.3} cap_scale {:.2} skip_bias {:.2}, pair_cap {})",
                state.calls,
                total_axons,
                stats.axon_sprout_successes,
                stats.axon_sprout_attempts,
                total_dendrites,
                stats.dendrite_sprout_successes,
                stats.dendrite_sprout_attempts,
                stats.dendrite_sprout_too_near,
                stats.dendrite_sprout_low_energy,
                self.synapses.len(),
                stats.contact_checks,
                stats.contact_candidates,
                stats.contact_incompatible,
                stats.contact_too_far,
                stats.contact_successes,
                stats.contact_rejected_cap,
                stats.contact_rejected_close,
                stats.contact_self_skips,
                stats.contact_existing_skips,
                stats.contact_post_cap_skips,
                stats.contact_probe_checks,
                stats.contact_skipped_low_energy,
                stats.contact_tip_cap_hits,
                tip_avg,
                stats.contact_tip_energy_min,
                stats.contact_tip_energy_max,
                t_ema,
                t_dev,
                t_cap,
                t_skip,
                pair_cap
            );

            if is_trace {
                let avg_stimuli = if self.synapses.is_empty() {
                    0.0
                } else {
                    self.synapses.iter().map(|s| s.stimuli).sum::<f32>()
                        / self.synapses.len() as f32
                };
                nm_log!(
                    "[trace] summary: synapses={}, avg_stimuli={:.4}, broken_this_step={}",
                    self.synapses.len(),
                    avg_stimuli,
                    res.broken_connections.len()
                );
            }
        }

        // Apply planned migrations (none when migration is disabled: the
        // contact that would have replaced a synapse is simply not made).
        if !config.morpho_synapse_migration_enabled {
            res.migrations.clear();
        }
        // A migration withdraws a contact from its origin, so it follows the
        // elimination rules (F2, F3).
        retain_admissible_migrations(
            &self.synapses,
            &synapse_effective,
            &mut res.migrations,
            ctx.synapse_elimination_allowed,
        );
        for mig in &res.migrations {
            let si = mig.syn_idx;
            let old_pre_l = self.synapses[si].pre_layer();
            let old_pre_id = self.synapses[si].pre_id();
            let old_post_l = self.synapses[si].post_layer();
            let old_post_id = self.synapses[si].post_id();
            let old_asi = self.synapses[si].axon_seg_idx();
            let old_dsi = self.synapses[si].dend_seg_idx();

            // The weight moves with the contact. The origin pair loses its
            // weight only if no other contact is left on it (reconciled at
            // the end of the call).
            let old_pair = (old_pre_l, old_pre_id, old_post_l, old_post_id);
            let new_pair = (
                mig.new_pre_l,
                mig.new_pre_id,
                mig.new_post_l,
                mig.new_post_id,
            );
            if old_pair != new_pair {
                res.moved_connections.push((old_pair, new_pair));
                res.broken_connections.push(old_pair);
            }

            // 1. Clear old indices
            if let Some(oasi) = old_asi {
                if old_pre_l == -1 {
                    if let Some(ax) = self.sensory_axons.get_mut(old_pre_id) {
                        if let Some(seg) = ax.segments.get_mut(oasi) {
                            seg.syn_index = None;
                        }
                    }
                } else if old_pre_l >= 0 && old_pre_l < self.axons.len() as isize {
                    if let Some(ax) = self.axons[old_pre_l as usize].get_mut(old_pre_id) {
                        if let Some(seg) = ax.segments.get_mut(oasi) {
                            seg.syn_index = None;
                        }
                    }
                }
            }
            if let Some(odsi) = old_dsi {
                if old_post_l == num_layers as isize {
                    if let Some(dend) = self.output_dendrites.get_mut(old_post_id) {
                        if let Some(seg) = dend.tree.branches.get_mut(odsi) {
                            seg.syn_index = None;
                        }
                    }
                } else if old_post_l >= 0 && old_post_l < self.dendrites.len() as isize {
                    if let Some(dend) = self.dendrites[old_post_l as usize].get_mut(old_post_id) {
                        if let Some(seg) = dend.tree.branches.get_mut(odsi) {
                            seg.syn_index = None;
                        }
                    }
                }
            }

            // 2. Update synapse in place
            let syn = &mut self.synapses[si];
            syn.set_pre_layer(mig.new_pre_l);
            syn.set_pre_id(mig.new_pre_id);
            syn.set_post_layer(mig.new_post_l);
            syn.set_post_id(mig.new_post_id);
            syn.pre_site = mig.new_pre_site;
            syn.post_site = mig.new_post_site;
            syn.set_axon_seg_idx(Some(mig.new_asi));
            syn.set_dend_seg_idx(Some(mig.new_dsi));
            syn.stimuli = 1.0;

            // 3. Set new indices
            if syn.pre_layer() == -1 {
                if let Some(ax) = self.sensory_axons.get_mut(syn.pre_id()) {
                    if let Some(seg) = ax.segments.get_mut(mig.new_asi) {
                        seg.syn_index = Some(si);
                    }
                }
            } else if syn.pre_layer() >= 0 && syn.pre_layer() < self.axons.len() as isize {
                if let Some(ax) = self.axons[syn.pre_layer() as usize].get_mut(syn.pre_id()) {
                    if let Some(seg) = ax.segments.get_mut(mig.new_asi) {
                        seg.syn_index = Some(si);
                    }
                }
            }

            if syn.post_layer() == num_layers as isize {
                if let Some(dend) = self.output_dendrites.get_mut(syn.post_id()) {
                    if let Some(seg) = dend.tree.branches.get_mut(mig.new_dsi) {
                        seg.syn_index = Some(si);
                    }
                }
            } else if syn.post_layer() >= 0 && syn.post_layer() < self.dendrites.len() as isize {
                if let Some(dend) = self.dendrites[syn.post_layer() as usize].get_mut(syn.post_id())
                {
                    if let Some(seg) = dend.tree.branches.get_mut(mig.new_dsi) {
                        seg.syn_index = Some(si);
                    }
                }
            }
        }

        // Keep IO links alive during growth while remaining sparse:
        // each sensory/output keeps at least one connection when feasible.
        // Designed circuits switch this off (`growth_io_floor_enabled`).
        if is_aarnn && config.growth_enabled && config.growth_io_floor_enabled {
            let min_required_sensory = 1usize;
            let sensory_count = self.sensory_somas.len().min(config.num_sensory_neurons);
            let output_count = self.output_somas.len().min(config.num_output_neurons);
            let hidden_in_count = self.dendrites.get(in_l).map(|l| l.len()).unwrap_or(0);
            let hidden_out_count = self.axons.get(out_l).map(|l| l.len()).unwrap_or(0);
            let min_required_output =
                morphology_output_connectivity_floor(config, hidden_out_count);
            let sensory_cap = if config.max_sensory_connections == 0 {
                usize::MAX
            } else {
                config.max_sensory_connections
            };
            let output_cap_base = if config.max_output_connections == 0 {
                usize::MAX
            } else {
                config.max_output_connections
            };
            let output_cap = if output_cap_base == usize::MAX {
                usize::MAX
            } else {
                output_cap_base.max(min_required_output)
            };

            // The floor counts contacts that transmit. A contact whose pair has
            // no weight (a silent contact) is anatomy without input: the floor
            // first gives such a contact its efficacy back (as silent synapses
            // are unsilenced by receptor insertion; Isaac, Nicoll & Malenka
            // 1995, Neuron 15:427, doi:10.1016/0896-6273(95)90046-2), and only
            // then grows new contacts. Counting silent contacts left 58 of
            // nao_0's 65 motor outputs with contacts and no input (18 Dec).
            let mut sensory_conn_counts = vec![0usize; sensory_count];
            let mut sensory_targets = vec![HashSet::<usize>::new(); sensory_count];
            let mut sensory_silent: Vec<Vec<usize>> = vec![Vec::new(); sensory_count];
            let mut output_conn_counts = vec![0usize; output_count];
            let mut output_sources = vec![HashSet::<usize>::new(); output_count];
            let mut output_silent: Vec<Vec<usize>> = vec![Vec::new(); output_count];

            for (si, syn) in self.synapses.iter().enumerate() {
                let effective = synapse_effective.get(si).copied().unwrap_or(true);
                if syn.pre_layer() == -1
                    && syn.post_layer() == in_l as isize
                    && syn.pre_id() < sensory_count
                {
                    if sensory_targets[syn.pre_id()].insert(syn.post_id()) && !effective {
                        sensory_silent[syn.pre_id()].push(si);
                    }
                    if effective {
                        sensory_conn_counts[syn.pre_id()] += 1;
                    }
                }
                if syn.post_layer() == num_layers as isize
                    && syn.pre_layer() == out_l as isize
                    && syn.post_id() < output_count
                {
                    if output_sources[syn.post_id()].insert(syn.pre_id()) && !effective {
                        output_silent[syn.post_id()].push(si);
                    }
                    if effective {
                        output_conn_counts[syn.post_id()] += 1;
                    }
                }
            }
            for sens_id in 0..sensory_count {
                // Give the channel's silent contacts (highest trace first)
                // their efficacy back before growing new ones.
                if sensory_conn_counts[sens_id] < min_required_sensory {
                    let silent = &mut sensory_silent[sens_id];
                    silent.sort_by(|&a, &b| {
                        self.synapses[b]
                            .stimuli
                            .partial_cmp(&self.synapses[a].stimuli)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    for &si in silent.iter() {
                        if sensory_conn_counts[sens_id] >= min_required_sensory {
                            break;
                        }
                        let w = (config.initial_synaptic_weight * (0.8 + 0.4 * fastrand::f64()))
                            .max(0.01);
                        let syn = &mut self.synapses[si];
                        syn.stimuli = 1.0;
                        res.new_connections
                            .push((-1, sens_id, syn.post_layer(), syn.post_id(), w));
                        if let Some(flag) = synapse_effective.get_mut(si) {
                            *flag = true;
                        }
                        sensory_conn_counts[sens_id] += 1;
                    }
                }
                let current = sensory_conn_counts[sens_id];
                if hidden_in_count == 0 || current >= min_required_sensory || current >= sensory_cap
                {
                    continue;
                }
                let max_add = sensory_cap.saturating_sub(current);
                let needed = min_required_sensory.saturating_sub(current).min(max_add);
                if needed == 0 {
                    continue;
                }

                let sens_anchor = self
                    .sensory_somas
                    .get(sens_id)
                    .map(|s| s.pos)
                    .unwrap_or_default();
                let mut candidates: Vec<(usize, Point3, Point3, f32)> = Vec::new();
                for j in 0..hidden_in_count {
                    if sensory_targets[sens_id].contains(&j) {
                        continue;
                    }
                    let post_site = if in_l < self.dendrites.len() && j < self.dendrites[in_l].len()
                    {
                        let dend = &self.dendrites[in_l][j];
                        let mut best = self
                            .somas
                            .get(in_l)
                            .and_then(|l| l.get(j))
                            .map(|s| s.pos)
                            .unwrap_or_default();
                        let mut best_d2 = sens_anchor.dist_sq(best);
                        for seg in &dend.tree.branches {
                            let d2 = sens_anchor.dist_sq(seg.from);
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best = seg.from;
                            }
                        }
                        best
                    } else {
                        self.somas
                            .get(in_l)
                            .and_then(|l| l.get(j))
                            .map(|s| s.pos)
                            .unwrap_or_default()
                    };
                    let pre_site = if sens_id < self.sensory_axons.len() {
                        let ax = &self.sensory_axons[sens_id];
                        let mut best = sens_anchor;
                        let mut best_d2 = post_site.dist_sq(best);
                        for seg in &ax.segments {
                            let d2 = post_site.dist_sq(seg.to);
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best = seg.to;
                            }
                        }
                        best
                    } else {
                        sens_anchor
                    };
                    let d2 = pre_site.dist_sq(post_site);
                    candidates.push((j, pre_site, post_site, d2));
                }
                candidates
                    .sort_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal));

                for (target_j, pre_site, post_site, _d2) in candidates.into_iter().take(needed) {
                    let w =
                        (config.initial_synaptic_weight * (0.8 + 0.4 * fastrand::f64())).max(0.01);
                    self.synapses.push(Synapse::from(SynapseSpec {
                        kind: SynKind::In,
                        pre_layer: -1,
                        pre_id: sens_id,
                        post_layer: in_l as isize,
                        post_id: target_j,
                        pre_site,
                        post_site,
                        axon_seg_idx: None,
                        dend_seg_idx: None,
                        bent: false,
                        stimuli: 1.0,
                    }));
                    res.new_connections
                        .push((-1, sens_id, in_l as isize, target_j, w));
                    sensory_conn_counts[sens_id] += 1;
                    sensory_targets[sens_id].insert(target_j);
                }
            }

            for out_id in 0..output_count {
                if output_conn_counts[out_id] < min_required_output {
                    let silent = &mut output_silent[out_id];
                    silent.sort_by(|&a, &b| {
                        self.synapses[b]
                            .stimuli
                            .partial_cmp(&self.synapses[a].stimuli)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    for &si in silent.iter() {
                        if output_conn_counts[out_id] >= min_required_output {
                            break;
                        }
                        let w = (config.initial_synaptic_weight * (0.8 + 0.4 * fastrand::f64()))
                            .max(0.01);
                        let syn = &mut self.synapses[si];
                        syn.stimuli = 1.0;
                        res.new_connections.push((
                            syn.pre_layer(),
                            syn.pre_id(),
                            syn.post_layer(),
                            out_id,
                            w,
                        ));
                        if let Some(flag) = synapse_effective.get_mut(si) {
                            *flag = true;
                        }
                        output_conn_counts[out_id] += 1;
                    }
                }
                let current = output_conn_counts[out_id];
                if hidden_out_count == 0 || current >= min_required_output || current >= output_cap
                {
                    continue;
                }
                let max_add = output_cap.saturating_sub(current);
                let needed = min_required_output.saturating_sub(current).min(max_add);
                if needed == 0 {
                    continue;
                }

                let out_anchor = self
                    .output_somas
                    .get(out_id)
                    .map(|s| s.pos)
                    .unwrap_or_default();
                let mut candidates: Vec<(usize, Point3, Point3, f32)> = Vec::new();
                for pre_j in 0..hidden_out_count {
                    if output_sources[out_id].contains(&pre_j) {
                        continue;
                    }
                    let pre_site = if out_l < self.axons.len() && pre_j < self.axons[out_l].len() {
                        let ax = &self.axons[out_l][pre_j];
                        let mut best = self
                            .somas
                            .get(out_l)
                            .and_then(|l| l.get(pre_j))
                            .map(|s| s.pos)
                            .unwrap_or_default();
                        let mut best_d2 = out_anchor.dist_sq(best);
                        for seg in &ax.segments {
                            let d2 = out_anchor.dist_sq(seg.to);
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best = seg.to;
                            }
                        }
                        best
                    } else {
                        self.somas
                            .get(out_l)
                            .and_then(|l| l.get(pre_j))
                            .map(|s| s.pos)
                            .unwrap_or_default()
                    };
                    let post_site = if out_id < self.output_dendrites.len() {
                        let dend = &self.output_dendrites[out_id];
                        let mut best = out_anchor;
                        let mut best_d2 = pre_site.dist_sq(best);
                        for seg in &dend.tree.branches {
                            let d2 = pre_site.dist_sq(seg.from);
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best = seg.from;
                            }
                        }
                        best
                    } else {
                        out_anchor
                    };
                    let d2 = pre_site.dist_sq(post_site);
                    candidates.push((pre_j, pre_site, post_site, d2));
                }
                candidates
                    .sort_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal));

                for (pre_j, pre_site, post_site, _d2) in candidates.into_iter().take(needed) {
                    let w =
                        (config.initial_synaptic_weight * (0.8 + 0.4 * fastrand::f64())).max(0.01);
                    self.synapses.push(Synapse::from(SynapseSpec {
                        kind: SynKind::Out,
                        pre_layer: out_l as isize,
                        pre_id: pre_j,
                        post_layer: num_layers as isize,
                        post_id: out_id,
                        pre_site,
                        post_site,
                        axon_seg_idx: None,
                        dend_seg_idx: None,
                        bent: false,
                        stimuli: 1.0,
                    }));
                    res.new_connections.push((
                        out_l as isize,
                        pre_j,
                        num_layers as isize,
                        out_id,
                        w,
                    ));
                    output_conn_counts[out_id] += 1;
                    output_sources[out_id].insert(pre_j);
                }
            }
        }

        // A pair's weight goes only with its last contact.
        reconcile_broken_connections(&self.synapses, &mut res.broken_connections);

        // Apply spatial forces at the end so contact/migration are based on pre-move geometry
        crate::obs::Metrics::global().record(
            "morphology/evolve/connectivity_repair",
            phase_start.elapsed(),
        );
        self.apply_spatial_forces(config, is_aarnn, dt);
        self.update_skull_membrane(config, dt);

        res
    }
}

/// A contact's cell pair: `(pre_layer, pre_id, post_layer, post_id)`, with
/// layer -1 for a sensory cell and `num_hidden_layers` for an output cell.
pub type ContactPair = (isize, usize, isize, usize);

/// What the runner knows about a network that its morphology does not.
#[derive(Clone, Debug)]
pub struct EvolveContext {
    /// The development stage admits synapse elimination. Contacts formed
    /// during axon pathfinding, arborisation and synaptogenesis are only
    /// competed away in the refinement stage (the stage policy's
    /// `pruning_enabled`), as in vivo, where polyneuronal innervation is
    /// eliminated after it forms (Brown, Jansen & Van Essen 1976, J Physiol
    /// 261:387, doi:10.1113/jphysiol.1976.sp011565).
    pub synapse_elimination_allowed: bool,
    /// Per contact (indexed as `Morphology::synapses` when the context was
    /// taken), the pair carries no weight in the runner's matrices: an
    /// anatomical contact without transmission. Indices past the end count as
    /// effective.
    pub ineffective: Vec<bool>,
}

impl Default for EvolveContext {
    /// Direct callers without a runner: elimination allowed, every contact
    /// effective (the behaviour before the context existed).
    fn default() -> Self {
        Self {
            synapse_elimination_allowed: true,
            ineffective: Vec::new(),
        }
    }
}

/// A contact's maintenance trace after `dt_ms` without transmitter release.
///
/// The trace relaxes as `ds/dt = -s (1 - c s) / tau` (`c` the consolidation
/// factor, which slows the loss of an established contact), scaled by the
/// local growth-energy factor `min(0.9 + 0.2 e, 1.05)` per `tau`. Every term
/// is raised to the elapsed time, so one call over 200 ms and twenty calls
/// over 10 ms agree to first order in `dt/tau` (the old rule applied the
/// energy factor once per call, whatever the interval). Computed in f64 and
/// stored as f32: the evolve call applies it only once the elapsed time is
/// at least [`SYNAPSE_DECAY_MIN_TAU_FRACTION`] of tau
/// ([`EvolveState::synapse_decay_due`]), so the decrement is never lost to
/// rounding.
pub(crate) fn synapse_stimuli_after(
    stimuli: f32,
    energy: f32,
    dt_ms: f64,
    tau_ms: f32,
    consolidation: f32,
) -> f32 {
    if !(tau_ms.is_finite() && tau_ms > 0.0 && dt_ms.is_finite() && dt_ms > 0.0) {
        return stimuli.min(1.0);
    }
    let x = dt_ms / f64::from(tau_ms);
    let s = f64::from(stimuli);
    let decay = libm::exp(-x);
    let eff_decay = decay + (1.0 - decay) * s * f64::from(consolidation);
    let energy_factor = libm::pow((0.9 + f64::from(energy) * 0.2).clamp(0.0, 1.05), x);
    (s * eff_decay * energy_factor).min(1.0) as f32
}

/// Which contacts the elimination rule removes on this call (`true` =
/// break), before any is removed.
///
/// No contact breaks while the development stage does not allow it.
/// Otherwise a contact whose maintenance trace is below `threshold` breaks,
/// unless it is the last effective afferent contact of its postsynaptic cell:
/// of a cell's breaking contacts, the one with the highest trace is kept when
/// none of the cell's other effective contacts survives. Afferent input is
/// trophic: deafferented neurons atrophy and die (25-30 % of chick nucleus
/// magnocellularis neurons within about 2 days of cochlea removal; Born &
/// Rubel 1985, J Comp Neurol 231:435, doi:10.1002/cne.902310403), and
/// competitive elimination at the neuromuscular junction ends with every
/// fibre keeping one input, never none (Brown, Jansen & Van Essen 1976,
/// doi:10.1113/jphysiol.1976.sp011565). Elimination is competitive: a site
/// inactive beside active ones is lost, while silencing a whole junction
/// does not eliminate it (Balice-Gordon & Lichtman 1994, Nature 372:519,
/// doi:10.1038/372519a0). Contacts without efficacy (`effective` false) do
/// not count as input and are not protected.
pub(crate) fn synapse_elimination_mask(
    synapses: &[Synapse],
    effective: &[bool],
    threshold: f32,
    allowed: bool,
) -> Vec<bool> {
    if !allowed {
        return vec![false; synapses.len()];
    }
    let mut breaking: Vec<bool> = synapses.iter().map(|s| s.stimuli < threshold).collect();
    let is_effective = |i: usize| effective.get(i).copied().unwrap_or(true);
    // Postsynaptic cells that lose an effective contact on this call, with
    // the breaking contact they would keep.
    let mut at_risk: HashMap<(isize, usize), Option<usize>> = HashMap::new();
    for (i, s) in synapses.iter().enumerate() {
        if breaking[i] && is_effective(i) {
            at_risk.insert((s.post_layer(), s.post_id()), None);
        }
    }
    if at_risk.is_empty() {
        return breaking;
    }
    for (i, s) in synapses.iter().enumerate() {
        if !breaking[i] && is_effective(i) {
            at_risk.remove(&(s.post_layer(), s.post_id()));
            if at_risk.is_empty() {
                return breaking;
            }
        }
    }
    for (i, s) in synapses.iter().enumerate() {
        if breaking[i]
            && is_effective(i)
            && let Some(best) = at_risk.get_mut(&(s.post_layer(), s.post_id()))
        {
            match best {
                Some(b) if synapses[*b].stimuli >= s.stimuli => {}
                _ => *best = Some(i),
            }
        }
    }
    for keep in at_risk.values().flatten() {
        breaking[*keep] = false;
    }
    breaking
}

/// Plan-time admission of contact migrations under the elimination rules.
/// Moving a contact withdraws it from its origin pair, whose weight then
/// goes with it (or, at a sensory or output migration, from its postsynaptic
/// cell), so:
/// - no contact moves while migration is off or the development stage does
///   not allow elimination: contacts formed during pathfinding,
///   arborisation and synaptogenesis stay where they formed until
///   refinement;
/// - no migration takes a cell's last effective afferent contact to another
///   cell, the rule [`synapse_elimination_mask`] applies to breaking
///   contacts (trophic support). A contact without efficacy (`effective`
///   false) is not input and may move.
///
/// The contact-formation pass asks [`Self::admits`] before it chooses a
/// migration, because planning one already moves the pair and per-cell
/// counts the caps read: a plan dropped afterwards would leave its origin
/// counted one contact short, and a later contact on the same call could
/// pass the cap. [`Self::record`] then books the planned move. Of a cell's
/// contacts all asked to move away, the last one stays; a contact moves at
/// most once per call (a second plan would be made from where it stood
/// before the first move). Contacts without an `effective` entry (formed on
/// this call) count as effective.
pub(crate) struct MigrationGate {
    allowed: bool,
    /// Effective afferent contacts per postsynaptic cell, counted on first
    /// use.
    afferents: Option<HashMap<(isize, usize), usize>>,
    planned: HashSet<usize>,
}

impl MigrationGate {
    pub(crate) fn new(allowed: bool) -> Self {
        Self {
            allowed,
            afferents: None,
            planned: HashSet::new(),
        }
    }

    fn afferents(
        &mut self,
        synapses: &[Synapse],
        effective: &[bool],
    ) -> &mut HashMap<(isize, usize), usize> {
        self.afferents.get_or_insert_with(|| {
            let mut afferents = HashMap::new();
            for (i, s) in synapses.iter().enumerate() {
                if effective.get(i).copied().unwrap_or(true) {
                    *afferents.entry((s.post_layer(), s.post_id())).or_default() += 1;
                }
            }
            afferents
        })
    }

    /// Whether contact `si` may move to postsynaptic cell `(post_l, post_id)`.
    pub(crate) fn admits(
        &mut self,
        synapses: &[Synapse],
        effective: &[bool],
        si: usize,
        post_l: isize,
        post_id: usize,
    ) -> bool {
        if !self.allowed || self.planned.contains(&si) {
            return false;
        }
        let Some(s) = synapses.get(si) else {
            return false;
        };
        // A migration moves a contact to another cell of its own post layer;
        // it never turns a hidden contact into an output (or sensory) one.
        if s.post_layer() != post_l {
            return false;
        }
        let from = (s.post_layer(), s.post_id());
        if from == (post_l, post_id) || !effective.get(si).copied().unwrap_or(true) {
            return true;
        }
        self.afferents(synapses, effective)
            .get(&from)
            .copied()
            .unwrap_or(0)
            > 1
    }

    /// Books the move of contact `si` to `(post_l, post_id)`; call it only
    /// after [`Self::admits`] said yes.
    pub(crate) fn record(
        &mut self,
        synapses: &[Synapse],
        effective: &[bool],
        si: usize,
        post_l: isize,
        post_id: usize,
    ) {
        self.planned.insert(si);
        let Some(s) = synapses.get(si) else {
            return;
        };
        let from = (s.post_layer(), s.post_id());
        if from == (post_l, post_id) || !effective.get(si).copied().unwrap_or(true) {
            return;
        }
        let afferents = self.afferents(synapses, effective);
        if let Some(left) = afferents.get_mut(&from) {
            *left = left.saturating_sub(1);
        }
        *afferents.entry((post_l, post_id)).or_default() += 1;
    }

    /// [`Self::admits`], then [`Self::record`] on a yes.
    pub(crate) fn admit(
        &mut self,
        synapses: &[Synapse],
        effective: &[bool],
        si: usize,
        post_l: isize,
        post_id: usize,
    ) -> bool {
        let yes = self.admits(synapses, effective, si, post_l, post_id);
        if yes {
            self.record(synapses, effective, si, post_l, post_id);
        }
        yes
    }

    /// Counts a contact appended to the synapses after the counts were
    /// taken.
    pub(crate) fn note_new_contact(&mut self, post_l: isize, post_id: usize) {
        if let Some(afferents) = self.afferents.as_mut() {
            *afferents.entry((post_l, post_id)).or_default() += 1;
        }
    }
}

/// The contacts from each sensor (by sensor id), for the post-pass repair of
/// capped sensory connections.
pub(crate) fn sensory_contacts_by_sensor(synapses: &[Synapse]) -> FastHashMap<usize, Vec<usize>> {
    let mut by_sensor: FastHashMap<usize, Vec<usize>> = FastHashMap::default();
    for (si, s) in synapses.iter().enumerate() {
        if s.kind == SynKind::In || s.pre_layer() == -1 {
            by_sensor.entry(s.pre_id()).or_default().push(si);
        }
    }
    by_sensor
}

/// The contacts onto each output (by output id), for the post-pass repair of
/// capped output connections. Selected by variant: `SynKind`'s discriminant
/// 2 is `HiddenBwd`, and comparing `kind as i32 == 2` here filed every
/// backward hidden contact under the output with its post id, so the repair
/// migrated it onto that output.
pub(crate) fn output_contacts_by_output(
    synapses: &[Synapse],
    num_layers: usize,
) -> FastHashMap<usize, Vec<usize>> {
    let mut by_output: FastHashMap<usize, Vec<usize>> = FastHashMap::default();
    for (si, s) in synapses.iter().enumerate() {
        if s.kind == SynKind::Out || s.post_layer() == num_layers as isize {
            by_output.entry(s.post_id()).or_default().push(si);
        }
    }
    by_output
}

/// Drops the planned migrations that [`MigrationGate`] does not admit, in
/// order. The contact-formation pass already plans through the gate; this
/// keeps the rule for any plan made another way.
pub(crate) fn retain_admissible_migrations(
    synapses: &[Synapse],
    effective: &[bool],
    migrations: &mut Vec<MigrationInfo>,
    allowed: bool,
) {
    if !allowed {
        migrations.clear();
        return;
    }
    let mut gate = MigrationGate::new(true);
    migrations.retain(|m| gate.admit(synapses, effective, m.syn_idx, m.new_post_l, m.new_post_id));
}

/// Keeps in `broken` only the pairs that no longer have any contact: a pair
/// that lost one contact but keeps another (or regained one on the same call,
/// as the I/O floor does when it re-adds the nearest pair) keeps its weight.
pub(crate) fn reconcile_broken_connections(synapses: &[Synapse], broken: &mut Vec<ContactPair>) {
    if broken.is_empty() {
        return;
    }
    let mut pending: HashSet<ContactPair> = broken.drain(..).collect();
    for s in synapses {
        pending.remove(&(s.pre_layer(), s.pre_id(), s.post_layer(), s.post_id()));
        if pending.is_empty() {
            break;
        }
    }
    broken.extend(pending);
    broken.sort_unstable();
}

/// `NM_MORPHO_THREADS`: the most threads one morphology evolution pass
/// runs on ([`run_on_evolve_pool`], [`spawn_on_evolve_pool`]), and the most
/// that idle pools kept for reuse hold. Default a quarter of the process's
/// CPUs ([`crate::affinity::process_parallelism`], the same whichever
/// thread asks first, pinned or not), at least one; any value is clamped to
/// one up to that CPU count.
pub fn evolve_threads() -> usize {
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        evolve_threads_for(
            std::env::var("NM_MORPHO_THREADS").ok().as_deref(),
            crate::affinity::process_parallelism(),
        )
    })
}

fn evolve_threads_for(setting: Option<&str>, cores: usize) -> usize {
    let cores = cores.max(1);
    setting
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(cores / 4)
        .clamp(1, cores)
}

/// Synapses and segments per thread a pass asks for: a smaller pass gains
/// less from another thread than it costs to start one.
const EVOLVE_ITEMS_PER_THREAD: usize = 4096;

impl Morphology {
    /// Evolution threads a pass over this morphology asks for
    /// ([`run_on_evolve_pool`]): one per [`EVOLVE_ITEMS_PER_THREAD`]
    /// synapses and segments, at least one.
    pub fn evolve_threads_wanted(&self) -> usize {
        fn axons(axons: &[Axon]) -> usize {
            axons.iter().map(|axon| axon.segments.len()).sum()
        }
        fn dendrites(dendrites: &[Dendrite]) -> usize {
            dendrites
                .iter()
                .map(|dendrite| dendrite.tree.branches.len())
                .sum()
        }
        let items = self.synapses.len()
            + axons(&self.sensory_axons)
            + axons(&self.output_axons)
            + self.axons.iter().map(|layer| axons(layer)).sum::<usize>()
            + dendrites(&self.sensory_dendrites)
            + dendrites(&self.output_dendrites)
            + self
                .dendrites
                .iter()
                .map(|layer| dendrites(layer))
                .sum::<usize>();
        items.div_ceil(EVOLVE_ITEMS_PER_THREAD).max(1)
    }
}

/// Evolution pools, and the threads passes have out. A pass takes a free
/// pool with the number of threads it runs on, or builds one when none is
/// free, and gives it back when it ends ([`EvolveLease`]).
///
/// - **No sharing.** A pool is only ever out to one pass at a time, so a
///   thread waiting in a pass's parallel section only picks up that pass's
///   jobs, and a pass never runs nested inside another.
/// - **Threads in use.** Passes together have at most twice the cap out.
///   A pass that would take the total past that gets one thread. It never
///   waits, so the bound is exceeded by at most one thread for each pass
///   that starts while it is reached.
/// - **Idle pools.** Together they hold at most the cap's threads. Giving
///   one back past that drops the smallest first, so a large network's
///   pool is not rebuilt because a small one came back.
#[cfg(feature = "parallel")]
struct EvolvePools {
    cap: usize,
    state: std::sync::Mutex<EvolvePoolState>,
}

#[cfg(feature = "parallel")]
#[derive(Default)]
struct EvolvePoolState {
    idle: Vec<std::sync::Arc<rayon::ThreadPool>>,
    /// Threads of the pools out to passes.
    in_use: usize,
}

/// A pass's pool and threads; dropping it (when the pass ends, panics
/// included) gives both back.
#[cfg(feature = "parallel")]
struct EvolveLease<'a> {
    pools: &'a EvolvePools,
    threads: usize,
    pool: Option<std::sync::Arc<rayon::ThreadPool>>,
}

#[cfg(feature = "parallel")]
impl EvolveLease<'_> {
    fn pool(&self) -> &std::sync::Arc<rayon::ThreadPool> {
        self.pool
            .as_ref()
            .expect("a lease holds its pool until dropped")
    }
}

#[cfg(feature = "parallel")]
impl Drop for EvolveLease<'_> {
    fn drop(&mut self) {
        let mut state = self.pools.lock();
        state.in_use = state.in_use.saturating_sub(self.threads);
        let Some(pool) = self.pool.take() else {
            return;
        };
        state.idle.push(pool);
        let mut held: usize = state.idle.iter().map(|p| p.current_num_threads()).sum();
        while held > self.pools.cap && state.idle.len() > 1 {
            let smallest = state
                .idle
                .iter()
                .enumerate()
                .min_by_key(|(_, pool)| pool.current_num_threads())
                .map_or(0, |(at, _)| at);
            held -= state.idle.remove(smallest).current_num_threads();
        }
    }
}

#[cfg(feature = "parallel")]
impl EvolvePools {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            state: std::sync::Mutex::new(EvolvePoolState::default()),
        }
    }

    /// The process's pools: [`evolve_threads`] is the cap.
    fn process() -> &'static Self {
        static POOLS: std::sync::OnceLock<EvolvePools> = std::sync::OnceLock::new();
        POOLS.get_or_init(|| Self::new(evolve_threads()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EvolvePoolState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A pool for a pass that asks for `want` threads: all of them up to
    /// the cap, whatever other passes run, unless that would take the
    /// threads in use past twice the cap; then one. The threads run at nice
    /// 10, so passes running together share the CPUs the steps leave free.
    /// A split fixed when a pass starts would leave a long pass on few
    /// threads after the others had ended.
    fn take(&self, want: usize) -> Result<EvolveLease<'_>, rayon::ThreadPoolBuildError> {
        let mut lease = {
            let mut state = self.lock();
            let mut threads = want.clamp(1, self.cap);
            if state.in_use + threads > 2 * self.cap {
                threads = 1;
            }
            state.in_use += threads;
            let pool = state
                .idle
                .iter()
                .position(|pool| pool.current_num_threads() == threads)
                .map(|at| state.idle.remove(at));
            EvolveLease {
                pools: self,
                threads,
                pool,
            }
        };
        if lease.pool.is_none() {
            // Built outside the lock. On an error the lease, dropped, gives
            // its threads back.
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(lease.threads)
                .thread_name(|index| format!("aarnn-morpho-{index}"))
                // The step threads' stack: a pass on the stepping thread had it.
                .stack_size(crate::sim_executor::step_thread_stack_bytes())
                .start_handler(|_| prepare_evolve_thread())
                // A panicking background pass is caught in the pass
                // (`spawn_on`); this keeps any other from aborting.
                .panic_handler(|_| nm_err!("[warn] A morphology evolution job panicked"))
                .build()?;
            lease.pool = Some(std::sync::Arc::new(pool));
        }
        Ok(lease)
    }

    /// Threads out to passes.
    #[cfg(test)]
    fn in_use(&self) -> usize {
        self.lock().in_use
    }

    /// Threads the idle pools hold.
    #[cfg(test)]
    fn idle_threads(&self) -> usize {
        self.lock()
            .idle
            .iter()
            .map(|pool| pool.current_num_threads())
            .sum()
    }
}

/// CPU priority (nice value) of the evolution threads, below the stepping
/// threads; the network import threads' default too.
#[cfg(all(feature = "parallel", target_os = "linux"))]
const EVOLVE_NICE: i32 = 10;

/// Readies an evolution thread: the process's CPU mask as it is now, not the
/// one it inherited (a pool built from a pinned step or GA thread would put
/// every thread on that one core), then a lower CPU priority, never a
/// higher one. A failure leaves the thread as it was and is logged once.
#[cfg(feature = "parallel")]
fn prepare_evolve_thread() {
    if let Err(error) = crate::affinity::widen_current_thread_to_process() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            nm_err!(
                "[warn] Morphology evolution threads keep the CPU mask they inherited \
                 (sched_setaffinity: {})",
                error
            )
        });
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain syscalls on the calling thread's own id; no memory
        // is shared with the kernel.
        let failed = unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            // -1 is also the error value; setting it then is harmless.
            libc::getpriority(libc::PRIO_PROCESS, tid) < EVOLVE_NICE
                && libc::setpriority(libc::PRIO_PROCESS, tid, EVOLVE_NICE) != 0
        };
        if failed {
            let error = std::io::Error::last_os_error();
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                nm_err!(
                    "[warn] Morphology evolution threads keep the step's CPU priority \
                     (setpriority: {})",
                    error
                )
            });
        }
    }
}

/// A pass that cannot get a pool runs elsewhere: says so at most once a
/// minute.
#[cfg(feature = "parallel")]
fn note_evolve_pool_failure(error: &rayon::ThreadPoolBuildError) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
        *last = Some(std::time::Instant::now());
        nm_err!(
            "[warn] A morphology evolution pass runs without a pool of its own (cannot build \
             one: {}); the next pass tries again",
            error
        );
    }
}

/// Sets the thread's `fastrand` state when dropped, on unwind too.
#[cfg(feature = "parallel")]
struct RestoreRng(u64);

#[cfg(feature = "parallel")]
impl Drop for RestoreRng {
    fn drop(&mut self) {
        fastrand::seed(self.0);
    }
}

/// Runs `work`, a [`Morphology::evolve`] pass, and blocks until it returns:
/// the synchronous path, a step waiting for its own pass.
///
/// - A small pass (`want` 1, [`Morphology::evolve_threads_wanted`]) runs on
///   the calling thread, as before: its parallel sections take microseconds
///   wherever they run.
/// - A larger one runs on an evolution pool of its own ([`EvolvePools`]):
///   `want` threads up to [`evolve_threads`], on the process's CPUs at a
///   lower priority. The networks step on the global pool (or pools of their
///   own). Evolve's parallel phases (grid energy, growth movement, spatial
///   forces) used to run there too, and each parallel section of every step
///   queued behind them for the whole phase: minutes on a 12,800-neuron
///   network. Here they only compete for cores, and no step waits for
///   another network's pass.
///
/// `work` draws from the calling thread's `fastrand` stream as it would
/// inline. The stream moves to the pool thread for the pass and comes back
/// advanced, so a pass gives the same result either way. The pool thread's
/// own stream is put back, on unwind too; if the pass panics the caller's
/// stream is left as it was. If no pool can be had, the pass runs on the
/// calling thread and the next pass tries again.
pub fn run_on_evolve_pool<R: Send>(want: usize, work: impl FnOnce() -> R + Send) -> R {
    #[cfg(feature = "parallel")]
    {
        run_on(EvolvePools::process(), want, work)
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = want;
        work()
    }
}

#[cfg(feature = "parallel")]
fn run_on<R: Send>(pools: &EvolvePools, want: usize, work: impl FnOnce() -> R + Send) -> R {
    if want > 1 {
        match pools.take(want) {
            Ok(lease) => {
                let seed = fastrand::get_seed();
                let (out, advanced) = lease.pool().install(move || {
                    let _own = RestoreRng(fastrand::get_seed());
                    fastrand::seed(seed);
                    let out = work();
                    (out, fastrand::get_seed())
                });
                drop(lease);
                fastrand::seed(advanced);
                return out;
            }
            Err(error) => note_evolve_pool_failure(&error),
        }
    }
    work()
}

/// Starts `work`, a background [`Morphology::evolve`] pass, on an evolution
/// pool of its own and returns at once: `want` threads up to
/// [`evolve_threads`] ([`run_on_evolve_pool`], [`EvolvePools`]). The pass
/// runs as a job of that pool, with no thread of its own, and every
/// parallel section inside it stays in the pool. The pool and its threads
/// go back when the pass ends, however it ends.
///
/// `work` seeds the thread's generator itself; the pool thread's own state
/// is put back afterwards. A pass that panics is logged and ends; its
/// result never arrives. If no pool can be had, the pass runs on a thread of
/// its own, as before, and the next pass tries again.
pub fn spawn_on_evolve_pool(want: usize, work: impl FnOnce() + Send + 'static) {
    #[cfg(feature = "parallel")]
    spawn_on(EvolvePools::process(), want, work);
    #[cfg(not(feature = "parallel"))]
    {
        let _ = want;
        std::thread::spawn(work);
    }
}

#[cfg(feature = "parallel")]
fn spawn_on(pools: &'static EvolvePools, want: usize, work: impl FnOnce() + Send + 'static) {
    match pools.take(want) {
        Ok(lease) => {
            let pool = std::sync::Arc::clone(lease.pool());
            pool.spawn(move || {
                let _own = RestoreRng(fastrand::get_seed());
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
                    nm_err!("[warn] A background morphology evolution pass panicked");
                }
                drop(lease);
            });
        }
        Err(error) => {
            note_evolve_pool_failure(&error);
            std::thread::spawn(work);
        }
    }
}

/// Test-only: the threads the evolve passes of a watched `dt` ran on.
#[cfg(all(test, feature = "parallel"))]
pub(crate) mod evolve_probe {
    use std::sync::Mutex;

    type Seen = Vec<(u32, Vec<Option<String>>)>;
    static SEEN: Mutex<Seen> = Mutex::new(Vec::new());

    /// Start recording the passes evolved with `dt`.
    pub(crate) fn watch(dt: f32) {
        SEEN.lock().unwrap().push((dt.to_bits(), Vec::new()));
    }

    pub(super) fn record(dt: f32) {
        let mut seen = SEEN.lock().unwrap();
        if let Some((_, threads)) = seen.iter_mut().find(|(key, _)| *key == dt.to_bits()) {
            threads.push(std::thread::current().name().map(str::to_owned));
        }
    }

    /// The names of the threads the passes with `dt` ran on, in order.
    pub(crate) fn threads(dt: f32) -> Vec<Option<String>> {
        SEEN.lock()
            .unwrap()
            .iter()
            .find(|(key, _)| *key == dt.to_bits())
            .map(|(_, threads)| threads.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Default)]
pub struct EvolutionResult {
    pub new_connections: Vec<(isize, usize, isize, usize, f64)>, // pre_l, pre_id, post_l, post_id, weight
    /// Pairs that lost their last contact on this call: their weight goes.
    pub broken_connections: Vec<ContactPair>,
    pub migrations: Vec<MigrationInfo>,
    /// Contacts that migrated, `(from, to)`: the weight moves with the
    /// contact (the destination takes the origin's weight when it has none).
    /// The origin is in `broken_connections` when no contact is left on it.
    pub moved_connections: Vec<(ContactPair, ContactPair)>,
    /// Indices, in the morphology the call started from, of the contacts it
    /// eliminated, ascending. Every other contact keeps its order (it may
    /// migrate in place), and new contacts follow them
    /// ([`Self::contact_index_after`]).
    pub eliminated: Vec<usize>,
}

impl EvolutionResult {
    /// Where the contact at index `before` in the morphology the call
    /// started from is after it; `None` if the call eliminated it.
    pub fn contact_index_after(&self, before: usize) -> Option<usize> {
        match self.eliminated.binary_search(&before) {
            Ok(_) => None,
            Err(removed_below) => Some(before - removed_below),
        }
    }
}

#[derive(Debug)]
pub struct MigrationInfo {
    pub syn_idx: usize,
    pub new_pre_l: isize,
    pub new_pre_id: usize,
    pub new_post_l: isize,
    pub new_post_id: usize,
    pub new_dsi: usize,
    pub new_asi: usize,
    pub new_pre_site: Point3,
    pub new_post_site: Point3,
}

#[cfg(all(test, feature = "growth3d", feature = "morpho"))]
mod tests {
    use super::*;

    fn contact(pre_l: isize, pre: usize, post_l: isize, post: usize, stimuli: f32) -> Synapse {
        Synapse::from(SynapseSpec {
            kind: SynKind::HiddenFwd,
            pre_layer: pre_l,
            pre_id: pre,
            post_layer: post_l,
            post_id: post,
            pre_site: Point3::default(),
            post_site: Point3::default(),
            axon_seg_idx: None,
            dend_seg_idx: None,
            bent: false,
            stimuli,
        })
    }

    #[test]
    fn synapse_stimuli_decay_does_not_depend_on_the_evolve_interval() {
        let c = 0.1;
        for &(tau, e) in &[(1_000.0f32, 0.0f32), (1_000.0, 0.5), (1_000.0, 1.0)] {
            let once = synapse_stimuli_after(0.8, e, 200.0, tau, c);
            let mut many = 0.8f32;
            for _ in 0..20 {
                many = synapse_stimuli_after(many, e, 10.0, tau, c);
            }
            let drop = 0.8 - once;
            assert!(drop > 0.05, "tau {tau} ms, energy {e}: drop {drop}");
            // First order in dt/tau: the step sizes differ by 0.2 vs 0.01 tau.
            assert!(
                (once - many).abs() < 0.03 * drop.abs(),
                "tau {tau} ms, energy {e}: one 200 ms call {once} vs twenty 10 ms calls {many}"
            );
        }
        // The default time constant over the depth-1 and depth-3 intervals.
        let tau = crate::config::NetworkConfig::default().synapse_stimuli_tau_ms;
        let mut a = 1.0f32;
        let mut b = 1.0f32;
        for _ in 0..1_000 {
            a = synapse_stimuli_after(a, 0.0, 200.0, tau, c);
            b = synapse_stimuli_after(
                synapse_stimuli_after(b, 0.0, 100.0, tau, c),
                0.0,
                100.0,
                tau,
                c,
            );
        }
        assert!(
            ((1.0 - a) - (1.0 - b)).abs() < 0.05 * (1.0 - a),
            "{a} vs {b}"
        );
    }

    /// The old rule (`0.99^dt` with the energy factor once per call) broke a
    /// contact whose presynaptic cell fired below about 10 Hz within about
    /// 0.5 s at depth 1 (only about 40 Hz kept it reliably).
    /// An unused contact now lasts about a day, and one that releases at
    /// 1 Hz, or once a minute, is kept.
    #[test]
    fn unused_contacts_last_about_a_day_and_releasing_contacts_are_kept() {
        let cfg = crate::config::NetworkConfig::default();
        let tau = cfg.synapse_stimuli_tau_ms;
        let thr = cfg.component_pruning_threshold;
        let c = cfg.synaptic_consolidation_factor;
        // Depth-1 evolve interval in the Human axon-pathfinding stage.
        let dt = 170.0f64;
        // Lowest growth energy: the energy factor is at its 0.9 minimum.
        let mut s = 1.0f32;
        let mut t_ms = 0.0f64;
        while s >= thr {
            s = synapse_stimuli_after(s, 0.0, dt, tau, c);
            t_ms += dt;
            assert!(t_ms < 7.0 * 86_400_000.0, "an unused contact never broke");
        }
        let hours = t_ms / 3_600_000.0;
        assert!(
            (12.0..=48.0).contains(&hours),
            "an unused contact broke after {hours:.1} h"
        );
        // A release adds the stabilisation strength (scaled by the stage's
        // boost, 0.9 at its lowest).
        let boost = cfg.synaptic_stabilization_strength * 0.9;
        for &period_ms in &[1_000.0f64, 500.0, 60_000.0] {
            let mut s = 1.0f32;
            let mut since_release = 0.0f64;
            let mut min_s = 1.0f32;
            for _ in 0..(6 * 3_600_000 / dt as usize) {
                s = synapse_stimuli_after(s, 0.0, dt, tau, c);
                since_release += dt;
                if since_release >= period_ms {
                    since_release -= period_ms;
                    s = (s + boost).min(1.0);
                }
                min_s = min_s.min(s);
            }
            assert!(
                min_s > 0.9,
                "a contact releasing every {period_ms} ms fell to {min_s}"
            );
        }
    }

    /// At short evolve intervals one call's decay is near or below f32
    /// resolution (dt/tau 4.6e-8 at 1 ms and tau 6 h; 2.5e-8 at 7.5 ms and
    /// 3.5 days): applied per call it left the trace stuck. The evolve state
    /// gathers the time until the decrement is representable; the trace then
    /// follows an f64 reference that decays on every call.
    #[test]
    fn short_evolve_intervals_decay_like_an_f64_reference() {
        let c = crate::config::NetworkConfig::default().synaptic_consolidation_factor;
        let e = 0.2f32;
        for &(dt, tau, per_call_fails) in &[
            (1.0f32, 21_600_000.0f32, true),
            (1.0, 302_400_000.0, true),
            (7.5, 21_600_000.0, false),
            (7.5, 302_400_000.0, true),
        ] {
            let x = f64::from(dt) / f64::from(tau);
            let decay = libm::exp(-x);
            let energy = libm::pow((0.9 + f64::from(e) * 0.2).clamp(0.0, 1.05), x);
            let calls = (3_600_000.0 / f64::from(dt)) as usize;
            let mut state = EvolveState::default();
            let (mut s, mut per_call, mut r) = (0.6f32, 0.6f32, 0.6f64);
            for _ in 0..calls {
                if let Some(elapsed) = state.synapse_decay_due(dt, tau) {
                    s = synapse_stimuli_after(s, e, elapsed, tau, c);
                }
                per_call = synapse_stimuli_after(per_call, e, f64::from(dt), tau, c);
                r *= (decay + (1.0 - decay) * r * f64::from(c)) * energy;
            }
            // Bring the gathered trace to the same time.
            s = synapse_stimuli_after(s, e, state.stimuli_elapsed_ms, tau, c);
            let loss = 0.6 - r;
            assert!(loss > 1.0e-3, "dt {dt} tau {tau}: reference loss {loss}");
            assert!(
                (f64::from(s) - r).abs() < 0.01 * loss,
                "dt {dt} tau {tau}: {s} vs reference {r} (loss {loss})"
            );
            if per_call_fails {
                assert!(
                    (f64::from(per_call) - r).abs() > 0.1 * loss,
                    "dt {dt} tau {tau}: per call {per_call} was close to {r}"
                );
            }
        }
    }

    #[test]
    fn evolve_state_gathers_the_decay_time_and_rejects_no_tau() {
        let mut state = EvolveState::default();
        let tau = 1.0e6f32;
        // 1e-5 of tau is 10 ms.
        assert_eq!(state.synapse_decay_due(4.0, tau), None);
        assert_eq!(state.synapse_decay_due(4.0, tau), None);
        assert_eq!(state.synapse_decay_due(4.0, tau), Some(12.0));
        assert_eq!(state.synapse_decay_due(4.0, tau), None);
        for bad in [0.0f32, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(state.synapse_decay_due(1.0e9, bad), None, "tau {bad}");
        }
        // The pending time survives a snapshot.
        let json = serde_json::to_string(&state.for_snapshot()).unwrap();
        let back: EvolveState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
        // An older snapshot without the field starts with none pending.
        let old: EvolveState = serde_json::from_str(r#"{"calls":3}"#).unwrap();
        assert_eq!(old.stimuli_elapsed_ms, 0.0);
    }

    #[test]
    fn no_contact_breaks_while_the_stage_does_not_allow_elimination() {
        let syns = vec![contact(0, 0, 1, 0, 0.0), contact(0, 1, 1, 0, 0.001)];
        let mask = synapse_elimination_mask(&syns, &[true, true], 0.01, false);
        assert_eq!(mask, vec![false, false]);
    }

    fn moving(syn_idx: usize, new_post_l: isize, new_post_id: usize) -> MigrationInfo {
        MigrationInfo {
            syn_idx,
            new_pre_l: 0,
            new_pre_id: 0,
            new_post_l,
            new_post_id,
            new_dsi: 0,
            new_asi: 0,
            new_pre_site: Point3::default(),
            new_post_site: Point3::default(),
        }
    }

    #[test]
    fn contact_indices_follow_the_eliminated_contacts() {
        let res = EvolutionResult {
            eliminated: vec![1, 4],
            ..Default::default()
        };
        let after: Vec<Option<usize>> = (0..6).map(|i| res.contact_index_after(i)).collect();
        assert_eq!(after, vec![Some(0), None, Some(1), Some(2), None, Some(3)]);
    }

    #[test]
    fn no_contact_migrates_while_the_stage_does_not_allow_elimination() {
        let syns = vec![contact(0, 0, 1, 0, 1.0), contact(0, 1, 1, 0, 1.0)];
        let mut migrations = vec![moving(0, 1, 1)];
        retain_admissible_migrations(&syns, &[true, true], &mut migrations, false);
        assert!(migrations.is_empty());
    }

    #[test]
    fn a_migration_never_takes_a_cells_last_effective_input() {
        let syns = vec![
            // Cell (1, 0): one input, planned to move away.
            contact(0, 0, 1, 0, 1.0),
            // Cell (1, 2): two inputs, both planned to move away.
            contact(0, 1, 1, 2, 1.0),
            contact(0, 2, 1, 2, 1.0),
            // Cell (1, 3): its only contact is silent (no weight).
            contact(0, 3, 1, 3, 1.0),
            // Cell (1, 4): one input that changes presynaptic cell only.
            contact(0, 4, 1, 4, 1.0),
        ];
        let effective = [true, true, true, false, true];
        let mut migrations = vec![
            moving(0, 1, 1),
            moving(1, 1, 1),
            moving(2, 1, 1),
            moving(3, 1, 1),
            moving(4, 1, 4),
            // A second plan for a contact that already moves.
            moving(4, 1, 5),
        ];
        retain_admissible_migrations(&syns, &effective, &mut migrations, true);
        let kept: Vec<(usize, usize)> = migrations
            .iter()
            .map(|m| (m.syn_idx, m.new_post_id))
            .collect();
        assert_eq!(kept, vec![(1, 1), (3, 1), (4, 4)]);
    }

    /// The contact-formation pass asks the gate before it plans a migration,
    /// because planning moves the pair and per-cell counts the caps read; a
    /// refused plan must leave them as they were. So a refusal books
    /// nothing, and only a recorded move changes what is admitted next.
    #[test]
    fn the_migration_gate_refuses_before_anything_is_booked() {
        let syns = vec![
            // Cell (1, 0): one effective input and one silent contact.
            contact(0, 0, 1, 0, 1.0),
            contact(0, 3, 1, 0, 1.0),
            // Cell (1, 1): two effective inputs.
            contact(0, 1, 1, 1, 1.0),
            contact(0, 2, 1, 1, 1.0),
        ];
        let effective = [true, false, true, true];

        // Before refinement (or with migration off) nothing is admitted.
        let mut off = MigrationGate::new(false);
        assert!(!off.admits(&syns, &effective, 2, 1, 0));
        assert!(!off.admit(&syns, &effective, 2, 1, 0));

        let mut gate = MigrationGate::new(true);
        // Cell (1, 0)'s last effective input stays; its silent contact may go.
        assert!(!gate.admits(&syns, &effective, 0, 1, 1));
        assert!(gate.admits(&syns, &effective, 1, 1, 1));
        // Asking books nothing: the same question, the same answer.
        assert!(gate.admits(&syns, &effective, 2, 1, 0));
        assert!(gate.admits(&syns, &effective, 2, 1, 0));
        assert!(gate.admits(&syns, &effective, 3, 1, 0));
        // Moving contact 2 to (1, 0) leaves (1, 1) one input and gives
        // (1, 0) a second one.
        gate.record(&syns, &effective, 2, 1, 0);
        assert!(
            !gate.admits(&syns, &effective, 2, 1, 2),
            "moves once per call"
        );
        assert!(
            !gate.admits(&syns, &effective, 3, 1, 0),
            "(1, 1)'s last input"
        );
        assert!(gate.admits(&syns, &effective, 0, 1, 1));
        // A contact formed on this call counts as input.
        gate.note_new_contact(1, 1);
        assert!(gate.admits(&syns, &effective, 3, 1, 0));
        // A move that keeps the postsynaptic cell (an output migration
        // changes the presynaptic one) takes no input away.
        assert!(gate.admits(&syns, &effective, 3, 1, 1));
    }

    fn of_kind(mut s: Synapse, kind: SynKind) -> Synapse {
        s.kind = kind;
        s
    }

    /// Backward, forward and recurrent hidden contacts are not output
    /// contacts, whatever their post id; only `Out` contacts (or contacts
    /// onto the output layer) are.
    #[test]
    fn only_output_contacts_are_grouped_by_output() {
        let num_layers = 4;
        let syns = vec![
            of_kind(contact(3, 0, 4, 2, 1.0), SynKind::Out),
            of_kind(contact(1, 0, 0, 2, 1.0), SynKind::HiddenBwd),
            of_kind(contact(3, 1, 2, 2, 1.0), SynKind::HiddenBwd),
            of_kind(contact(0, 0, 1, 2, 1.0), SynKind::HiddenFwd),
            of_kind(contact(2, 0, 2, 2, 1.0), SynKind::HiddenRec),
            of_kind(contact(-1, 2, 0, 2, 1.0), SynKind::In),
            // Any contact onto the output layer counts, whatever its kind.
            of_kind(contact(3, 4, 4, 2, 1.0), SynKind::HiddenFwd),
        ];
        let by_out = output_contacts_by_output(&syns, num_layers);
        assert_eq!(by_out.len(), 1);
        assert_eq!(by_out.get(&2), Some(&vec![0, 6]));
        let by_sens = sensory_contacts_by_sensor(&syns);
        assert_eq!(by_sens.len(), 1);
        assert_eq!(by_sens.get(&2), Some(&vec![5]));
    }

    /// A migration moves a contact between cells of the same layer: it
    /// never turns a hidden contact into an output contact.
    #[test]
    fn a_migration_never_changes_the_post_layer() {
        let syns = vec![
            of_kind(contact(1, 0, 0, 2, 1.0), SynKind::HiddenBwd),
            of_kind(contact(1, 1, 0, 2, 1.0), SynKind::HiddenBwd),
            of_kind(contact(3, 0, 4, 2, 1.0), SynKind::Out),
        ];
        let effective = [true; 3];
        let mut gate = MigrationGate::new(true);
        assert!(!gate.admits(&syns, &effective, 0, 4, 2));
        assert!(gate.admits(&syns, &effective, 0, 0, 3));
        assert!(gate.admits(&syns, &effective, 2, 4, 2));
        let mut migrations = vec![moving(0, 4, 2), moving(1, 0, 3), moving(2, 4, 2)];
        retain_admissible_migrations(&syns, &effective, &mut migrations, true);
        let kept: Vec<(usize, isize, usize)> = migrations
            .iter()
            .map(|m| (m.syn_idx, m.new_post_l, m.new_post_id))
            .collect();
        assert_eq!(kept, vec![(1, 0, 3), (2, 4, 2)]);
    }

    #[test]
    fn a_cells_last_effective_afferent_contact_does_not_break() {
        // Cell (1, 0): both afferents are below threshold; the stronger stays.
        // Cell (1, 1): one afferent survives, so the weak one breaks.
        // Cell (1, 2): its only other contact is silent (no weight): the
        // effective one stays, the silent one breaks.
        let syns = vec![
            contact(0, 0, 1, 0, 0.002),
            contact(0, 1, 1, 0, 0.005),
            contact(0, 0, 1, 1, 0.5),
            contact(0, 1, 1, 1, 0.001),
            contact(0, 2, 1, 2, 0.003),
            contact(0, 3, 1, 2, 0.004),
            contact(0, 4, 1, 2, 0.9),
        ];
        let effective = [true, true, true, true, true, false, false];
        let mask = synapse_elimination_mask(&syns, &effective, 0.01, true);
        assert_eq!(mask, vec![true, false, false, true, false, true, false]);
    }

    #[test]
    fn a_pair_keeps_its_weight_while_it_keeps_a_contact() {
        let syns = vec![contact(0, 0, 1, 0, 1.0), contact(-1, 3, 0, 2, 1.0)];
        let mut broken = vec![(0, 0, 1, 0), (0, 5, 1, 0), (-1, 3, 0, 2), (0, 5, 1, 0)];
        reconcile_broken_connections(&syns, &mut broken);
        assert_eq!(broken, vec![(0, 5, 1, 0)]);
    }

    fn lcg(state: &mut u64) -> f32 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*state >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }

    /// The pairwise scan the uniqueness pass used to run (the old box grid
    /// only skipped `j` whose padded boxes cannot overlap).
    #[cfg(feature = "parallel")]
    fn pairwise_conflicts(
        segments: &[(Point3, Point3)],
        eps: f32,
        i: usize,
        found: &mut Vec<(u32, f32)>,
    ) {
        found.clear();
        let (a0, a1) = segments[i];
        for (j, &(b0, b1)) in segments.iter().enumerate() {
            if j == i || !aabb_overlap(&a0, &a1, &b0, &b1, eps) {
                continue;
            }
            let dist2 = seg_seg_min_dist_sq(a0, a1, b0, b1);
            if dist2 < eps * eps || near_colinear_overlap(a0, a1, b0, b1) {
                found.push((j as u32, dist2));
            }
        }
    }

    #[cfg(feature = "parallel")]
    fn uniqueness_segment_sets() -> Vec<(&'static str, Vec<(Point3, Point3)>)> {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut lcg = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
        };
        let p = |x: f32, y: f32, z: f32| Point3 { x, y, z };
        let mut sets = Vec::new();

        // A complete fly's packing: thousands of short contacts in a box a
        // few eps across (BANC puts 13.6 M of them in ~6e-4 cubic units).
        let mut dense = Vec::new();
        for _ in 0..3000 {
            let a = p(
                0.02 * lcg() - 0.05,
                0.02 * lcg() - 0.25,
                0.01 * lcg() - 0.92,
            );
            let len = 0.0044 * (0.5 + 0.5 * lcg());
            dense.push((
                a,
                p(
                    a.x + len * lcg(),
                    a.y + len * lcg(),
                    a.z + len * lcg() * 0.5,
                ),
            ));
        }
        // Coincident and zero-length contacts, and broken ones.
        for k in 0..60 {
            let (a, b) = dense[k * 7];
            dense.push((a, b));
            dense.push((a, a));
        }
        let (a, b) = dense[3];
        dense.push((p(f32::NAN, a.y, a.z), b));
        dense.push((a, p(b.x, f32::INFINITY, b.z)));
        sets.push(("dense", dense));

        // Mostly short, some spanning the volume, some on cell boundaries.
        let mut mixed = Vec::new();
        for k in 0..1200 {
            let a = p(lcg(), lcg(), lcg());
            let len = if k % 40 == 0 { 1.2 } else { 0.02 };
            let b = p(
                (a.x + len * lcg()).clamp(-1.0, 1.0),
                (a.y + len * lcg()).clamp(-1.0, 1.0),
                (a.z + len * lcg()).clamp(-1.0, 1.0),
            );
            let a = if k % 97 == 0 {
                p(0.0625, -0.125, 0.0)
            } else {
                a
            };
            mixed.push((a, b));
        }
        sets.push(("mixed", mixed));

        // Bundles of long, nearly parallel tracts (colinear without being
        // close), with angles on both sides of acos(0.995), plus short
        // pieces lying along them.
        let mut bundles = Vec::new();
        for k in 0..400 {
            let dir = if k % 2 == 0 {
                p(0.6, 0.5, 0.62)
            } else {
                p(-0.1, 0.9, -0.42)
            };
            let tilt = 0.12 * lcg();
            let off = p(0.3 * lcg(), 0.3 * lcg(), 0.3 * lcg());
            let len = if k % 5 == 0 { 0.03 } else { 0.9 };
            let a = p(
                off.x - 0.4 * dir.x,
                off.y - 0.4 * dir.y,
                off.z - 0.4 * dir.z,
            );
            let b = p(
                a.x + len * (dir.x + tilt),
                a.y + len * (dir.y - tilt),
                a.z + len * dir.z,
            );
            bundles.push((a, b));
        }
        sets.push(("bundles", bundles));
        sets
    }

    /// The index finds exactly the pairwise scan's conflicts, in its order
    /// and with its distances, so the uniqueness pass gives the same bits.
    #[cfg(feature = "parallel")]
    #[test]
    fn uniqueness_index_finds_every_conflict() {
        for (name, segments) in uniqueness_segment_sets() {
            for &eps in &[1.0e-4f32, 0.0015, 0.004, 0.03] {
                let index = UniquenessIndex::build(segments.clone(), eps);
                let (mut expected, mut found, mut keys) = (Vec::new(), Vec::new(), Vec::new());
                let mut conflicts = 0usize;
                let mut colinear_only = 0usize;
                for i in 0..segments.len() {
                    pairwise_conflicts(&segments, eps, i, &mut expected);
                    index.conflicts(i, &mut found, &mut keys);
                    let bits = |v: &Vec<(u32, f32)>| {
                        v.iter().map(|&(j, d)| (j, d.to_bits())).collect::<Vec<_>>()
                    };
                    assert_eq!(
                        bits(&found),
                        bits(&expected),
                        "{name}, eps {eps}, segment {i}"
                    );
                    conflicts += expected.len();
                    colinear_only += expected.iter().filter(|&&(_, d)| d >= eps * eps).count();
                }
                if name != "mixed" || eps >= 0.004 {
                    assert!(conflicts > 0, "{name}, eps {eps}: no conflicts exercised");
                }
                if name == "bundles" {
                    assert!(colinear_only > 0, "eps {eps}: no colinear-only conflicts");
                }
            }
        }
    }

    /// `from_weights` with the index gives the same synapses as the
    /// pairwise pass on the same pre-pass geometry.
    #[cfg(feature = "parallel")]
    #[test]
    fn uniqueness_pass_matches_the_pairwise_scan() {
        let mut config = crate::config::NetworkConfig::default();
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 14;
        config.num_sensory_neurons = 0;
        config.num_output_neurons = 0;
        config.relax_iters = 0;
        let topo = (0..2)
            .map(|layer| {
                (0..14)
                    .map(|index| crate::topology::Node3D {
                        x: layer as f32 * 0.02,
                        y: index as f32 * 0.0007,
                        z: (index % 3) as f32 * 0.0004,
                        layer,
                        ..Default::default()
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let dense = |n: usize, seed: u64| {
            let mut w = ndarray::Array2::<f64>::zeros((n, n));
            for (k, v) in w.iter_mut().enumerate() {
                if (k as u64).wrapping_mul(seed) % 5 != 0 {
                    *v = 0.3;
                }
            }
            w
        };
        let fwd = vec![dense(14, 7)];
        let bwd = vec![dense(14, 11)];
        let rec = vec![dense(14, 13), dense(14, 17)];
        let build = |enforce: bool| {
            let mut c = config.clone();
            c.enforce_unique_geometry = enforce;
            Morphology::from_weights(
                &topo,
                &Vec::new(),
                &Vec::new(),
                &ndarray::Array2::zeros((14, 0)),
                &fwd,
                &bwd,
                &rec,
                &ndarray::Array2::zeros((0, 14)),
                &c,
                true,
            )
        };
        let indexed = build(true);
        let mut expected = build(false).synapses;
        assert!(
            expected.len() > 128,
            "the pass needs more than 128 synapses"
        );
        let others = expected.clone();
        let segments: Vec<(Point3, Point3)> =
            others.iter().map(|s| (s.pre_site, s.post_site)).collect();
        let eps = config.seg_eps.max(1e-4);
        let mut touched = 0usize;
        {
            let mut probe = Vec::new();
            for i in 0..segments.len() {
                pairwise_conflicts(&segments, eps, i, &mut probe);
                touched += usize::from(!probe.is_empty());
            }
        }
        assert!(touched > 0, "no conflicts in the test network");
        enforce_unique_synapse_segments(
            &mut expected,
            &others,
            |i, found, _keys| pairwise_conflicts(&segments, eps, i, found),
            eps * eps,
            config.max_reroute_tries.max(1),
            config.synapse_offset,
            config.use_mid_bends,
            &site_jitter2,
        );
        assert_eq!(indexed.synapses.len(), expected.len());
        for (k, (a, b)) in indexed.synapses.iter().zip(&expected).enumerate() {
            assert!(
                site_codec::same_bits(a.pre_site, b.pre_site)
                    && site_codec::same_bits(a.post_site, b.post_site)
                    && a.bent() == b.bent(),
                "synapse {k}: {a:?} vs {b:?}"
            );
        }
    }

    /// The relaxation's point grid must return every index the full
    /// pairwise scan would accept, in ascending order, so the loops over
    /// them in `from_weights` give exactly the full-scan results.
    #[test]
    fn synapse_grids_cover_every_pair_the_full_scan_accepts() {
        let mut state = 7u64;
        let mut segments = Vec::new();
        for k in 0..1500 {
            let a = Point3 {
                x: lcg(&mut state),
                y: lcg(&mut state),
                z: lcg(&mut state),
            };
            // mostly short segments, some long ones, some on cell boundaries
            let len = if k % 50 == 0 { 1.2 } else { 0.02 };
            let b = Point3 {
                x: (a.x + len * lcg(&mut state)).clamp(-1.0, 1.0),
                y: (a.y + len * lcg(&mut state)).clamp(-1.0, 1.0),
                z: (a.z + len * lcg(&mut state)).clamp(-1.0, 1.0),
            };
            let a = if k % 97 == 0 {
                Point3 {
                    x: 0.0625,
                    y: -0.125,
                    z: 0.0,
                }
            } else {
                a
            };
            segments.push((a, b));
        }
        let points: Vec<Point3> = segments.iter().map(|s| s.0).collect();
        for &radius in &[0.0001f32, 0.002, 0.05] {
            let grid = PointGrid::build(points.iter().copied(), radius);
            for (i, p) in points.iter().enumerate() {
                let cands = grid.neighbours(p);
                assert!(
                    cands.windows(2).all(|w| w[0] < w[1]),
                    "ascending and unique"
                );
                for (j, q) in points.iter().enumerate() {
                    let d2 = (p.x - q.x).powi(2) + (p.y - q.y).powi(2) + (p.z - q.z).powi(2);
                    if j != i && d2 < radius * radius {
                        assert!(
                            cands.binary_search(&(j as u32)).is_ok(),
                            "point {i}: missed {j}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[cfg(feature = "parallel")]
    fn anatomy_parallel_reconstruction_is_independent_of_worker_count() {
        let mut config = crate::config::NetworkConfig::default();
        config.num_hidden_layers = 2;
        config.num_hidden_per_layer_initial = 12;
        config.num_sensory_neurons = 0;
        config.num_output_neurons = 0;
        config.enforce_unique_geometry = true;
        let topo = (0..2)
            .map(|layer| {
                (0..12)
                    .map(|index| crate::topology::Node3D {
                        x: layer as f32 * 0.2,
                        y: index as f32 * 0.001,
                        z: 0.0,
                        layer,
                        ..Default::default()
                    })
                    .collect()
            })
            .collect();
        let build = || {
            Morphology::from_weights(
                &topo,
                &Vec::new(),
                &Vec::new(),
                &ndarray::Array2::zeros((12, 0)),
                &vec![ndarray::Array2::ones((12, 12))],
                &Vec::new(),
                &Vec::new(),
                &ndarray::Array2::zeros((0, 12)),
                &config,
                true,
            )
        };
        let serial_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let parallel_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let expected = serial_pool.install(build);
        assert_eq!(
            expected.synapses.len(),
            144,
            "exercise the parallel relaxation threshold"
        );
        let expected = serde_json::to_value(expected).unwrap();
        for _ in 0..3 {
            assert_eq!(
                expected,
                serde_json::to_value(parallel_pool.install(build)).unwrap()
            );
        }
    }

    #[test]
    fn evolve_threads_default_to_a_quarter_of_the_cores() {
        assert_eq!(evolve_threads_for(None, 16), 4);
        assert_eq!(evolve_threads_for(None, 3), 1);
        assert_eq!(evolve_threads_for(None, 0), 1);
        assert_eq!(evolve_threads_for(Some("6"), 16), 6);
        assert_eq!(evolve_threads_for(Some(" 2 "), 16), 2);
        assert_eq!(evolve_threads_for(Some("0"), 16), 1);
        assert_eq!(evolve_threads_for(Some("64"), 16), 16);
        assert_eq!(evolve_threads_for(Some("-1"), 16), 4);
        assert_eq!(evolve_threads_for(Some("many"), 16), 4);
        // Sized from the process's CPUs, not the asking thread's mask.
        assert_eq!(
            evolve_threads(),
            evolve_threads_for(
                std::env::var("NM_MORPHO_THREADS").ok().as_deref(),
                crate::affinity::process_parallelism()
            )
        );
    }

    /// A pass takes a free pool of its size or builds one, and only ever
    /// one pass has a pool; idle pools beyond the cap's threads are dropped,
    /// smallest first.
    #[test]
    #[cfg(feature = "parallel")]
    fn evolve_pools_are_reused_never_shared_and_capped() {
        use std::sync::Arc;
        let pools = EvolvePools::new(5);
        let first = pools.take(2).unwrap();
        let second = pools.take(2).unwrap();
        assert!(
            !Arc::ptr_eq(first.pool(), second.pool()),
            "a pool out is not shared"
        );
        assert_eq!(first.pool().current_num_threads(), 2);
        let first_pool = Arc::clone(first.pool());
        drop(first);
        let again = pools.take(2).unwrap();
        assert!(
            Arc::ptr_eq(&first_pool, again.pool()),
            "a free pool is reused"
        );
        let three = pools.take(3).unwrap();
        assert_eq!(
            three.pool().current_num_threads(),
            3,
            "none free of that size"
        );
        let three_pool = Arc::clone(three.pool());
        drop(again);
        drop(second);
        assert_eq!(pools.idle_threads(), 4);
        // 4 + 3 idle threads is past the cap of 5: a 2-thread pool goes,
        // and the 3-thread one stays.
        drop(three);
        assert_eq!(pools.idle_threads(), 5);
        assert_eq!(pools.in_use(), 0);
        assert!(Arc::ptr_eq(pools.take(3).unwrap().pool(), &three_pool));

        // A small pool coming back does not push out a large one.
        let pools = EvolvePools::new(4);
        let large = pools.take(4).unwrap();
        let large_pool = Arc::clone(large.pool());
        drop(large);
        drop(pools.take(1).unwrap());
        assert_eq!(pools.idle_threads(), 4);
        assert!(Arc::ptr_eq(pools.take(4).unwrap().pool(), &large_pool));
    }

    /// Passes together have at most twice the cap's threads out; past that
    /// a pass gets one. Threads come back when a lease is dropped.
    #[test]
    #[cfg(feature = "parallel")]
    fn threads_in_use_stay_within_twice_the_cap() {
        let pools = EvolvePools::new(4);
        let a = pools.take(4).unwrap();
        let b = pools.take(4).unwrap();
        assert_eq!(pools.in_use(), 8);
        let c = pools.take(4).unwrap();
        assert_eq!(
            c.pool().current_num_threads(),
            1,
            "at the bound: one thread"
        );
        assert_eq!(pools.in_use(), 9);
        drop(a);
        assert_eq!(pools.in_use(), 5);
        let d = pools.take(4).unwrap();
        assert_eq!(d.pool().current_num_threads(), 1, "4 more would make 9");
        assert_eq!(pools.in_use(), 6);
        let e = pools.take(2).unwrap();
        assert_eq!(e.pool().current_num_threads(), 2, "2 more make 8");
        assert_eq!(pools.in_use(), 8);
        drop((b, c, d, e));
        assert_eq!(pools.in_use(), 0);
        assert_eq!(pools.take(9).unwrap().pool().current_num_threads(), 4);
        assert_eq!(pools.take(0).unwrap().pool().current_num_threads(), 1);
        assert_eq!(pools.in_use(), 0);
    }

    /// Several large background passes at once keep the threads in use
    /// within the bound, and give them all back when they end, a panicking
    /// one included.
    #[test]
    #[cfg(feature = "parallel")]
    fn concurrent_large_passes_keep_the_thread_bound() {
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};
        let pools: &'static EvolvePools = Box::leak(Box::new(EvolvePools::new(4)));
        let (release, hold) = std::sync::mpsc::sync_channel::<()>(0);
        let hold = std::sync::Arc::new(std::sync::Mutex::new(hold));
        let (tx, rx) = channel();
        for _ in 0..6 {
            let (tx, hold) = (tx.clone(), std::sync::Arc::clone(&hold));
            spawn_on(pools, 4, move || {
                let _ = tx.send(rayon::current_num_threads());
                let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(60));
            });
        }
        let mut threads: Vec<usize> = (0..6)
            .map(|_| rx.recv_timeout(Duration::from_secs(60)).unwrap())
            .collect();
        threads.sort_unstable();
        assert_eq!(threads, [1, 1, 1, 1, 4, 4]);
        assert_eq!(
            pools.in_use(),
            12,
            "2 × 4 plus one thread for each pass past it"
        );
        spawn_on(pools, 4, || panic!("a background pass fails"));
        for _ in 0..6 {
            release.send(()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while pools.in_use() != 0 {
            assert!(
                Instant::now() < deadline,
                "{} threads still out",
                pools.in_use()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pools.idle_threads() <= 4);
    }

    /// A small pass runs on the calling thread, a larger one on a pool.
    #[test]
    #[cfg(feature = "parallel")]
    fn small_passes_run_on_the_caller_and_larger_ones_on_their_pool() {
        let here = std::thread::current().id();
        assert_eq!(run_on_evolve_pool(1, || std::thread::current().id()), here);
        let (thread, name) = run_on_evolve_pool(2, || {
            let thread = std::thread::current();
            (thread.id(), thread.name().map(str::to_owned))
        });
        assert_ne!(thread, here);
        assert!(name.is_some_and(|name| name.starts_with("aarnn-morpho-")));
    }

    /// A background pass runs as a job of its own pool. One that panics is
    /// caught (a spawned rayon job's panic would abort the process) and the
    /// next pass runs.
    #[test]
    #[cfg(feature = "parallel")]
    fn background_passes_run_on_their_pool_and_survive_a_panic() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        spawn_on_evolve_pool(2, || panic!("a background pass fails"));
        let (tx, rx) = channel();
        spawn_on_evolve_pool(2, move || {
            let _ = tx.send(std::thread::current().name().map(str::to_owned));
        });
        let name = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            name.as_deref()
                .is_some_and(|name| name.starts_with("aarnn-morpho-")),
            "ran on {name:?}"
        );
    }

    /// A small pass asks for one thread; a larger one, one per 4096
    /// synapses and segments.
    #[test]
    #[cfg(feature = "parallel")]
    fn evolve_threads_wanted_follow_the_arbor_size() {
        let (fixture, _) = evolve_pool_fixture();
        assert_eq!(fixture.evolve_threads_wanted(), 1);
        let mut m = Morphology::default();
        assert_eq!(m.evolve_threads_wanted(), 1);
        m.synapses = vec![fixture.synapses[0]; 2 * EVOLVE_ITEMS_PER_THREAD];
        m.axons = vec![vec![fixture.axons[0][0].clone()]];
        let segments = m.axons[0][0].segments.len();
        assert!(segments > 0);
        assert_eq!(m.evolve_threads_wanted(), 3);
        m.synapses.truncate(2 * EVOLVE_ITEMS_PER_THREAD - segments);
        assert_eq!(m.evolve_threads_wanted(), 2);
    }

    /// The process's CPU mask, the CPUs in it, and the calling thread's.
    #[cfg(all(feature = "parallel", target_os = "linux"))]
    fn cpu_masks() -> (libc::cpu_set_t, usize, usize) {
        // SAFETY: plain data out of the kernel, at most the size passed.
        unsafe {
            let size = std::mem::size_of::<libc::cpu_set_t>();
            let mut process: libc::cpu_set_t = std::mem::zeroed();
            let mut thread: libc::cpu_set_t = std::mem::zeroed();
            assert_eq!(
                libc::sched_getaffinity(libc::getpid(), size, &mut process),
                0
            );
            assert_eq!(libc::sched_getaffinity(0, size, &mut thread), 0);
            (
                process,
                libc::CPU_COUNT(&process) as usize,
                libc::CPU_COUNT(&thread) as usize,
            )
        }
    }

    /// A pool built from a thread pinned to one CPU (a rotated step
    /// thread, a GA worker) runs a pass, with every parallel section inside
    /// it, on `aarnn-morpho-*` threads that use all of the process's CPUs
    /// at the lower priority.
    #[test]
    #[cfg(feature = "parallel")]
    fn evolve_pool_runs_a_pass_on_its_own_threads_across_the_process_cpus() {
        let observed = std::thread::spawn(|| {
            #[cfg(target_os = "linux")]
            let process_cpus = {
                let (process, cpus, _) = cpu_masks();
                // Pin this thread to the process's first CPU.
                let first = (0..libc::CPU_SETSIZE as usize)
                    .find(|&cpu| unsafe { libc::CPU_ISSET(cpu, &process) })
                    .unwrap();
                // SAFETY: a valid one-CPU set of the size passed, for the
                // calling thread.
                unsafe {
                    let mut one: libc::cpu_set_t = std::mem::zeroed();
                    libc::CPU_SET(first, &mut one);
                    assert_eq!(
                        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &one),
                        0
                    );
                }
                assert_eq!(cpu_masks().2, 1, "the caller is pinned");
                cpus
            };
            // A pool built from this thread now, not one an earlier pass
            // built from an unpinned thread.
            let pools = EvolvePools::new(4);
            let lease = pools.take(4).unwrap();
            let observed = lease.pool().install(|| {
                let name = || std::thread::current().name().map(str::to_owned);
                let inner: Vec<Option<String>> = (0..256).into_par_iter().map(|_| name()).collect();
                #[cfg(target_os = "linux")]
                // SAFETY: plain syscalls on the calling thread's own id.
                let nice = unsafe {
                    let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
                    libc::getpriority(libc::PRIO_PROCESS, tid)
                };
                #[cfg(not(target_os = "linux"))]
                let nice = 0;
                #[cfg(target_os = "linux")]
                let cpus = cpu_masks().2;
                #[cfg(not(target_os = "linux"))]
                let cpus = 0;
                (name(), inner, rayon::current_num_threads(), nice, cpus)
            });
            #[cfg(not(target_os = "linux"))]
            let process_cpus = 0;
            (observed, process_cpus)
        })
        .join()
        .unwrap();
        let ((outer, inner, threads, nice, cpus), process_cpus) = observed;
        assert_eq!(threads, 4);
        for name in std::iter::once(outer).chain(inner) {
            assert!(
                name.as_deref()
                    .is_some_and(|name| name.starts_with("aarnn-morpho-")),
                "ran on {name:?}"
            );
        }
        #[cfg(target_os = "linux")]
        {
            assert!(nice >= EVOLVE_NICE, "evolution thread at nice {nice}");
            assert_eq!(cpus, process_cpus, "the pool thread's CPU mask");
        }
        let _ = (nice, cpus, process_cpus);
    }

    /// Two layers of 24 connected neurons: evolve draws from the generator
    /// (sprouting) and runs its parallel phases (energy, growth, spatial
    /// forces) on them.
    #[cfg(feature = "parallel")]
    fn evolve_pool_fixture() -> (Morphology, crate::config::NetworkConfig) {
        let config = crate::config::NetworkConfig {
            num_hidden_layers: 2,
            num_hidden_per_layer_initial: 24,
            num_sensory_neurons: 0,
            num_output_neurons: 0,
            dendrite_sprout_prob: 0.5,
            enforce_unique_geometry: false,
            ..Default::default()
        };
        let mut jitter = 7u64;
        let topo: Vec<Vec<crate::topology::Node3D>> = (0..2)
            .map(|layer| {
                (0..24)
                    .map(|index| crate::topology::Node3D {
                        x: layer as f32 * 0.2 + 0.02 * lcg(&mut jitter),
                        y: index as f32 * 0.02 - 0.24,
                        z: 0.02 * lcg(&mut jitter),
                        layer,
                        ..Default::default()
                    })
                    .collect()
            })
            .collect();
        let morphology = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &ndarray::Array2::zeros((24, 0)),
            &vec![ndarray::Array2::ones((24, 24))],
            &Vec::new(),
            &Vec::new(),
            &ndarray::Array2::zeros((0, 24)),
            &config,
            true,
        );
        (morphology, config)
    }

    /// Four evolve passes on the calling thread's generator; their results.
    #[cfg(feature = "parallel")]
    fn evolve_passes(m: &mut Morphology, config: &crate::config::NetworkConfig) -> String {
        let mut state = EvolveState::default();
        let mut results = String::new();
        for _ in 0..4 {
            let res = m.evolve(
                &mut state,
                config,
                true,
                10.0,
                #[cfg(feature = "opencl")]
                None,
            );
            results.push_str(&format!("{res:?}\n"));
        }
        results
    }

    /// Evolve's parallel phases are order-preserving maps of pure functions
    /// and its draws are on the calling thread, so a pass gives the same
    /// arbors, results and generator stream inline, through a pass's own
    /// pool and on pools of one or four threads.
    #[test]
    #[cfg(feature = "parallel")]
    fn evolve_gives_the_same_result_on_its_own_pool_and_any_thread_count() {
        const SEED: u64 = 0x5eed_f00d_9a55;
        let (base, config) = evolve_pool_fixture();
        let digest = |m: &Morphology, results: String, next: u64| {
            (serde_json::to_value(m).unwrap(), results, next)
        };

        // On the calling thread, as a pass ran before its own pool.
        let mut inline_m = base.clone();
        fastrand::seed(SEED);
        let results = evolve_passes(&mut inline_m, &config);
        let inline = digest(&inline_m, results, fastrand::u64(..));
        assert_ne!(
            serde_json::to_value(&base).unwrap(),
            inline.0,
            "the passes evolved the arbors"
        );
        fastrand::seed(SEED);
        assert_ne!(fastrand::u64(..), inline.2, "the passes drew");

        // On a pass's own pool: the caller's stream comes back advanced.
        let mut pooled_m = base.clone();
        fastrand::seed(SEED);
        let results = run_on_evolve_pool(4, || evolve_passes(&mut pooled_m, &config));
        assert_eq!(inline, digest(&pooled_m, results, fastrand::u64(..)));

        for threads in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let mut m = base.clone();
            let (results, next) = pool.install(|| {
                fastrand::seed(SEED);
                let results = evolve_passes(&mut m, &config);
                (results, fastrand::u64(..))
            });
            assert_eq!(inline, digest(&m, results, next), "{threads} threads");
        }
    }

    /// A pass on a pool that panics leaves the caller's generator as it was.
    #[test]
    #[cfg(feature = "parallel")]
    fn a_panicking_pass_leaves_the_callers_generator_alone() {
        fastrand::seed(0xba11_0dd5);
        let before = fastrand::get_seed();
        let unwound = std::panic::catch_unwind(|| {
            run_on_evolve_pool(2, || {
                fastrand::seed(7);
                let _ = fastrand::u64(..);
                panic!("a pass fails");
            })
        });
        assert!(unwound.is_err());
        assert_eq!(fastrand::get_seed(), before);
    }

    /// A pass that holds every thread of its pool leaves the global pool
    /// free: a parallel section there finishes while the pass runs.
    /// Evolve's phases on the global pool held each step's parallel sections
    /// for minutes. Every wait has its own bound, so a regression fails the
    /// test instead of hanging it.
    #[test]
    #[cfg(feature = "parallel")]
    fn global_pool_work_finishes_while_an_evolve_pass_runs() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};

        // The held pieces give up at this point whatever happens, so every
        // thread ends even when an assertion fails first.
        let give_up = Instant::now() + Duration::from_secs(180);
        let release = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicUsize::new(0));
        let (pass_done, pass_finished) = channel();
        {
            let (release, entered) = (release.clone(), entered.clone());
            std::thread::spawn(move || {
                run_on_evolve_pool(4, || {
                    // Far more pieces than threads: on the global pool they
                    // would take every one of its threads.
                    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
                    (0..64 * cores).into_par_iter().for_each(|_| {
                        entered.fetch_add(1, Ordering::SeqCst);
                        while !release.load(Ordering::SeqCst) && Instant::now() < give_up {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    });
                });
                let _ = pass_done.send(());
            });
        }
        let started = Instant::now() + Duration::from_secs(30);
        while entered.load(Ordering::SeqCst) == 0 && Instant::now() < started {
            std::thread::sleep(Duration::from_millis(1));
        }
        let pass_started = entered.load(Ordering::SeqCst) > 0;

        let (sum_done, sum) = channel();
        std::thread::spawn(move || {
            let _ = sum_done.send((0..10_000u64).into_par_iter().map(|x| 2 * x).sum::<u64>());
        });
        let sum = sum.recv_timeout(Duration::from_secs(60));
        let still_held = pass_finished.try_recv().is_err();
        release.store(true, Ordering::SeqCst);
        let finished = pass_finished.recv_timeout(Duration::from_secs(60));

        assert!(pass_started, "the pass started within 30 s");
        assert_eq!(
            sum,
            Ok(99_990_000),
            "the global pool's work finished within 60 s"
        );
        assert!(still_held, "the pass was still running");
        assert!(finished.is_ok(), "the released pass ended within 60 s");
    }

    thread_local! {
        /// Evolve passes running on this thread, nested ones included.
        static PASS_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Two networks' passes run at once, each on threads of its own: the
    /// second starts and ends while the first holds all of its threads, and
    /// no pass ever runs nested inside another on one thread.
    #[test]
    #[cfg(feature = "parallel")]
    fn two_passes_never_nest_or_wait_for_each_other() {
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc::channel;
        use std::sync::{Arc, Mutex};
        use std::thread::ThreadId;
        use std::time::{Duration, Instant};

        /// Threads a pass ran on; for the thread it started on, the passes
        /// on that thread then, this one included.
        type Seen = Arc<Mutex<Vec<(ThreadId, Option<String>, Option<usize>)>>>;
        fn note(seen: &Seen, depth: Option<usize>) {
            let thread = std::thread::current();
            seen.lock()
                .unwrap()
                .push((thread.id(), thread.name().map(str::to_owned), depth));
        }
        /// Runs `work` as one pass started on this thread.
        fn as_pass<R>(seen: &Seen, work: impl FnOnce() -> R) -> R {
            let depth = PASS_DEPTH.with(|depth| {
                depth.set(depth.get() + 1);
                depth.get()
            });
            note(seen, Some(depth));
            let out = work();
            PASS_DEPTH.with(|depth| depth.set(depth.get() - 1));
            out
        }

        let give_up = Instant::now() + Duration::from_secs(180);
        let (first_seen, second_seen): (Seen, Seen) = Default::default();
        let second_done = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicUsize::new(0));
        let (first_tx, first_rx) = channel();
        {
            let (seen, second_done, entered) =
                (first_seen.clone(), second_done.clone(), entered.clone());
            std::thread::spawn(move || {
                let held = run_on_evolve_pool(4, || {
                    as_pass(&seen, || {
                        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
                        // Each piece waits until the second pass has ended.
                        (0..64 * cores).into_par_iter().for_each(|_| {
                            entered.fetch_add(1, Ordering::SeqCst);
                            note(&seen, None);
                            while !second_done.load(Ordering::SeqCst) && Instant::now() < give_up {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        });
                        Instant::now() < give_up
                    })
                });
                let _ = first_tx.send(held);
            });
        }
        let started = Instant::now() + Duration::from_secs(30);
        while entered.load(Ordering::SeqCst) == 0 && Instant::now() < started {
            std::thread::sleep(Duration::from_millis(1));
        }
        let first_started = entered.load(Ordering::SeqCst) > 0;

        let (second_tx, second_rx) = channel();
        {
            let (seen, second_done) = (second_seen.clone(), second_done.clone());
            std::thread::spawn(move || {
                run_on_evolve_pool(4, || {
                    as_pass(&seen, || {
                        (0..256).into_par_iter().for_each(|_| note(&seen, None));
                    })
                });
                second_done.store(true, Ordering::SeqCst);
                let _ = second_tx.send(());
            });
        }
        let second = second_rx.recv_timeout(Duration::from_secs(60));
        let first = first_rx.recv_timeout(Duration::from_secs(60));
        // Whatever happened, let the first pass's pieces go.
        second_done.store(true, Ordering::SeqCst);

        assert!(first_started, "the first pass started within 30 s");
        assert!(second.is_ok(), "the second pass ended within 60 s");
        assert_eq!(first, Ok(true), "the first pass ended, not at give-up");
        let (first_seen, second_seen) = (first_seen.lock().unwrap(), second_seen.lock().unwrap());
        for (thread, name, depth) in first_seen.iter().chain(second_seen.iter()) {
            assert!(
                depth.is_none_or(|depth| depth == 1),
                "{name:?} ({thread:?}) ran passes nested"
            );
            assert!(
                name.as_deref()
                    .is_some_and(|name| name.starts_with("aarnn-morpho-")),
                "ran on {name:?}"
            );
        }
        let starts = |seen: &[(ThreadId, Option<String>, Option<usize>)]| {
            seen.iter().filter(|(_, _, depth)| depth.is_some()).count()
        };
        assert_eq!((starts(&first_seen), starts(&second_seen)), (1, 1));
        let threads = |seen: &[(ThreadId, Option<String>, Option<usize>)]| -> HashSet<ThreadId> {
            seen.iter().map(|(thread, _, _)| *thread).collect()
        };
        assert!(
            threads(&first_seen).is_disjoint(&threads(&second_seen)),
            "the two passes shared a thread"
        );
    }

    #[test]
    fn test_point3_ops() {
        let p1 = Point3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        };
        let p2 = Point3 {
            x: 4.0,
            y: 5.0,
            z: 6.0,
        };

        let sum = p1.add(p2);
        assert_eq!(sum.x, 5.0);
        assert_eq!(sum.y, 7.0);
        assert_eq!(sum.z, 9.0);

        let dist = p1.dist(p2);
        let expected = ((3.0f32.powi(2) + 3.0f32.powi(2) + 3.0f32.powi(2)) as f32).sqrt();
        assert!((dist - expected).abs() < 1e-6);
    }

    #[test]
    fn test_spatial_grid() {
        let mut grid = SpatialGrid {
            entities: Vec::new(),
            cell_starts: vec![0; 1001],
            dim: 10,
            cell_size: 1.0,
        };
        let p = Point3 {
            x: 1.5,
            y: 2.5,
            z: 3.5,
        };
        let key = grid.get_key(p).unwrap();

        grid.entities.push(GridEntity {
            pos: p,
            stimuli: 1.0,
        });
        for i in (key + 1)..=1000 {
            grid.cell_starts[i] = 1;
        }

        let retrieved = grid.cell_entities(key);
        assert_eq!(retrieved.len(), 1);
        assert_eq!(retrieved[0].pos.x, 1.5);
    }

    #[cfg(feature = "opencl")]
    #[test]
    fn gpu_morphology_energy_matches_cpu_with_skull_ambient() {
        if std::env::var("NM_ENABLE_OPENCL_IN_TESTS").ok().as_deref() != Some("1") {
            return;
        }

        use crate::cl_compute::OpenCLManager;
        use crate::config::NetworkConfig;
        use crate::topology::Node3D;
        use ndarray::Array2;

        let mut config = NetworkConfig::default();
        config.num_sensory_neurons = 1;
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 1;
        config.num_output_neurons = 1;
        config.energy_attraction_radius = 0.8;
        config.energy_kernel_k = 0.7;
        config.enforce_unique_geometry = false;

        let hidden = vec![vec![Node3D {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            layer: 0,
            ..Default::default()
        }]];
        let sensory = vec![Node3D {
            x: -0.25,
            y: 0.0,
            z: 0.0,
            layer: 0,
            ..Default::default()
        }];
        let output = vec![Node3D {
            x: 0.25,
            y: 0.0,
            z: 0.0,
            layer: 1,
            ..Default::default()
        }];
        let w_in = Array2::from_elem((1, 1), 0.5);
        let w_hh_fwd = Vec::new();
        let w_hh_bwd = Vec::new();
        let w_out = Array2::from_elem((1, 1), 0.5);
        let mut morphology = Morphology::from_weights(
            &hidden,
            &sensory,
            &output,
            &w_in,
            &w_hh_fwd,
            &w_hh_bwd,
            &Vec::new(),
            &w_out,
            &config,
            true,
        );
        morphology.skull_membrane = Some(SkullMembrane {
            center: Point3::default(),
            radius: 1.0,
            radii: Some((1.0, 0.9, 0.8)),
            alpha_radius: None,
            energy_fluctuation: 0.37,
        });
        morphology.populate_grid(config.energy_attraction_radius);

        let points = [
            Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            Point3 {
                x: 0.4,
                y: 0.2,
                z: -0.1,
            },
            Point3 {
                x: 1.1,
                y: 0.0,
                z: 0.0,
            },
        ];
        let sources = morphology
            .spatial_index
            .as_ref()
            .map(|index| index.entities());
        let cpu = morphology.energies_at_cpu(
            &points,
            config.energy_attraction_radius,
            config.energy_kernel_k,
        );
        let manager = OpenCLManager::new_with_preferred_device_index(0)
            .expect("opt-in morphology parity requires a usable accelerator");
        let gpu = morphology.energies_at_gpu(
            &points,
            sources,
            config.energy_attraction_radius,
            config.energy_kernel_k,
            &manager,
        );

        for (index, (&actual, &expected)) in gpu.iter().zip(&cpu).enumerate() {
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "morphology energy diverged at {index}: GPU={actual:.8}, CPU={expected:.8}"
            );
        }
    }

    #[test]
    fn test_octree_energy_at_matches_bruteforce() {
        let entities = vec![
            GridEntity {
                pos: Point3 {
                    x: -0.5,
                    y: 0.2,
                    z: 0.1,
                },
                stimuli: 0.8,
            },
            GridEntity {
                pos: Point3 {
                    x: 0.3,
                    y: -0.1,
                    z: -0.2,
                },
                stimuli: 1.2,
            },
            GridEntity {
                pos: Point3 {
                    x: 0.9,
                    y: 0.9,
                    z: 0.9,
                },
                stimuli: 0.5,
            },
        ];
        let oct = OctreeIndex::build(entities.clone(), 0.2);
        let p = Point3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        let radius = 0.8;
        let k = 0.4;
        let r2 = radius * radius;

        let brute: f32 = entities
            .iter()
            .map(|e| {
                let d2 = p.dist_sq(e.pos);
                if d2 < r2 {
                    e.stimuli / (1.0 + k * d2)
                } else {
                    0.0
                }
            })
            .sum();

        let octree_val = oct.energy_at(p, radius, k);
        assert!((octree_val - brute).abs() < 1e-5);
    }

    #[test]
    fn anatomy_growth_intervals_do_not_throw_existing_arbors_outwards() {
        let mut config = crate::config::NetworkConfig::default();
        config.num_hidden_layers = 1;
        config.num_hidden_per_layer_initial = 1;
        config.num_sensory_neurons = 0;
        config.num_output_neurons = 0;
        config.dendrite_sprout_prob = 0.0;
        config.component_decay_rate = 1.0;
        config.component_pruning_threshold = 0.0;
        config.enforce_unique_geometry = false;
        let topo = vec![vec![crate::topology::Node3D::default()]];
        let empty = ndarray::Array2::<f64>::zeros((0, 0));
        let mut m = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &empty,
            &Vec::new(),
            &Vec::new(),
            &Vec::new(),
            &empty,
            &config,
            false,
        );
        let p = |x| Point3 { x, y: 0.0, z: 0.0 };
        m.axons[0][0].segments = vec![
            AxonSeg {
                from: p(0.0),
                to: p(0.05),
                length: 0.05,
                stimuli: 1.0,
                ..Default::default()
            },
            AxonSeg {
                from: p(0.05),
                to: p(0.15),
                length: 0.1,
                stimuli: 1.0,
                parent_idx: Some(0),
                is_trunk: false,
                ..Default::default()
            },
        ];
        m.dendrites[0][0].tree.branches = vec![
            DendSeg {
                from: p(-0.05),
                to: p(0.0),
                length: 0.05,
                stimuli: 1.0,
                ..Default::default()
            },
            DendSeg {
                from: p(-0.15),
                to: p(-0.05),
                length: 0.1,
                stimuli: 1.0,
                parent_idx: Some(0),
                is_trunk: false,
                ..Default::default()
            },
        ];
        m.axons[0][0].segments.push(AxonSeg {
            from: p(0.10),
            to: Point3 {
                x: 0.15,
                y: 0.05,
                z: 0.0,
            },
            length: 0.071,
            stimuli: 1.0,
            parent_idx: Some(1),
            is_trunk: false,
            ..Default::default()
        });
        for _ in 0..8 {
            let old_axon = m.axons[0][0].segments[1].to;
            let old_dendrite = m.dendrites[0][0].tree.branches[1].from;
            m.evolve(
                &mut EvolveState::default(),
                &config,
                false,
                1000.0,
                #[cfg(feature = "opencl")]
                None,
            );
            let parent = &m.axons[0][0].segments[1];
            let branch = &m.axons[0][0].segments[2];
            assert!(
                branch.from.dist(parent.from.lerp(parent.to, 0.5)) < 1e-5,
                "intermediate attachment changed to the root hub"
            );
            assert!(old_axon.dist(m.axons[0][0].segments[1].to) <= 0.020_01);
            assert!(old_dendrite.dist(m.dendrites[0][0].tree.branches[1].from) <= 0.020_01);
            for (a, b) in m.axons[0][0].segments.iter().map(|s| (s.from, s.to)).chain(
                m.dendrites[0][0]
                    .tree
                    .branches
                    .iter()
                    .map(|s| (s.from, s.to)),
            ) {
                assert!(
                    a.mag() < 0.4 && b.mag() < 0.4,
                    "unbounded arbor {a:?} -> {b:?}"
                );
            }
        }
    }

    #[test]
    fn anatomy_growth_candidate_stalls_at_membrane_and_limits_vector_length() {
        let mut m = Morphology::new();
        m.skull_membrane = Some(SkullMembrane {
            center: Point3::default(),
            radius: 1.0,
            radii: Some((1.0, 0.5, 0.25)),
            alpha_radius: None,
            energy_fluctuation: 0.0,
        });
        let old = Point3 {
            x: 0.959,
            y: 0.0,
            z: 0.0,
        };
        let blocked = m.bounded_growth_candidate(old, Point3 { x: 5.0, ..old }, 0.02);
        assert!(old.dist(blocked) <= f32::EPSILON);
        for i in 1..100 {
            let candidate = Point3 {
                x: i as f32,
                y: -(i as f32),
                z: i as f32 * 0.5,
            };
            assert!(
                m.bounded_growth_candidate(Point3::default(), candidate, 2.0)
                    .mag()
                    <= 0.020_001
            );
        }
    }

    #[test]
    fn energy_biased_growth_search_is_repeatable_and_step_bounded() {
        let mut morphology = Morphology::new();
        morphology.skull_membrane = Some(SkullMembrane {
            center: Point3::default(),
            radius: 1.0,
            radii: Some((1.0, 1.0, 1.0)),
            alpha_radius: None,
            energy_fluctuation: 0.2,
        });
        morphology.populate_grid(0.5);
        let start = Point3 {
            x: 0.1,
            y: -0.2,
            z: 0.15,
        };
        let first = morphology.seek_energy_biased(
            start,
            0.5,
            0.7,
            0.8,
            Point3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
            0.5,
            None,
            0.0,
        );
        let second = morphology.seek_energy_biased(
            start,
            0.5,
            0.7,
            0.8,
            Point3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
            0.5,
            None,
            0.0,
        );
        assert!(first.dist(second) <= f32::EPSILON);
        assert!(start.dist(first) <= 0.020_001);
    }

    #[test]
    fn unique_points_and_min_dist() {
        // Build tiny topology with 2 layers, 2 neurons each
        use crate::topology::Node3D;
        let topo: Vec<Vec<Node3D>> = vec![
            vec![
                Node3D {
                    x: -0.2,
                    y: 0.0,
                    z: 0.1,
                    layer: 0,
                    ..Default::default()
                },
                Node3D {
                    x: 0.0,
                    y: 0.2,
                    z: -0.1,
                    layer: 0,
                    ..Default::default()
                },
            ],
            vec![
                Node3D {
                    x: 0.5,
                    y: 0.1,
                    z: 0.2,
                    layer: 1,
                    ..Default::default()
                },
                Node3D {
                    x: 0.6,
                    y: -0.1,
                    z: -0.2,
                    layer: 1,
                    ..Default::default()
                },
            ],
        ];
        let w_in = ndarray::Array2::<f64>::from_elem((2, 2), 0.2);
        let w_hh_fwd = vec![ndarray::Array2::<f64>::from_elem((2, 2), 0.3)];
        let w_hh_bwd = vec![ndarray::Array2::<f64>::from_elem((2, 2), 0.1)];
        let w_out = ndarray::Array2::<f64>::from_elem((2, 2), 0.4);
        let mut config = crate::config::NetworkConfig::default();
        config.num_sensory_neurons = 2;
        config.num_output_neurons = 2;
        config.seg_eps = 0.0015;
        config.max_reroute_tries = 12;
        config.enforce_unique_geometry = true;
        config.relax_iters = 8;
        config.relax_step = 0.005;
        config.use_mid_bends = true;
        config.synapse_offset = 0.05;
        config.aarnn_velocity = 10.0;

        let m = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &w_in,
            &w_hh_fwd,
            &w_hh_bwd,
            &Vec::new(),
            &w_out,
            &config,
            false,
        );
        // Ensure points are unique (quantized)
        let mut set = HashSet::new();
        let q = |p: &Point3| -> (i32, i32, i32) {
            (
                ((p.x * 1000.0).round() as i32),
                ((p.y * 1000.0).round() as i32),
                ((p.z * 1000.0).round() as i32),
            )
        };
        for s in &m.synapses {
            assert!(set.insert(q(&s.pre_site)));
            assert!(set.insert(q(&s.post_site)));
        }
        // Ensure no identical segments
        for i in 0..m.synapses.len() {
            for j in 0..i {
                let s1 = &m.synapses[i];
                let s2 = &m.synapses[j];
                // Skip if they share a pre or post neuron, or are reciprocal
                if (s1.pre_layer() == s2.pre_layer() && s1.pre_id() == s2.pre_id())
                    || (s1.post_layer() == s2.post_layer() && s1.post_id() == s2.post_id())
                    || (s1.pre_layer() == s2.post_layer()
                        && s1.pre_id() == s2.post_id()
                        && s1.post_layer() == s2.pre_layer()
                        && s1.post_id() == s2.pre_id())
                {
                    continue;
                }
                let d = seg_seg_min_dist_sq(s1.pre_site, s1.post_site, s2.pre_site, s2.post_site);
                assert!(
                    d >= (config.seg_eps * 0.5),
                    "Segments {} and {} are too close: {}",
                    i,
                    j,
                    d
                );
            }
        }
    }

    #[test]
    fn matrix_connectome_edges_seed_complete_aarnn_routes_deterministically() {
        use crate::topology::Node3D;

        let topo = vec![
            vec![Node3D {
                x: -0.2,
                y: 0.0,
                z: 0.0,
                layer: 0,
                ..Default::default()
            }],
            vec![Node3D {
                x: 0.2,
                y: 0.0,
                z: 0.0,
                layer: 1,
                ..Default::default()
            }],
        ];
        let sensory = vec![Node3D {
            x: -0.45,
            y: 0.0,
            z: 0.0,
            layer: 0,
            ..Default::default()
        }];
        let output = vec![Node3D {
            x: 0.45,
            y: 0.0,
            z: 0.0,
            layer: 2,
            ..Default::default()
        }];
        let w_in = ndarray::Array2::from_elem((1, 1), 0.5);
        let w_hh_fwd = vec![ndarray::Array2::from_elem((1, 1), 0.5)];
        let w_hh_bwd = vec![ndarray::Array2::from_elem((1, 1), 0.5)];
        let w_hh_rec = vec![
            ndarray::Array2::from_elem((1, 1), 0.5),
            ndarray::Array2::from_elem((1, 1), 0.5),
        ];
        let w_out = ndarray::Array2::from_elem((1, 1), 0.5);
        let mut config = crate::config::NetworkConfig::default();
        config.num_sensory_neurons = 1;
        config.num_output_neurons = 1;
        config.num_hidden_layers = 2;
        config.synapse_offset = 0.04;
        config.enforce_unique_geometry = false;

        let build = || {
            Morphology::from_weights(
                &topo, &sensory, &output, &w_in, &w_hh_fwd, &w_hh_bwd, &w_hh_rec, &w_out, &config,
                true,
            )
        };
        let first = build();
        let second = build();

        assert_eq!(first.synapses.len(), 6);
        assert_eq!(
            first
                .synapses
                .iter()
                .filter(|synapse| synapse.kind == SynKind::In)
                .count(),
            1
        );
        assert_eq!(
            first
                .synapses
                .iter()
                .filter(|synapse| synapse.kind == SynKind::HiddenFwd)
                .count(),
            1
        );
        assert_eq!(
            first
                .synapses
                .iter()
                .filter(|synapse| synapse.kind == SynKind::HiddenBwd)
                .count(),
            1
        );
        assert_eq!(
            first
                .synapses
                .iter()
                .filter(|synapse| synapse.kind == SynKind::HiddenRec)
                .count(),
            2
        );
        assert_eq!(
            first
                .synapses
                .iter()
                .filter(|synapse| synapse.kind == SynKind::Out)
                .count(),
            1
        );

        for synapse in &first.synapses {
            let axon_segments = if synapse.pre_layer() < 0 {
                &first.sensory_axons[synapse.pre_id()].segments
            } else {
                &first.axons[synapse.pre_layer() as usize][synapse.pre_id()].segments
            };
            let dendrite_branches = if synapse.post_layer() == topo.len() as isize {
                &first.output_dendrites[synapse.post_id()].tree.branches
            } else {
                &first.dendrites[synapse.post_layer() as usize][synapse.post_id()]
                    .tree
                    .branches
            };
            assert!(
                synapse
                    .axon_seg_idx()
                    .is_some_and(|index| index < axon_segments.len()),
                "matrix edge {:?} has no committed axon route",
                synapse.kind
            );
            assert!(
                synapse
                    .dend_seg_idx()
                    .is_some_and(|index| index < dendrite_branches.len()),
                "matrix edge {:?} has no committed dendrite route",
                synapse.kind
            );
        }

        assert_eq!(
            first
                .synapses
                .iter()
                .map(|synapse| format!("{synapse:?}"))
                .collect::<Vec<_>>(),
            second
                .synapses
                .iter()
                .map(|synapse| format!("{synapse:?}"))
                .collect::<Vec<_>>(),
            "rebuilding the same connectome must not change route order or geometry"
        );
    }

    #[test]
    fn dendrite_compartments_reflect_cell_structure_types() {
        use crate::topology::Node3D;

        let topo: Vec<Vec<Node3D>> = vec![
            vec![Node3D {
                x: -0.2,
                y: 0.0,
                z: 0.0,
                layer: 0,
                type_name: Some("L5_Pyramidal".to_string()),
                ..Default::default()
            }],
            vec![Node3D {
                x: 0.2,
                y: 0.0,
                z: 0.0,
                layer: 1,
                type_name: Some("Interneuron".to_string()),
                ..Default::default()
            }],
        ];

        let w_in = ndarray::Array2::<f64>::from_elem((1, 3), 0.25);
        let w_hh_fwd = vec![ndarray::Array2::<f64>::from_elem((1, 1), 0.35)];
        let w_hh_bwd = vec![ndarray::Array2::<f64>::zeros((1, 1))];
        let w_out = ndarray::Array2::<f64>::from_elem((1, 1), 0.20);

        let mut config = crate::config::NetworkConfig::default();
        config.num_sensory_neurons = 3;
        config.num_output_neurons = 1;
        config.synapse_offset = 0.05;
        config.enforce_unique_geometry = false;

        let m = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &w_in,
            &w_hh_fwd,
            &w_hh_bwd,
            &Vec::new(),
            &w_out,
            &config,
            false,
        );

        let pyr = &m.dendrites[0][0];
        let pyr_trunks: Vec<_> = pyr.tree.branches.iter().filter(|s| s.is_trunk).collect();
        assert!(
            pyr_trunks
                .iter()
                .any(|s| s.dendrite_type == DendriteType::Apical),
            "pyramidal neuron should include apical trunk"
        );
        assert!(
            pyr_trunks
                .iter()
                .any(|s| s.dendrite_type == DendriteType::Basal),
            "pyramidal neuron should include basal trunk"
        );

        let intn = &m.dendrites[1][0];
        let intn_trunks: Vec<_> = intn.tree.branches.iter().filter(|s| s.is_trunk).collect();
        assert!(
            intn_trunks
                .iter()
                .all(|s| s.dendrite_type != DendriteType::Apical),
            "interneuron should not force apical trunks"
        );
        assert!(
            intn_trunks.iter().all(|s| s.trunk_len_from_soma > 0.0),
            "initial trunk length from soma should be tracked"
        );
    }

    #[test]
    fn spatial_forces_limit_single_step_soma_motion() {
        use crate::config::BrainRegionConfig;
        use crate::topology::Node3D;

        let topo: Vec<Vec<Node3D>> = vec![vec![Node3D {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            layer: 0,
            region_name: Some("HugeRegion".to_string()),
            ..Default::default()
        }]];
        let w_in = ndarray::Array2::<f64>::zeros((1, 0));
        let w_hh_fwd: Vec<ndarray::Array2<f64>> = Vec::new();
        let w_hh_bwd: Vec<ndarray::Array2<f64>> = Vec::new();
        let w_out = ndarray::Array2::<f64>::zeros((0, 1));

        let mut config = crate::config::NetworkConfig::default();
        config.num_sensory_neurons = 0;
        config.num_output_neurons = 0;
        config.min_node_sep = 0.02;
        config.spatial_repulsion_strength = 0.0;
        config.spatial_clumping_strength = 1.0;
        config.columnar_enabled = false;
        config.brain_regions.push(BrainRegionConfig {
            name: "HugeRegion".to_string(),
            shape: None,
            center: [35.0, 0.0, 25.0],
            radii: [35.0, 55.0, 30.0],
            type_distribution: Vec::new(),
        });

        let mut m = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &w_in,
            &w_hh_fwd,
            &w_hh_bwd,
            &Vec::new(),
            &w_out,
            &config,
            false,
        );
        let p0 = m.somas[0][0].pos;
        m.apply_spatial_forces(&config, true, 1.0);
        let p1 = m.somas[0][0].pos;

        let moved = p0.dist(p1);
        let max_move = (config.min_node_sep * 0.25).clamp(0.001, 0.01) + 1e-6;
        assert!(
            moved <= max_move,
            "Soma moved too far in one step: moved={moved:.6}, limit={max_move:.6}"
        );
    }

    /// Builds and runs with and without the `parallel` feature: the forces are
    /// worked out soma by soma and must come back in the order of the somas.
    #[test]
    fn spatial_forces_go_to_their_own_soma() {
        use crate::topology::Node3D;

        let at = |x: f32| Node3D {
            x,
            layer: 0,
            ..Default::default()
        };
        // The first and the third soma stand too close together, the second is alone.
        let topo: Vec<Vec<Node3D>> = vec![vec![at(0.0), at(0.5), at(0.01)]];
        let w_in = ndarray::Array2::<f64>::zeros((3, 0));
        let w_out = ndarray::Array2::<f64>::zeros((0, 3));

        let mut config = crate::config::NetworkConfig::default();
        config.num_sensory_neurons = 0;
        config.num_output_neurons = 0;
        config.min_node_sep = 0.02;
        config.spatial_repulsion_strength = 1.0;
        config.spatial_clumping_strength = 0.0;
        config.columnar_enabled = false;

        let mut m = Morphology::from_weights(
            &topo,
            &Vec::new(),
            &Vec::new(),
            &w_in,
            &Vec::new(),
            &Vec::new(),
            &Vec::new(),
            &w_out,
            &config,
            false,
        );
        for (soma, x) in m.somas[0].iter_mut().zip([0.0, 0.5, 0.01]) {
            soma.pos = Point3 { x, y: 0.0, z: 0.0 };
        }
        m.apply_spatial_forces(&config, true, 1.0);

        let x: Vec<f32> = m.somas[0].iter().map(|s| s.pos.x).collect();
        assert!(x[0] < 0.0, "first soma must be pushed to the left: {x:?}");
        assert_eq!(x[1], 0.5, "the soma without a neighbour must stay: {x:?}");
        assert!(x[2] > 0.01, "third soma must be pushed to the right: {x:?}");
    }
}
