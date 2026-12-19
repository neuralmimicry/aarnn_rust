// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Per-individual fly eye lattice (`aarnn-ommatidia-lattice-v2`) from a
//! complete import's medulla columns ([`crate::vision`]).
//!
//! The generic eye (`tools/fly-pair-mujoco/lattice/drosophila_eye_lattice.json`,
//! the NeuroMechFly eye: 721 ommatidia per eye) is one eye for every fly.
//! Each fly's eye should match its own connectome: one ommatidium per
//! cartridge column, laid out on the eye as the columns lie in the optic
//! lobe (retinotopy). Real Drosophila have roughly 700-900 ommatidia per eye
//! depending on sex and individual (females larger eyes, Hilbrant et al.
//! 2014, doi:10.1186/s12862-014-0240-x; size varies mainly through ommatidia
//! number, Posnien et al. 2012, doi:10.1371/journal.pone.0037346).
//!
//! Cartridges. A column is a cartridge when it holds R7/R8 photoreceptors or
//! a lamina monopolar cell L1, L2 or L3 (the R1-R6 targets; lamina neurons
//! develop only where photoreceptor axons arrive). R1-R6 are not traced in
//! either dataset. Columns with none of these are medulla-only and get no
//! ommatidium, unless the generic eye's match already gave them one (kept,
//! so ids stay valid).
//!
//! Ids. A column the generic-eye match paired with an ommatidium keeps that
//! id; each other cartridge column gets a new id counting up from the
//! generic eye's count, in column order.
//!
//! Placement:
//! 1. Column coordinate: the dataset's hex coordinate where most columns
//!    have one (male CNS; an affine sheet -> hex fit fills the rest),
//!    otherwise the column's position on the optic-lobe sheet.
//! 2. A smooth global map from that coordinate to the head-frame axis: a
//!    cubic polynomial per axis component fitted by least squares to the
//!    matched columns' generic axes, refitted without pairs whose residual
//!    exceeds three times the median. It keeps the generic eye's field of
//!    view, orientation and chiasm inversion and averages out the local
//!    disorder of the one-to-one match.
//! 3. Spacing from the eye's outline: the convex hull of the mapped axes in
//!    an azimuthal-equidistant projection (plus half a row along the rim)
//!    shared by N ommatidia on a hexagonal lattice.
//! 4. Repair: a column mapped over 1.6 spacings from every one of its
//!    neighbours takes their mean axis.
//! 5. Smoothing: five passes in which each column's axis becomes the mean
//!    of its own and its neighbouring columns' axes. Noisy positions (BANC)
//!    fold the map locally (a column on the wrong side of its neighbours);
//!    the relaxation alone cannot pass ommatidia through each other.
//! 6. Relaxation on the sphere: each column's ommatidium is pulled to one
//!    spacing from its neighbouring columns', pushed off anything closer
//!    than one spacing, and held weakly to the smoothed map.
//!
//! Pale/yellow: a column whose photoreceptors are typed pale (R7p/R8p) or
//! yellow (R7y/R8y) gives its ommatidium that type. Otherwise a matched
//! ommatidium keeps the generic flag and a new one is drawn
//! deterministically at the typed pale fraction of that eye (the generic
//! fraction when none are typed).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::vision::{Lattice, Omm as GenericOmm};

const DEGREE: usize = 3;
const SMOOTH_ITERS: usize = 5;
const RELAX_ITERS: usize = 600;
const REPEL: f64 = 1.0;
const ANCHOR: f64 = 0.01;
const REGRAFT_CUT: f64 = 1.6;

type V3 = [f64; 3];

fn from_az_el(az: f64, el: f64) -> V3 {
    [el.cos() * az.cos(), el.cos() * az.sin(), el.sin()]
}
fn az_el(v: &V3) -> (f64, f64) {
    (v[1].atan2(v[0]), v[2].clamp(-1.0, 1.0).asin())
}
fn dot(a: &V3, b: &V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(v: V3) -> V3 {
    let n = dot(&v, &v).sqrt().max(1e-12);
    [v[0] / n, v[1] / n, v[2] / n]
}
fn angle(a: &V3, b: &V3) -> f64 {
    dot(a, b).clamp(-1.0, 1.0).acos()
}

/// Solve the n x n system a x = b (Gaussian elimination, partial pivoting).
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for k in c + 1..n {
            let f = a[k][c] / a[c][c];
            for j in c..n {
                a[k][j] -= f * a[c][j];
            }
            b[k] -= f * b[c];
        }
    }
    let mut x = vec![0.0; n];
    for c in (0..n).rev() {
        let s: f64 = (c + 1..n).map(|j| a[c][j] * x[j]).sum();
        x[c] = (b[c] - s) / a[c][c];
    }
    Some(x)
}

/// Monomials x^i y^j, i + j <= degree.
fn terms(p: [f64; 2], degree: usize) -> Vec<f64> {
    let mut t = Vec::new();
    for d in 0..=degree {
        for i in 0..=d {
            t.push(p[0].powi(i as i32) * p[1].powi((d - i) as i32));
        }
    }
    t
}

/// Least-squares polynomial map from 2D points to values.
fn poly_fit(ps: &[[f64; 2]], ys: &[f64], degree: usize) -> Option<Vec<f64>> {
    let n = terms([0.0, 0.0], degree).len();
    let mut a = vec![vec![0.0; n]; n];
    let mut b = vec![0.0; n];
    for (p, y) in ps.iter().zip(ys) {
        let t = terms(*p, degree);
        for i in 0..n {
            for j in 0..n {
                a[i][j] += t[i] * t[j];
            }
            b[i] += t[i] * y;
        }
    }
    let ridge = 1e-9 * (0..n).map(|i| a[i][i]).sum::<f64>().max(1e-12);
    for (i, row) in a.iter_mut().enumerate() {
        row[i] += ridge;
    }
    solve(a, b)
}

struct DirMap {
    coef: [Vec<f64>; 3],
    centre: [f64; 2],
    scale: [f64; 2],
}

impl DirMap {
    fn local(&self, p: [f64; 2]) -> [f64; 2] {
        [
            (p[0] - self.centre[0]) / self.scale[0],
            (p[1] - self.centre[1]) / self.scale[1],
        ]
    }
    fn fit(pairs: &[([f64; 2], V3)], centre: [f64; 2], scale: [f64; 2]) -> Option<Self> {
        let mut m = DirMap {
            coef: [Vec::new(), Vec::new(), Vec::new()],
            centre,
            scale,
        };
        let ps: Vec<[f64; 2]> = pairs.iter().map(|(p, _)| m.local(*p)).collect();
        for k in 0..3 {
            let ys: Vec<f64> = pairs.iter().map(|(_, d)| d[k]).collect();
            m.coef[k] = poly_fit(&ps, &ys, DEGREE)?;
        }
        Some(m)
    }
    fn eval(&self, p: [f64; 2]) -> V3 {
        let t = terms(self.local(p), DEGREE);
        let c = |k: usize| self.coef[k].iter().zip(&t).map(|(a, b)| a * b).sum::<f64>();
        norm([c(0), c(1), c(2)])
    }
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
fn hash_str(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// One medulla column, as the lattice builder sees it.
#[derive(Debug, Clone)]
pub struct ColumnIn {
    /// The generic eye's ommatidium the import's one-to-one match gave it.
    pub generic_omm: Option<usize>,
    /// Dataset hex coordinate (male CNS) and optic-lobe sheet position.
    pub hex: Option<[f64; 2]>,
    pub sheet: Option<[f64; 2]>,
    pub cartridge: bool,
    /// Typed pale (Some(true)) or yellow (Some(false)) photoreceptors.
    pub pale: Option<bool>,
    /// Neighbouring columns (indices).
    pub neighbours: Vec<usize>,
    pub anchor_id: u64,
}

#[derive(Clone)]
struct Omm {
    dir: V3,
    pale: bool,
    pale_from: &'static str,
    origin: &'static str,
    column: Option<usize>,
    anchor_id: Option<u64>,
    hex: Option<[f64; 2]>,
}

/// The map coordinate per column and its kind.
fn coords(cols: &[ColumnIn]) -> Result<(Vec<Option<[f64; 2]>>, &'static str)> {
    let with_hex = cols.iter().filter(|c| c.hex.is_some()).count();
    if with_hex * 2 < cols.len() {
        return Ok((cols.iter().map(|c| c.sheet).collect(), "sheet"));
    }
    let (mut ps, mut h0, mut h1) = (Vec::new(), Vec::new(), Vec::new());
    for c in cols {
        if let (Some(h), Some(s)) = (c.hex, c.sheet) {
            ps.push(s);
            h0.push(h[0]);
            h1.push(h[1]);
        }
    }
    let a0 = poly_fit(&ps, &h0, 1).context("sheet -> hex fit")?;
    let a1 = poly_fit(&ps, &h1, 1).context("sheet -> hex fit")?;
    let out = cols
        .iter()
        .map(|c| {
            c.hex.or_else(|| {
                c.sheet.map(|s| {
                    let t = terms(s, 1);
                    [
                        a0.iter().zip(&t).map(|(a, b)| a * b).sum(),
                        a1.iter().zip(&t).map(|(a, b)| a * b).sum(),
                    ]
                })
            })
        })
        .collect();
    Ok((out, "hex"))
}

fn quant(v: &mut [f64]) -> Value {
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| -> Option<f64> {
        (!v.is_empty()).then(|| v[((v.len() - 1) as f64 * f).round() as usize].to_degrees())
    };
    json!({"p05": q(0.05), "median": q(0.5), "p95": q(0.95), "max": q(1.0), "n": v.len()})
}

fn extent(v: &[V3]) -> Value {
    let ae: Vec<(f64, f64)> = v.iter().map(az_el).collect();
    let lo = |g: fn(&(f64, f64)) -> f64| ae.iter().map(g).fold(f64::MAX, f64::min).to_degrees();
    let hi = |g: fn(&(f64, f64)) -> f64| ae.iter().map(g).fold(f64::MIN, f64::max).to_degrees();
    json!({"az_deg": [lo(|x| x.0), hi(|x| x.0)], "el_deg": [lo(|x| x.1), hi(|x| x.1)]})
}

fn neighbour_angles(omm: &[Omm], cols: &[ColumnIn], col_omm: &[Option<usize>]) -> Vec<f64> {
    let mut v = Vec::new();
    for (j, c) in cols.iter().enumerate() {
        let Some(a) = col_omm[j] else { continue };
        for &k in &c.neighbours {
            if k > j
                && let Some(b) = col_omm.get(k).copied().flatten()
            {
                v.push(angle(&omm[a].dir, &omm[b].dir));
            }
        }
    }
    v
}

/// Hex spacing from the eye's outline: the convex hull of the axes in an
/// azimuthal-equidistant projection about the mean axis gives the eye's
/// solid angle (plus half a row along the rim), and N ommatidia on a
/// hexagonal lattice of spacing a cover N sqrt(3) a^2 / 2. Axes whose
/// nearest neighbour is over 3 times the median nearest-neighbour angle are
/// left out of the hull. Clumps from noisy positions do not bias it, unlike
/// local densities.
fn outline_spacing(pts: &[V3]) -> (f64, f64, usize) {
    let n = pts.len() as f64;
    let nn: Vec<f64> = pts
        .iter()
        .enumerate()
        .map(|(i, a)| {
            pts.iter()
                .enumerate()
                .filter(|(k, _)| *k != i)
                .map(|(_, b)| angle(a, b))
                .fold(f64::INFINITY, f64::min)
        })
        .collect();
    let mut s = nn.clone();
    s.sort_by(|a, b| a.total_cmp(b));
    let lim = 3.0 * s[s.len() / 2];
    let c = norm(
        pts.iter()
            .fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]),
    );
    let e1 = norm([c[1], -c[0], 0.0]);
    let e2 = [
        c[1] * e1[2] - c[2] * e1[1],
        c[2] * e1[0] - c[0] * e1[2],
        c[0] * e1[1] - c[1] * e1[0],
    ];
    let mut xy: Vec<(f64, f64)> = pts
        .iter()
        .zip(&nn)
        .filter(|(_, d)| **d <= lim)
        .map(|(p, _)| {
            let th = angle(p, &c);
            let (x, y) = (dot(p, &e1), dot(p, &e2));
            let r = x.hypot(y).max(1e-12);
            (th * x / r, th * y / r)
        })
        .collect();
    let trimmed = pts.len() - xy.len();
    xy.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut hull: Vec<(f64, f64)> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let it: Box<dyn Iterator<Item = &(f64, f64)>> = if pass == 0 {
            Box::new(xy.iter())
        } else {
            Box::new(xy.iter().rev())
        };
        for &p in it {
            while hull.len() >= start + 2
                && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    let k = hull.len();
    let (mut area, mut perim) = (0.0, 0.0);
    for i in 0..k {
        let (a, b) = (hull[i], hull[(i + 1) % k]);
        area += a.0 * b.1 - b.0 * a.1;
        perim += (b.0 - a.0).hypot(b.1 - a.1);
    }
    area = area.abs() / 2.0;
    let mut l0 = (2.0 * area / (3f64.sqrt() * n)).sqrt();
    for _ in 0..4 {
        l0 = (2.0 * (area + perim * 3f64.sqrt() / 4.0 * l0) / (3f64.sqrt() * n)).sqrt();
    }
    (l0, area, trimmed)
}

fn nearest(dirs: &[V3]) -> Vec<f64> {
    (0..dirs.len())
        .map(|i| {
            (0..dirs.len())
                .filter(|&k| k != i)
                .map(|k| angle(&dirs[i], &dirs[k]))
                .fold(f64::INFINITY, f64::min)
        })
        .collect()
}

fn generic(eye: &[GenericOmm], seed: &'static str) -> Vec<Omm> {
    eye.iter()
        .map(|o| Omm {
            dir: from_az_el(o.az, o.el),
            pale: o.pale,
            pale_from: seed,
            origin: seed,
            column: None,
            anchor_id: None,
            hex: None,
        })
        .collect()
}

/// One eye of an individual: (ommatidia, the column each ommatidium's
/// column index maps to, summary).
fn build_side(
    base: &[GenericOmm],
    seed: &'static str,
    cols: &[ColumnIn],
    individual: &str,
    side: &str,
) -> Result<(Vec<Omm>, Vec<Option<usize>>, Value)> {
    let gen_dir: Vec<V3> = base.iter().map(|o| from_az_el(o.az, o.el)).collect();
    let mut omm = generic(base, seed);
    let typed: Vec<bool> = cols.iter().filter_map(|c| c.pale).collect();
    let frac = if typed.is_empty() {
        base.iter().filter(|o| o.pale).count() as f64 / base.len() as f64
    } else {
        typed.iter().filter(|p| **p).count() as f64 / typed.len() as f64
    };
    let (coord, coord_kind) = coords(cols)?;
    // ids: matched columns keep the generic id; unmatched cartridges count up
    let mut col_omm: Vec<Option<usize>> = vec![None; cols.len()];
    for (j, c) in cols.iter().enumerate() {
        if let Some(o) = c.generic_omm {
            if o >= base.len() {
                bail!("column {j}: ommatidium {o} not in the generic eye");
            }
            col_omm[j] = Some(o);
            let b = &mut omm[o];
            b.column = Some(j);
            b.anchor_id = Some(c.anchor_id);
            b.hex = c.hex;
            if let Some(p) = c.pale {
                b.pale = p;
                b.pale_from = "connectome";
            }
        }
    }
    let match_angles = neighbour_angles(&omm, cols, &col_omm);
    let mut no_coord = 0usize;
    for (j, c) in cols.iter().enumerate() {
        if c.generic_omm.is_some() || !c.cartridge {
            continue;
        }
        if coord[j].is_none() {
            no_coord += 1;
            continue;
        }
        let r = splitmix(hash_str(individual) ^ hash_str(side).rotate_left(17) ^ j as u64) as f64
            / u64::MAX as f64;
        let (pale, pale_from) = match c.pale {
            Some(p) => (p, "connectome"),
            None => (r < frac, "drawn"),
        };
        col_omm[j] = Some(omm.len());
        omm.push(Omm {
            dir: [1.0, 0.0, 0.0],
            pale,
            pale_from,
            origin: "column",
            column: Some(j),
            anchor_id: Some(c.anchor_id),
            hex: c.hex,
        });
    }
    // the global map, fitted to the matched columns' generic axes
    let pts: Vec<[f64; 2]> = coord.iter().flatten().copied().collect();
    if pts.len() < 20 {
        bail!("{side} eye: {} columns with a coordinate", pts.len());
    }
    let mean = |k: usize| pts.iter().map(|p| p[k]).sum::<f64>() / pts.len() as f64;
    let centre = [mean(0), mean(1)];
    let sd = |k: usize| {
        (pts.iter().map(|p| (p[k] - centre[k]).powi(2)).sum::<f64>() / pts.len() as f64)
            .sqrt()
            .max(1e-9)
    };
    let scale = [sd(0), sd(1)];
    let mut pairs: Vec<([f64; 2], V3)> = cols
        .iter()
        .enumerate()
        .filter_map(|(j, c)| Some((coord[j]?, gen_dir[c.generic_omm?])))
        .collect();
    let n_pairs = pairs.len();
    let first = DirMap::fit(&pairs, centre, scale).context("map fit")?;
    let res: Vec<f64> = pairs
        .iter()
        .map(|(p, d)| angle(&first.eval(*p), d))
        .collect();
    let mut sorted = res.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let cut = 3.0 * sorted[sorted.len() / 2];
    let mut k = 0;
    pairs.retain(|_| {
        k += 1;
        res[k - 1] <= cut
    });
    let map = DirMap::fit(&pairs, centre, scale).context("map refit")?;
    let mut res: Vec<f64> = cols
        .iter()
        .enumerate()
        .filter_map(|(j, c)| Some(angle(&map.eval(coord[j]?), &gen_dir[c.generic_omm?])))
        .collect();
    // initial axes from the map; movable = every ommatidium with a coordinate
    let mut target: Vec<Option<V3>> = vec![None; omm.len()];
    for j in 0..cols.len() {
        if let (Some(o), Some(p)) = (col_omm[j], coord[j]) {
            let d = map.eval(p);
            omm[o].dir = d;
            target[o] = Some(d);
        }
    }
    let map_angles = neighbour_angles(&omm, cols, &col_omm);
    let on_map: Vec<V3> = (0..omm.len())
        .filter(|&o| target[o].is_some())
        .map(|o| omm[o].dir)
        .collect();
    let (l0, hull_sr, trimmed) = outline_spacing(&on_map);
    // A column whose mapped axis lies over REGRAFT_CUT spacings from every
    // one of its neighbours takes the mean of their axes instead.
    let mut regrafted = 0usize;
    let snapshot: Vec<V3> = omm.iter().map(|o| o.dir).collect();
    for (j, c) in cols.iter().enumerate() {
        let Some(o) = col_omm[j].filter(|o| target[*o].is_some()) else {
            continue;
        };
        let nb: Vec<V3> = c
            .neighbours
            .iter()
            .filter_map(|&k| col_omm.get(k).copied().flatten())
            .filter(|&b| b != o && target[b].is_some())
            .map(|b| snapshot[b])
            .collect();
        if nb.len() >= 2
            && nb
                .iter()
                .all(|v| angle(&snapshot[o], v) >= REGRAFT_CUT * l0)
        {
            let m = norm(
                nb.iter()
                    .fold([0.0; 3], |a, v| [a[0] + v[0], a[1] + v[1], a[2] + v[2]]),
            );
            omm[o].dir = m;
            target[o] = Some(m);
            regrafted += 1;
        }
    }
    let nbrs: Vec<Vec<usize>> = (0..omm.len())
        .map(|o| match omm[o].column {
            Some(j) if target[o].is_some() => cols[j]
                .neighbours
                .iter()
                .filter_map(|&k| col_omm.get(k).copied().flatten())
                .filter(|&b| b != o && target[b].is_some())
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    for _ in 0..SMOOTH_ITERS {
        let cur: Vec<V3> = omm.iter().map(|o| o.dir).collect();
        for (i, nb) in nbrs.iter().enumerate() {
            if target[i].is_some() && !nb.is_empty() {
                let mut m = cur[i];
                for &b in nb {
                    for k in 0..3 {
                        m[k] += cur[b][k];
                    }
                }
                omm[i].dir = norm(m);
            }
        }
    }
    for (o, t) in omm.iter().zip(target.iter_mut()) {
        if t.is_some() {
            *t = Some(o.dir);
        }
    }
    let smoothed_angles = neighbour_angles(&omm, cols, &col_omm);
    let near = (REPEL * l0).cos();
    for _ in 0..RELAX_ITERS {
        let cur: Vec<V3> = omm.iter().map(|o| o.dir).collect();
        for i in 0..omm.len() {
            let Some(goal) = target[i] else { continue };
            let u = cur[i];
            let mut mv = [0.0; 3];
            let mut w: f64 = 0.0;
            let mut push = |t: &V3, s: f64| {
                let c = dot(&u, t);
                let tan = [t[0] - c * u[0], t[1] - c * u[1], t[2] - c * u[2]];
                let tn = dot(&tan, &tan).sqrt();
                if tn > 1e-12 {
                    for k in 0..3 {
                        mv[k] += s * tan[k] / tn;
                    }
                }
            };
            for &b in &nbrs[i] {
                push(&cur[b], angle(&u, &cur[b]) - l0);
                w += 1.0;
            }
            for (b, v) in cur.iter().enumerate() {
                if b != i && dot(&u, v) > near {
                    push(v, angle(&u, v) - REPEL * l0);
                    w += 1.0;
                }
            }
            push(&goal, ANCHOR * angle(&u, &goal) * w.max(1.0));
            let s = 0.5 / w.max(1.0);
            omm[i].dir = norm([u[0] + s * mv[0], u[1] + s * mv[1], u[2] + s * mv[2]]);
        }
    }
    let final_angles = neighbour_angles(&omm, cols, &col_omm);
    let dirs: Vec<V3> = omm.iter().map(|o| o.dir).collect();
    let mut nn = nearest(&dirs);
    let mut moved: Vec<f64> = omm[..base.len()]
        .iter()
        .zip(&gen_dir)
        .filter(|(o, _)| o.column.is_some())
        .map(|(o, b)| angle(&o.dir, b))
        .collect();
    let summary = json!({
        "seed": seed,
        "coordinate": coord_kind,
        "columns": cols.len(),
        "cartridge_columns": cols.iter().filter(|c| c.cartridge).count(),
        "medulla_only_columns": cols.iter().filter(|c| !c.cartridge).count(),
        "medulla_only_columns_matched_by_import": cols.iter().filter(|c| !c.cartridge && c.generic_omm.is_some()).count(),
        "columns_matched_to_generic": cols.iter().filter(|c| c.generic_omm.is_some()).count(),
        "cartridge_columns_new": omm.len() - base.len(),
        "cartridge_columns_without_coordinate": no_coord,
        "generic_ommatidia_without_column": omm[..base.len()].iter().filter(|o| o.column.is_none()).count(),
        "ommatidia": omm.len(),
        "pale": omm.iter().filter(|o| o.pale).count(),
        "pale_from_connectome": omm.iter().filter(|o| o.pale_from == "connectome").count(),
        "pale_drawn": omm.iter().filter(|o| o.pale_from == "drawn").count(),
        "generic_pale_changed_by_connectome": omm[..base.len()].iter().zip(base).filter(|(o, b)| o.pale != b.pale).count(),
        "pale_fraction_for_draws": frac,
        "map_fit": {"pairs": n_pairs, "kept": pairs.len(), "residual_deg": quant(&mut res)},
        "neighbour_angle_deg": {"import_match": quant(&mut match_angles.clone()),
            "map": quant(&mut map_angles.clone()), "smoothed": quant(&mut smoothed_angles.clone()),
            "final": quant(&mut final_angles.clone()),
            "relaxation_rest": l0.to_degrees(), "smoothing_passes": SMOOTH_ITERS,
            "relaxation_iterations": RELAX_ITERS, "eye_outline_sr": hull_sr,
            "outline_outliers_left_out": trimmed,
            "springs": nbrs.iter().map(|v| v.len()).sum::<usize>() / 2,
            "regrafted_to_neighbours": regrafted},
        "nearest_neighbour_deg": quant(&mut nn),
        "matched_moved_from_generic_deg": quant(&mut moved),
        "extent_generic": extent(&gen_dir),
        "extent": extent(&dirs),
    });
    Ok((omm, col_omm, summary))
}

/// The generic eye with the import's matching (fallback for an optic lobe
/// only partly typed in the dataset).
fn keep_generic(
    base: &[GenericOmm],
    cols: &[ColumnIn],
    why: &str,
) -> (Vec<Omm>, Vec<Option<usize>>, Value) {
    let mut omm = generic(base, "generic");
    let mut col_omm = vec![None; cols.len()];
    for (j, c) in cols.iter().enumerate() {
        if let Some(o) = c.generic_omm.filter(|o| *o < omm.len()) {
            col_omm[j] = Some(o);
            omm[o].column = Some(j);
            omm[o].anchor_id = Some(c.anchor_id);
            omm[o].hex = c.hex;
            if let Some(p) = c.pale {
                omm[o].pale = p;
                omm[o].pale_from = "connectome";
            }
        }
    }
    let summary = json!({
        "columns": cols.len(),
        "cartridge_columns": cols.iter().filter(|c| c.cartridge).count(),
        "columns_matched_to_generic": cols.iter().filter(|c| c.generic_omm.is_some()).count(),
        "ommatidia": omm.len(),
        "generic_ommatidia_without_column": omm.iter().filter(|o| o.column.is_none()).count(),
        "pale": omm.iter().filter(|o| o.pale).count(),
        "fallback": why,
    });
    (omm, col_omm, summary)
}

fn omm_json(id: usize, o: &Omm, neighbours: &[usize]) -> Value {
    let (az, el) = az_el(&o.dir);
    let mut m = serde_json::Map::new();
    m.insert("id".into(), json!(id));
    m.insert("az_rad".into(), json!(az));
    m.insert("el_rad".into(), json!(el));
    m.insert("pale".into(), json!(o.pale));
    m.insert("pale_from".into(), json!(o.pale_from));
    m.insert("origin".into(), json!(o.origin));
    m.insert("column".into(), json!(o.column));
    m.insert("anchor_id".into(), json!(o.anchor_id));
    if let Some(h) = o.hex {
        m.insert("hex".into(), json!(h));
    }
    m.insert("neighbours".into(), json!(neighbours));
    m.insert("channels".into(), json!(["R1-6", "R7", "R8"]));
    Value::Object(m)
}

/// One eye of an individual lattice.
pub struct Eye {
    /// `{"side", "summary", "ommatidia"}` (the mounts are added by
    /// [`assemble`]).
    pub json: Value,
    /// The ommatidia as the importer reads them (anchor ids included).
    pub ommatidia: Vec<GenericOmm>,
}

/// Build one eye (0 left, 1 right) from its columns, seeded by `base` (the
/// generic eye, or another eye of the same fly: `seed` names it), whose ids
/// the columns' `generic_omm` refer to. `fallback` keeps `base` with the
/// import's matching (and says why).
pub fn build_eye(
    base: &[GenericOmm],
    seed: &'static str,
    cols: &[ColumnIn],
    individual: &str,
    side: usize,
    fallback: Option<&str>,
) -> Result<Eye> {
    let name = if side == 0 { "left" } else { "right" };
    let (omm, col_omm, summary) = match fallback {
        Some(why) => keep_generic(base, cols, why),
        None => build_side(base, seed, cols, individual, name)?,
    };
    // each ommatidium's neighbours: its column's neighbouring columns'
    // ommatidia
    let nb: Vec<Vec<usize>> = omm
        .iter()
        .map(|o| match o.column {
            Some(j) => {
                let mut v: Vec<usize> = cols[j]
                    .neighbours
                    .iter()
                    .filter_map(|&k| col_omm.get(k).copied().flatten())
                    .collect();
                v.sort_unstable();
                v.dedup();
                v
            }
            None => Vec::new(),
        })
        .collect();
    eprintln!("[lattice] {individual} {name}: {summary}");
    let ommatidia = omm
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let (az, el) = az_el(&o.dir);
            GenericOmm {
                id: i,
                az,
                el,
                pale: o.pale,
                anchor: o.anchor_id,
            }
        })
        .collect();
    Ok(Eye {
        json: json!({"side": name, "summary": summary,
            "ommatidia": omm.iter().enumerate().map(|(i, o)| omm_json(i, o, &nb[i])).collect::<Vec<_>>()}),
        ommatidia,
    })
}

/// The mirror image of an eye (the other eye of a bilaterally symmetric
/// head: +y is left in the head frame, so azimuth changes sign), without
/// column anchors.
pub fn mirror(eye: &[GenericOmm]) -> Vec<GenericOmm> {
    eye.iter()
        .map(|o| GenericOmm {
            az: -o.az,
            anchor: None,
            ..*o
        })
        .collect()
}

/// A lattice file (`aarnn-ommatidia-lattice-v1`) holding `eyes`, for
/// seeding a column plan with another eye than the generic one.
pub fn seed_lattice(generic_eye: &Lattice, eyes: [&[GenericOmm]; 2]) -> Value {
    let side = |s: usize| {
        json!({"side": if s == 0 { "left" } else { "right" },
            "ommatidia": eyes[s].iter().map(|o| json!({"id": o.id, "az_rad": o.az, "el_rad": o.el, "pale": o.pale})).collect::<Vec<_>>()})
    };
    json!({"schema": "aarnn-ommatidia-lattice-v1", "frame": generic_eye.json["frame"],
        "eyes": [side(0), side(1)]})
}

/// The individual's lattice file from both eyes.
pub fn assemble(generic_eye: &Lattice, eyes: [Eye; 2], individual: &str, source: Value) -> Value {
    let base_eyes = generic_eye.json["eyes"].as_array();
    let eyes: Vec<Value> = eyes
        .into_iter()
        .map(|e| {
            let mut j = e.json;
            let mounts = base_eyes
                .and_then(|b| b.iter().find(|g| g["side"] == j["side"]))
                .map(|g| g["mounts"].clone())
                .unwrap_or(Value::Null);
            j["mounts"] = mounts;
            j
        })
        .collect();
    let g = &generic_eye.json;
    json!({
        "schema": "aarnn-ommatidia-lattice-v2",
        "species": g["species"],
        "individual": individual,
        "frame": g["frame"],
        "acceptance_fwhm_rad": g["acceptance_fwhm_rad"],
        "interommatidial_rad": g["interommatidial_rad"],
        "label_pattern": g["label_pattern"],
        "source": source,
        "eyes": eyes,
    })
}
