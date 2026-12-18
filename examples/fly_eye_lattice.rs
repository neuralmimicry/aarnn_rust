// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Per-individual fly eye lattice from a complete connectome import.
//!
//! The base lattice (tools/fly-pair-mujoco/lattice/drosophila_eye_lattice.json, the
//! NeuroMechFly eye: 721 ommatidia per eye) is one generic eye. A complete import's vision
//! report lists every medulla column of each optic lobe with its cells and hex neighbours,
//! and the importer matches up to 721 of them one-to-one to the base ommatidia. Each fly's
//! eye should match its own connectome: one ommatidium per cartridge column, laid out on the
//! eye as the columns lie on the medulla (retinotopy). This tool writes that lattice.
//!
//! Cartridges. A column is a cartridge when it holds R7/R8 photoreceptors or a lamina
//! monopolar cell L1, L2 or L3. R1-R6 are not traced in either dataset. L1-L3 are the R1-6
//! targets in the lamina cartridge, and lamina neurons only develop where photoreceptor
//! axons arrive. Columns with none of these are medulla-only and get no ommatidium (a
//! matched one keeps its base id, so existing channels stay valid; the summary counts them).
//!
//! Ids. A matched column keeps its base ommatidium id, so the import's channel labels stay
//! valid. Each unmatched cartridge column gets a new id, counting up from the base count in
//! column order.
//!
//! Placement:
//! 1. Column coordinate. The dataset's hex coordinate where it has one (the medulla sheet
//!    position mapped into hex space for the few without), otherwise the column's position
//!    on the medulla sheet (sheet_um).
//! 2. A smooth global map from that coordinate to the head-frame axis: a cubic polynomial
//!    per axis component, fitted by least squares to the matched columns' base axes, refitted
//!    without pairs whose residual exceeds three times the median. This keeps the base eye's
//!    field of view, orientation and chiasm inversion, and averages out the local disorder
//!    of the one-to-one match.
//! 3. Spacing. The eye's solid angle from the outline of the mapped axes (convex hull in an
//!    azimuthal-equidistant projection, plus half a row along the rim), shared by N
//!    ommatidia on a hexagonal lattice.
//! 4. Repair. A column mapped over 1.6 spacings from every one of its hex neighbours (a
//!    misplaced sheet position) takes the mean axis of those neighbours.
//! 5. Relaxation on the sphere. Every column's ommatidium is pulled to one spacing from its
//!    hex neighbours (pairs over 1.6 spacings apart on the map are treated as spurious and
//!    left out), pushed off anything closer than 0.9 spacings, and held weakly to the map.
//!
//! Pale/yellow: where a column's photoreceptors are typed pale (R7p/R8p) or yellow
//! (R7y/R8y), its ommatidium takes that type, as in the connectome. Otherwise a matched
//! ommatidium keeps its base flag, and a new one is drawn deterministically at the pale
//! fraction of the typed columns of that eye (the base fraction when none are typed).
//!
//! `--base-eye left|right` keeps that eye as the base lattice with the importer's matching
//! (the fallback), for an optic lobe whose columns are only partly typed in the dataset.
//!
//! usage: fly_eye_lattice --base BASE.json --report REPORT.json --individual NAME
//!        --out OUT.json [--base-eye left|right]
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DEGREE: usize = 3;
const RELAX_ITERS: usize = 300;
const REPEL: f64 = 0.9;
const ANCHOR: f64 = 0.03;
const SPRING_CUT: f64 = 1.6;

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

/// Solve the n x n system a x = b (Gaussian elimination with partial pivoting).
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

/// Least-squares polynomial map from 2D points to values (one coefficient vector).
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

#[derive(Clone)]
struct Omm {
    dir: V3,
    pale: bool,
    pale_from: &'static str,
    origin: &'static str,
    column: Option<usize>,
    anchor_id: Option<Value>,
    hex: Option<Value>,
    base_hex: Option<Value>,
}

struct Column {
    omm: Option<usize>,
    coord: Option<[f64; 2]>,
    cartridge: bool,
    pale: Option<bool>,
    neighbours: Vec<usize>,
    anchor: Value,
    hex: Value,
}

fn columns_of(side: &Value) -> Result<(Vec<Column>, &'static str), String> {
    let cc = side["column_cells"]
        .as_array()
        .ok_or("vision side without column_cells")?;
    let pt = |v: &Value| -> Option<[f64; 2]> {
        let a = v.as_array()?;
        Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?])
    };
    let mut cols: Vec<Column> = cc
        .iter()
        .map(|c| {
            let cells = c["cells"].as_object();
            let has = |t: &str| cells.is_some_and(|m| m.contains_key(t));
            let has_pr =
                cells.is_some_and(|m| m.keys().any(|k| k.starts_with("R7") || k.starts_with("R8")));
            let p = has("R7p") || has("R8p");
            let y = has("R7y") || has("R8y");
            Column {
                omm: c["ommatidium"].as_u64().map(|x| x as usize),
                coord: pt(&c["hex"]),
                cartridge: has_pr || has("L1") || has("L2") || has("L3"),
                pale: match (p, y) {
                    (true, false) => Some(true),
                    (false, true) => Some(false),
                    _ => None,
                },
                neighbours: c["neighbours"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_u64().map(|x| x as usize))
                            .collect()
                    })
                    .unwrap_or_default(),
                anchor: c["anchor_id"].clone(),
                hex: c["hex"].clone(),
            }
        })
        .collect();
    // The dataset's hex where most columns have one (the medulla sheet mapped into hex
    // space by an affine fit fills the rest), otherwise the sheet position.
    let sheet: Vec<Option<[f64; 2]>> = cc.iter().map(|c| pt(&c["sheet_um"])).collect();
    let with_hex = cols.iter().filter(|c| c.coord.is_some()).count();
    if with_hex * 2 < cols.len() {
        for (c, s) in cols.iter_mut().zip(&sheet) {
            c.coord = *s;
        }
        return Ok((cols, "sheet_um"));
    }
    if with_hex < cols.len() {
        let (mut ps, mut h0, mut h1) = (Vec::new(), Vec::new(), Vec::new());
        for (c, s) in cols.iter().zip(&sheet) {
            if let (Some(h), Some(s)) = (c.coord, s) {
                ps.push(*s);
                h0.push(h[0]);
                h1.push(h[1]);
            }
        }
        let a0 = poly_fit(&ps, &h0, 1).ok_or("sheet->hex fit")?;
        let a1 = poly_fit(&ps, &h1, 1).ok_or("sheet->hex fit")?;
        for (c, s) in cols.iter_mut().zip(&sheet) {
            if c.coord.is_none() {
                c.coord = s.map(|s| {
                    let t = terms(s, 1);
                    [
                        a0.iter().zip(&t).map(|(a, b)| a * b).sum(),
                        a1.iter().zip(&t).map(|(a, b)| a * b).sum(),
                    ]
                });
            }
        }
    }
    Ok((cols, "hex"))
}

fn quant(v: &mut [f64]) -> Value {
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| -> f64 {
        if v.is_empty() {
            f64::NAN
        } else {
            v[((v.len() - 1) as f64 * f).round() as usize].to_degrees()
        }
    };
    json!({"p05": q(0.05), "median": q(0.5), "p95": q(0.95), "max": q(1.0), "n": v.len()})
}

fn extent(v: &[Omm]) -> Value {
    let ae: Vec<(f64, f64)> = v.iter().map(|o| az_el(&o.dir)).collect();
    let lo = |g: fn(&(f64, f64)) -> f64| ae.iter().map(g).fold(f64::MAX, f64::min).to_degrees();
    let hi = |g: fn(&(f64, f64)) -> f64| ae.iter().map(g).fold(f64::MIN, f64::max).to_degrees();
    json!({"az_deg": [lo(|x| x.0), hi(|x| x.0)], "el_deg": [lo(|x| x.1), hi(|x| x.1)]})
}

fn neighbour_angles(omm: &[Omm], cols: &[Column], col_omm: &[Option<usize>]) -> Vec<f64> {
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

/// Hex spacing from the eye's outline on the map: the convex hull of the ommatidium axes in
/// an azimuthal-equidistant projection about the mean axis gives the eye's solid angle
/// (plus half a row along the rim), and N ommatidia on a hexagonal lattice of spacing a
/// cover N sqrt(3) a^2 / 2. Axes whose nearest neighbour is over 3 times the median
/// nearest-neighbour angle are left out of the hull. Clumps from noisy sheet positions do
/// not bias it, unlike local densities.
fn outline_spacing(omm: &[Omm], on_map: &[Option<V3>]) -> (f64, f64, usize) {
    let pts: Vec<V3> = omm
        .iter()
        .zip(on_map)
        .filter(|(_, t)| t.is_some())
        .map(|(o, _)| o.dir)
        .collect();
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

/// Hex spacing from the ommatidium density on the map: a hexagonal lattice of spacing a has
/// 2 / (sqrt(3) a^2) points per steradian, counted in a 12 deg cap around the interior
/// ommatidia (the 75th percentile count, so rim caps that leave the eye do not count). Robust
/// to the local jitter of noisy sheet positions, unlike nearest-neighbour angles.
fn density_spacing(omm: &[Omm], on_map: &[Option<V3>]) -> f64 {
    let cap = 12f64.to_radians();
    let pts: Vec<V3> = omm
        .iter()
        .zip(on_map)
        .filter(|(_, t)| t.is_some())
        .map(|(o, _)| o.dir)
        .collect();
    let mut counts: Vec<f64> = pts
        .iter()
        .map(|a| pts.iter().filter(|b| angle(a, b) < cap).count() as f64 - 1.0)
        .collect();
    counts.sort_by(|a, b| a.total_cmp(b));
    let n = counts[(counts.len() * 3) / 4].max(1.0);
    let omega = 2.0 * std::f64::consts::PI * (1.0 - cap.cos());
    (2.0 / 3f64.sqrt() * omega / n).sqrt()
}

fn build_side(
    base: &[Omm],
    cols: &[Column],
    coord_kind: &str,
    individual: &str,
    side: &str,
) -> Result<(Vec<Omm>, Value), String> {
    let mut omm: Vec<Omm> = base.to_vec();
    let typed: Vec<bool> = cols.iter().filter_map(|c| c.pale).collect();
    let frac = if typed.is_empty() {
        base.iter().filter(|o| o.pale).count() as f64 / base.len() as f64
    } else {
        typed.iter().filter(|p| **p).count() as f64 / typed.len() as f64
    };
    // ids: matched columns keep the base id; unmatched cartridges count up
    let mut col_omm: Vec<Option<usize>> = vec![None; cols.len()];
    for (j, c) in cols.iter().enumerate() {
        if let Some(o) = c.omm {
            if o >= base.len() {
                return Err(format!("column {j}: ommatidium {o} not in base"));
            }
            col_omm[j] = Some(o);
            let b = &mut omm[o];
            b.column = Some(j);
            b.anchor_id = Some(c.anchor.clone());
            b.hex = (!c.hex.is_null()).then(|| c.hex.clone());
            if let Some(p) = c.pale {
                b.pale = p;
                b.pale_from = "connectome";
            }
        }
    }
    let match_angles = neighbour_angles(&omm, cols, &col_omm);
    let mut no_coord = 0usize;
    for (j, c) in cols.iter().enumerate() {
        if c.omm.is_some() || !c.cartridge {
            continue;
        }
        if c.coord.is_none() {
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
            anchor_id: Some(c.anchor.clone()),
            hex: (!c.hex.is_null()).then(|| c.hex.clone()),
            base_hex: None,
        });
    }
    // the global map, fitted to the matched columns' base axes (robust refit)
    let coords: Vec<[f64; 2]> = cols.iter().filter_map(|c| c.coord).collect();
    let mean = |k: usize| coords.iter().map(|p| p[k]).sum::<f64>() / coords.len() as f64;
    let centre = [mean(0), mean(1)];
    let sd = |k: usize| {
        (coords
            .iter()
            .map(|p| (p[k] - centre[k]).powi(2))
            .sum::<f64>()
            / coords.len() as f64)
            .sqrt()
            .max(1e-9)
    };
    let scale = [sd(0), sd(1)];
    let mut pairs: Vec<([f64; 2], V3)> = cols
        .iter()
        .filter_map(|c| Some((c.coord?, base[c.omm?].dir)))
        .collect();
    let n_pairs = pairs.len();
    let first = DirMap::fit(&pairs, centre, scale).ok_or("map fit")?;
    let mut res: Vec<f64> = pairs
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
    let map = DirMap::fit(&pairs, centre, scale).ok_or("map refit")?;
    res = cols
        .iter()
        .filter_map(|c| Some(angle(&map.eval(c.coord?), &base[c.omm?].dir)))
        .collect();
    // initial axes from the map; movable = every ommatidium with a column coordinate
    let mut target: Vec<Option<V3>> = vec![None; omm.len()];
    for (j, c) in cols.iter().enumerate() {
        if let (Some(o), Some(p)) = (col_omm[j], c.coord) {
            let d = map.eval(p);
            omm[o].dir = d;
            target[o] = Some(d);
        }
    }
    let map_angles = neighbour_angles(&omm, cols, &col_omm);
    let density_l0 = density_spacing(&omm, &target);
    let (l0, hull_sr, trimmed) = outline_spacing(&omm, &target);
    // A column whose mapped axis lies over SPRING_CUT spacings from every one of its hex
    // neighbours (a misplaced sheet position) takes the mean of their axes instead.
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
        if nb.len() >= 2 && nb.iter().all(|v| angle(&snapshot[o], v) >= SPRING_CUT * l0) {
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
                .filter(|&b| b != o && angle(&omm[o].dir, &omm[b].dir) < SPRING_CUT * l0)
                .collect(),
            _ => Vec::new(),
        })
        .collect();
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
                if b != i {
                    let a = angle(&u, v);
                    if a < REPEL * l0 {
                        push(v, a - REPEL * l0);
                        w += 1.0;
                    }
                }
            }
            push(&goal, ANCHOR * angle(&u, &goal) * w.max(1.0));
            let s = 0.5 / w.max(1.0);
            omm[i].dir = norm([u[0] + s * mv[0], u[1] + s * mv[1], u[2] + s * mv[2]]);
        }
    }
    let final_angles = neighbour_angles(&omm, cols, &col_omm);
    let mut nn: Vec<f64> = (0..omm.len())
        .map(|i| {
            omm.iter()
                .enumerate()
                .filter(|(k, _)| *k != i)
                .map(|(_, o)| angle(&omm[i].dir, &o.dir))
                .fold(f64::INFINITY, f64::min)
        })
        .collect();
    let mut moved: Vec<f64> = omm[..base.len()]
        .iter()
        .zip(base)
        .filter(|(o, _)| o.column.is_some())
        .map(|(o, b)| angle(&o.dir, &b.dir))
        .collect();
    let summary = json!({
        "coordinate": coord_kind,
        "columns": cols.len(),
        "cartridge_columns": cols.iter().filter(|c| c.cartridge).count(),
        "medulla_only_columns": cols.iter().filter(|c| !c.cartridge).count(),
        "medulla_only_columns_matched_by_import": cols.iter().filter(|c| !c.cartridge && c.omm.is_some()).count(),
        "columns_matched_to_base": cols.iter().filter(|c| c.omm.is_some()).count(),
        "cartridge_columns_new": omm.len() - base.len(),
        "cartridge_columns_without_coordinate": no_coord,
        "base_ommatidia_without_column": omm[..base.len()].iter().filter(|o| o.column.is_none()).count(),
        "ommatidia": omm.len(),
        "pale": omm.iter().filter(|o| o.pale).count(),
        "pale_from_connectome": omm.iter().filter(|o| o.pale_from == "connectome").count(),
        "pale_drawn": omm.iter().filter(|o| o.pale_from == "drawn").count(),
        "base_pale_changed_by_connectome": omm[..base.len()].iter().zip(base).filter(|(o, b)| o.pale != b.pale).count(),
        "pale_fraction_for_draws": frac,
        "map_fit": {"pairs": n_pairs, "kept": pairs.len(), "residual_deg": quant(&mut res)},
        "neighbour_angle_deg": {"import_match": quant(&mut match_angles.clone()),
            "map": quant(&mut map_angles.clone()), "final": quant(&mut final_angles.clone()),
            "relaxation_rest": l0.to_degrees(), "eye_outline_sr": hull_sr,
            "outline_outliers_left_out": trimmed, "density_spacing": density_l0.to_degrees(),
            "springs": nbrs.iter().map(|v| v.len()).sum::<usize>() / 2,
            "regrafted_to_neighbours": regrafted},
        "nearest_neighbour_deg": quant(&mut nn),
        "matched_moved_from_base_deg": quant(&mut moved),
        "extent_base": extent(base),
        "extent": extent(&omm),
    });
    Ok((omm, summary))
}

fn keep_base(base: &[Omm], cols: &[Column]) -> (Vec<Omm>, Value) {
    let mut omm: Vec<Omm> = base.to_vec();
    for (j, c) in cols.iter().enumerate() {
        if let Some(o) = c.omm.filter(|o| *o < omm.len()) {
            omm[o].column = Some(j);
            omm[o].anchor_id = Some(c.anchor.clone());
            if let Some(p) = c.pale {
                omm[o].pale = p;
                omm[o].pale_from = "connectome";
            }
        }
    }
    let summary = json!({
        "columns": cols.len(),
        "cartridge_columns": cols.iter().filter(|c| c.cartridge).count(),
        "columns_matched_to_base": cols.iter().filter(|c| c.omm.is_some()).count(),
        "ommatidia": omm.len(),
        "base_ommatidia_without_column": omm.iter().filter(|o| o.column.is_none()).count(),
        "pale": omm.iter().filter(|o| o.pale).count(),
        "note": "fallback: the base lattice with the import's matching; this optic lobe is only partly typed in the dataset",
    });
    (omm, summary)
}

fn base_side(eye: &Value) -> Result<Vec<Omm>, String> {
    let list = eye["ommatidia"]
        .as_array()
        .ok_or("base eye without ommatidia")?;
    let mut v = Vec::with_capacity(list.len());
    for (i, o) in list.iter().enumerate() {
        if o["id"].as_u64() != Some(i as u64) {
            return Err(format!("base ommatidium {i}: ids must run 0..n"));
        }
        v.push(Omm {
            dir: from_az_el(
                o["az_rad"].as_f64().ok_or("az_rad")?,
                o["el_rad"].as_f64().ok_or("el_rad")?,
            ),
            pale: o["pale"].as_bool().unwrap_or(false),
            pale_from: "base",
            origin: "base",
            column: None,
            anchor_id: None,
            hex: None,
            base_hex: Some(o["hex"].clone()).filter(|h| !h.is_null()),
        });
    }
    Ok(v)
}

fn omm_json(id: usize, o: &Omm) -> Value {
    let (az, el) = az_el(&o.dir);
    let mut m = serde_json::Map::new();
    m.insert("id".into(), json!(id));
    m.insert("az_rad".into(), json!(az));
    m.insert("el_rad".into(), json!(el));
    m.insert("pale".into(), json!(o.pale));
    m.insert("pale_from".into(), json!(o.pale_from));
    m.insert("origin".into(), json!(o.origin));
    m.insert("column".into(), json!(o.column));
    m.insert(
        "anchor_id".into(),
        o.anchor_id.clone().unwrap_or(Value::Null),
    );
    if let Some(h) = &o.hex {
        m.insert("hex".into(), h.clone());
    }
    if let Some(h) = &o.base_hex {
        m.insert("base_hex".into(), h.clone());
    }
    m.insert("channels".into(), json!(["R1-6", "R7", "R8"]));
    Value::Object(m)
}

fn run() -> Result<(), String> {
    let mut a: BTreeMap<String, String> = BTreeMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().ok_or(format!("{k} needs a value"))?;
        a.insert(k.trim_start_matches("--").to_string(), v);
    }
    let get = |k: &str| a.get(k).cloned().ok_or(format!("missing --{k}"));
    let (base_p, report_p, individual, out_p) = (
        get("base")?,
        get("report")?,
        get("individual")?,
        get("out")?,
    );
    let base_eye = a.get("base-eye").cloned();
    if base_eye
        .as_deref()
        .is_some_and(|s| s != "left" && s != "right")
    {
        return Err("--base-eye: left or right".into());
    }
    let read = |p: &str| -> Result<Value, String> {
        serde_json::from_str(&std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?)
            .map_err(|e| format!("{p}: {e}"))
    };
    let base = read(&base_p)?;
    let report = read(&report_p)?;
    let sides = report["vision"]["sides"]
        .as_array()
        .ok_or("report without vision.sides")?;
    let base_eyes = base["eyes"].as_array().ok_or("base without eyes")?;
    let mut eyes = Vec::new();
    for side in ["left", "right"] {
        let eye = base_eyes
            .iter()
            .find(|e| e["side"] == side)
            .ok_or(format!("base has no {side} eye"))?;
        let rep = sides
            .iter()
            .find(|s| s["side"] == side)
            .ok_or(format!("report has no {side} side"))?;
        let b = base_side(eye)?;
        let (cols, kind) = columns_of(rep)?;
        let (omm, summary) = if base_eye.as_deref() == Some(side) {
            keep_base(&b, &cols)
        } else {
            build_side(&b, &cols, kind, &individual, side)?
        };
        eprintln!("[lattice] {individual} {side}: {summary}");
        eyes.push(
            json!({"side": side, "mounts": eye["mounts"], "summary": summary,
            "ommatidia": omm.iter().enumerate().map(|(i, o)| omm_json(i, o)).collect::<Vec<_>>()}),
        );
    }
    let out = json!({
        "schema": "aarnn-ommatidia-lattice-v2",
        "species": base["species"],
        "individual": individual,
        "frame": base["frame"],
        "acceptance_fwhm_rad": base["acceptance_fwhm_rad"],
        "interommatidial_rad": base["interommatidial_rad"],
        "label_pattern": base["label_pattern"],
        "source": {
            "base": base_p, "base_source": base["source"], "report": report_p,
            "report_method": report["vision"]["method"], "base_eye": base_eye,
            "method": "one ommatidium per cartridge column (R7/R8 or L1/L2/L3 present); matched \
    columns keep their base ids, new ones count up in column order; axes from a cubic map of the \
    column's hex (or sheet) coordinate fitted to the matched base axes, spacing from the eye's \
    outline, misplaced columns regrafted to their hex neighbours, then relaxed on the sphere to one \
    spacing from the hex neighbours (examples/fly_eye_lattice.rs)",
        },
        "eyes": eyes,
    });
    std::fs::write(
        &out_p,
        serde_json::to_string(&out).map_err(|e| e.to_string())? + "\n",
    )
    .map_err(|e| format!("{out_p}: {e}"))?;
    eprintln!("[lattice] wrote {out_p}");
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("fly_eye_lattice: {e}");
        std::process::exit(2);
    }
}
