// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Triangle meshes: binary STL input, Wavefront OBJ output, mass properties,
//! PCA capsule fitting, ray casting, vertex-clustering decimation and primitives.
//! Units are millimetres unless stated otherwise.

use crate::math::*;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub v: Vec<V3>,
    pub f: Vec<[u32; 3]>,
    /// Texture coordinates, empty or one per vertex.
    pub uv: Vec<[f64; 2]>,
}

/// Capsule along `axis` through `center`; `height` is the distance between the cap centres.
#[derive(Clone, Copy, Debug)]
pub struct Capsule {
    pub center: V3,
    pub axis: V3,
    pub radius: f64,
    pub height: f64,
}

/// Mass properties at unit density: volume, centroid, inertia tensor about the centroid.
#[derive(Clone, Copy, Debug)]
pub struct MassProps {
    pub vol: f64,
    pub com: V3,
    pub inertia: M3,
}

/// Reads a binary STL (metres) and returns a welded mesh in millimetres.
pub fn read_stl(path: &Path) -> io::Result<Mesh> {
    let b = fs::read(path)?;
    if b.len() < 84 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short STL"));
    }
    let n = u32::from_le_bytes([b[80], b[81], b[82], b[83]]) as usize;
    if b.len() < 84 + 50 * n {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: not a binary STL", path.display()),
        ));
    }
    let mut map: HashMap<[u32; 3], u32> = HashMap::new();
    let mut m = Mesh::default();
    for t in 0..n {
        let base = 84 + 50 * t + 12;
        let mut tri = [0u32; 3];
        for (k, slot) in tri.iter_mut().enumerate() {
            let o = base + 12 * k;
            let bits = [
                u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]),
                u32::from_le_bytes([b[o + 4], b[o + 5], b[o + 6], b[o + 7]]),
                u32::from_le_bytes([b[o + 8], b[o + 9], b[o + 10], b[o + 11]]),
            ];
            let next = m.v.len() as u32;
            let id = *map.entry(bits).or_insert_with(|| {
                let p = bits.map(|x| f32::from_bits(x) as f64 * 1000.0);
                m.v.push(p);
                next
            });
            *slot = id;
        }
        if tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2] {
            m.f.push(tri);
        }
    }
    Ok(m)
}

impl Mesh {
    pub fn transformed(&self, p: &Pose) -> Mesh {
        Mesh {
            v: self.v.iter().map(|&x| p.apply(x)).collect(),
            f: self.f.clone(),
            uv: self.uv.clone(),
        }
    }

    /// Mirror across the sagittal (x-z) plane; triangle winding is flipped to keep normals outward.
    pub fn mirrored_y(&self) -> Mesh {
        Mesh {
            v: self.v.iter().map(|&[x, y, z]| [x, -y, z]).collect(),
            f: self.f.iter().map(|&[a, b, c]| [a, c, b]).collect(),
            uv: self.uv.clone(),
        }
    }

    pub fn append(&mut self, o: &Mesh) {
        let off = self.v.len() as u32;
        let had_uv = !self.uv.is_empty() || self.v.is_empty();
        if !o.uv.is_empty() && had_uv {
            if self.uv.len() < self.v.len() {
                self.uv.resize(self.v.len(), [0.0, 0.0]);
            }
            self.uv.extend_from_slice(&o.uv);
        } else if !self.uv.is_empty() {
            self.uv.resize(self.v.len() + o.v.len(), [0.0, 0.0]);
        }
        self.v.extend_from_slice(&o.v);
        self.f
            .extend(o.f.iter().map(|&[a, b, c]| [a + off, b + off, c + off]));
    }

    pub fn bbox(&self) -> (V3, V3) {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in &self.v {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        (lo, hi)
    }

    /// Volume integrals over the closed surface (tetrahedra from the origin).
    pub fn mass_props(&self) -> MassProps {
        let mut vol = 0.0;
        let mut c = [0.0; 3];
        let mut cov = [[0.0; 3]; 3];
        for &[i, j, k] in &self.f {
            let (a, b, d) = (self.v[i as usize], self.v[j as usize], self.v[k as usize]);
            let det = dot(a, cross(b, d));
            vol += det / 6.0;
            let s = add(add(a, b), d);
            c = add(c, scale(s, det / 24.0));
            for r in 0..3 {
                for q in 0..3 {
                    cov[r][q] +=
                        det / 120.0 * (a[r] * a[q] + b[r] * b[q] + d[r] * d[q] + s[r] * s[q]);
                }
            }
        }
        if vol.abs() < 1e-18 {
            // degenerate or open: fall back to a box of the bounding volume
            let (lo, hi) = self.bbox();
            let e = sub(hi, lo);
            let v = (e[0] * e[1] * e[2]).max(1e-12);
            let com = scale(add(lo, hi), 0.5);
            let i = [
                [v * (e[1] * e[1] + e[2] * e[2]) / 12.0, 0.0, 0.0],
                [0.0, v * (e[0] * e[0] + e[2] * e[2]) / 12.0, 0.0],
                [0.0, 0.0, v * (e[0] * e[0] + e[1] * e[1]) / 12.0],
            ];
            return MassProps {
                vol: v,
                com,
                inertia: i,
            };
        }
        let com = scale(c, 1.0 / vol);
        let mut cc = cov;
        for r in 0..3 {
            for q in 0..3 {
                cc[r][q] -= vol * com[r] * com[q];
            }
        }
        let tr = cc[0][0] + cc[1][1] + cc[2][2];
        let mut inertia = [[0.0; 3]; 3];
        for r in 0..3 {
            for q in 0..3 {
                inertia[r][q] = if r == q { tr - cc[r][q] } else { -cc[r][q] };
            }
        }
        if vol < 0.0 {
            inertia = mscale(&inertia, -1.0);
        }
        MassProps {
            vol: vol.abs(),
            com,
            inertia,
        }
    }

    pub fn vertex_normals(&self) -> Vec<V3> {
        let mut n = vec![[0.0; 3]; self.v.len()];
        for &[i, j, k] in &self.f {
            let (a, b, c) = (self.v[i as usize], self.v[j as usize], self.v[k as usize]);
            let fnrm = cross(sub(b, a), sub(c, a));
            for id in [i, j, k] {
                n[id as usize] = add(n[id as usize], fnrm);
            }
        }
        n.into_iter().map(normalize).collect()
    }

    /// Writes a Wavefront OBJ (shared v/vt/vn indices) with a comment header.
    pub fn write_obj(&self, path: &Path, header: &str) -> io::Result<()> {
        let mut s = String::with_capacity(self.v.len() * 80 + self.f.len() * 40);
        for line in header.lines() {
            s.push_str("# ");
            s.push_str(line);
            s.push('\n');
        }
        let nrm = self.vertex_normals();
        for p in &self.v {
            s.push_str(&format!("v {:.4} {:.4} {:.4}\n", p[0], p[1], p[2]));
        }
        let has_uv = self.uv.len() == self.v.len() && !self.uv.is_empty();
        if has_uv {
            for t in &self.uv {
                s.push_str(&format!("vt {:.4} {:.4}\n", t[0], t[1]));
            }
        }
        for n in &nrm {
            s.push_str(&format!("vn {:.3} {:.3} {:.3}\n", n[0], n[1], n[2]));
        }
        for &[a, b, c] in &self.f {
            let (a, b, c) = (a + 1, b + 1, c + 1);
            if has_uv {
                s.push_str(&format!("f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}\n"));
            } else {
                s.push_str(&format!("f {a}//{a} {b}//{b} {c}//{c}\n"));
            }
        }
        let mut f = fs::File::create(path)?;
        f.write_all(s.as_bytes())
    }

    /// Mean point, principal axes (columns, by descending variance) and variances.
    pub fn pca(&self) -> (V3, M3, [f64; 3]) {
        let n = self.v.len().max(1) as f64;
        let mut mean = [0.0; 3];
        for p in &self.v {
            mean = add(mean, *p);
        }
        mean = scale(mean, 1.0 / n);
        let mut c = [[0.0; 3]; 3];
        for p in &self.v {
            let d = sub(*p, mean);
            for r in 0..3 {
                for q in 0..3 {
                    c[r][q] += d[r] * d[q] / n;
                }
            }
        }
        let (vals, vecs) = eig_sym(&c);
        (mean, vecs, vals)
    }

    /// Capsule along the principal axis; radius is the `pct` percentile of radial distances.
    pub fn fit_capsule(&self, pct: f64) -> Capsule {
        let (mean, axes, _) = self.pca();
        let ax = col(&axes, 0);
        let mut tmin = f64::INFINITY;
        let mut tmax = f64::NEG_INFINITY;
        let mut radial: Vec<f64> = Vec::with_capacity(self.v.len());
        for p in &self.v {
            let d = sub(*p, mean);
            let t = dot(d, ax);
            tmin = tmin.min(t);
            tmax = tmax.max(t);
            radial.push(norm(sub(d, scale(ax, t))));
        }
        radial.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let r = radial[((radial.len() as f64 - 1.0) * pct).round() as usize].max(1e-4);
        let len = tmax - tmin;
        let r = r.min(len * 0.5);
        Capsule {
            center: add(mean, scale(ax, 0.5 * (tmin + tmax))),
            axis: ax,
            radius: r,
            height: (len - 2.0 * r).max(0.0),
        }
    }

    /// Highest intersection of the vertical line (x, y) with the mesh; point and face normal.
    pub fn ray_down(&self, x: f64, y: f64) -> Option<(V3, V3)> {
        let mut best: Option<(V3, V3)> = None;
        for &[i, j, k] in &self.f {
            let (a, b, c) = (self.v[i as usize], self.v[j as usize], self.v[k as usize]);
            // barycentric test in the xy projection
            let d = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
            if d.abs() < 1e-18 {
                continue;
            }
            let l1 = ((b[1] - c[1]) * (x - c[0]) + (c[0] - b[0]) * (y - c[1])) / d;
            let l2 = ((c[1] - a[1]) * (x - c[0]) + (a[0] - c[0]) * (y - c[1])) / d;
            let l3 = 1.0 - l1 - l2;
            if l1 < 0.0 || l2 < 0.0 || l3 < 0.0 {
                continue;
            }
            let z = l1 * a[2] + l2 * b[2] + l3 * c[2];
            if best.is_none_or(|(p, _)| z > p[2]) {
                let mut n = normalize(cross(sub(b, a), sub(c, a)));
                if n[2] < 0.0 {
                    n = scale(n, -1.0);
                }
                best = Some(([x, y, z], n));
            }
        }
        best
    }

    /// Vertex-clustering decimation on a grid of `cell` mm (for the tiny tarsal and antennal meshes).
    pub fn decimated(&self, cell: f64) -> Mesh {
        let mut cells: HashMap<[i64; 3], (V3, usize, u32)> = HashMap::new();
        let mut map = vec![0u32; self.v.len()];
        let mut out = Mesh::default();
        for (i, p) in self.v.iter().enumerate() {
            let key = [
                (p[0] / cell).floor() as i64,
                (p[1] / cell).floor() as i64,
                (p[2] / cell).floor() as i64,
            ];
            let next = cells.len() as u32;
            let e = cells.entry(key).or_insert(([0.0; 3], 0, next));
            e.0 = add(e.0, *p);
            e.1 += 1;
            map[i] = e.2;
        }
        out.v = vec![[0.0; 3]; cells.len()];
        for (_, (sum, n, id)) in cells {
            out.v[id as usize] = scale(sum, 1.0 / n as f64);
        }
        let mut seen = std::collections::HashSet::new();
        for &[a, b, c] in &self.f {
            let t = [map[a as usize], map[b as usize], map[c as usize]];
            if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
                continue;
            }
            let mut k = t;
            k.sort();
            if seen.insert(k) {
                out.f.push(t);
            }
        }
        out
    }

    /// Planar UV: project on the (eu, ev) axes, normalised to the mesh extent.
    pub fn set_uv_planar(&mut self, eu: V3, ev: V3) {
        let us: Vec<f64> = self.v.iter().map(|&p| dot(p, eu)).collect();
        let vs: Vec<f64> = self.v.iter().map(|&p| dot(p, ev)).collect();
        let (u0, u1) = minmax(&us);
        let (v0, v1) = minmax(&vs);
        self.uv = us
            .iter()
            .zip(vs.iter())
            .map(|(u, v)| {
                [
                    (u - u0) / (u1 - u0).max(1e-12),
                    (v - v0) / (v1 - v0).max(1e-12),
                ]
            })
            .collect();
    }

    /// Cylindrical UV about `axis` through `origin`: u along the axis (0 at the low end),
    /// v = angle from `zero_dir` / 2pi (seam where v wraps).
    pub fn set_uv_cylindrical(&mut self, origin: V3, axis: V3, zero_dir: V3) {
        let ax = normalize(axis);
        let e1 = normalize(sub(zero_dir, scale(ax, dot(zero_dir, ax))));
        let e2 = cross(ax, e1);
        let ts: Vec<f64> = self.v.iter().map(|&p| dot(sub(p, origin), ax)).collect();
        let (t0, t1) = minmax(&ts);
        self.uv = self
            .v
            .iter()
            .zip(ts.iter())
            .map(|(&p, &t)| {
                let d = sub(p, origin);
                let a = dot(d, e2).atan2(dot(d, e1));
                let v = (a / std::f64::consts::TAU).rem_euclid(1.0);
                [(t - t0) / (t1 - t0).max(1e-12), v]
            })
            .collect();
    }

    /// Total surface area (mm^2).
    pub fn area(&self) -> f64 {
        self.f
            .iter()
            .map(|&[a, b, c]| {
                let (a, b, c) = (self.v[a as usize], self.v[b as usize], self.v[c as usize]);
                0.5 * norm(cross(sub(b, a), sub(c, a)))
            })
            .sum()
    }

    /// Rebuilds the visible surface as a closed mesh of about `target_faces` triangles.
    ///
    /// The simplified NeuroMechFly meshes contain zero-volume fins (face pairs folded back
    /// on each other) and slivers; they render as thin flaps and creases. This samples the
    /// solid on a grid (winding number from axis-aligned rays, so fins cancel out), places
    /// one vertex per boundary cell at the mean of the exact ray crossings (surface nets) and
    /// relaxes it with Taubin smoothing, which keeps the volume. Visual use only: mass
    /// properties and colliders are always taken from the source mesh.
    pub fn remeshed(&self, target_faces: usize, smooth_iters: usize) -> Mesh {
        self.remeshed_clipped(target_faces, smooth_iters, None)
    }

    /// `remeshed`, keeping only the part on one side of an axis-aligned plane: `clip` is
    /// (axis, plane coordinate, side), and a sample is kept where side * (x[axis] - plane) is
    /// not negative. The cut is closed by a flat face on the plane (used to split the
    /// labellum into its two lobes, whose medial faces meet at the midline).
    pub fn remeshed_clipped(
        &self,
        target_faces: usize,
        smooth_iters: usize,
        clip: Option<(usize, f64, f64)>,
    ) -> Mesh {
        // surface nets give about 3 A / h^2 triangles for a surface of area A
        let a = self.area();
        let h = (3.0 * a / target_faces.max(64) as f64).sqrt();
        let (lo, hi) = self.bbox();
        let o = [lo[0] - 1.5 * h, lo[1] - 1.5 * h, lo[2] - 1.5 * h];
        let n = [
            ((hi[0] - o[0]) / h).ceil() as usize + 2,
            ((hi[1] - o[1]) / h).ceil() as usize + 2,
            ((hi[2] - o[2]) / h).ceil() as usize + 2,
        ];
        // tiny irrational offsets keep the rays off mesh edges and vertices
        let jit = [h * 1.37e-4, h * 2.71e-4, h * 3.14e-4];
        let coord = |ax: usize, i: usize| o[ax] + i as f64 * h + jit[ax];
        // crossings along the lines parallel to `ax`, indexed by the two other grid indices
        let cast = |ax: usize| -> Vec<Vec<(f64, i32)>> {
            let (u, w) = ((ax + 1) % 3, (ax + 2) % 3);
            let mut lines = vec![Vec::new(); n[u] * n[w]];
            for &[i, j, k] in &self.f {
                let (pa, pb, pc) = (self.v[i as usize], self.v[j as usize], self.v[k as usize]);
                let nrm = cross(sub(pb, pa), sub(pc, pa));
                if nrm[ax].abs() < 1e-30 {
                    continue;
                }
                let sign = if nrm[ax] < 0.0 { 1 } else { -1 };
                let (umin, umax) = (pa[u].min(pb[u]).min(pc[u]), pa[u].max(pb[u]).max(pc[u]));
                let (wmin, wmax) = (pa[w].min(pb[w]).min(pc[w]), pa[w].max(pb[w]).max(pc[w]));
                let iu0 = (((umin - o[u]) / h).floor().max(0.0)) as usize;
                let iu1 = (((umax - o[u]) / h).ceil() as usize).min(n[u] - 1);
                let iw0 = (((wmin - o[w]) / h).floor().max(0.0)) as usize;
                let iw1 = (((wmax - o[w]) / h).ceil() as usize).min(n[w] - 1);
                for iu in iu0..=iu1 {
                    let pu = coord(u, iu);
                    for iw in iw0..=iw1 {
                        let pw = coord(w, iw);
                        // barycentric coordinates in the (u, w) projection
                        let d =
                            (pb[w] - pc[w]) * (pa[u] - pc[u]) + (pc[u] - pb[u]) * (pa[w] - pc[w]);
                        if d.abs() < 1e-30 {
                            continue;
                        }
                        let l1 =
                            ((pb[w] - pc[w]) * (pu - pc[u]) + (pc[u] - pb[u]) * (pw - pc[w])) / d;
                        let l2 =
                            ((pc[w] - pa[w]) * (pu - pc[u]) + (pa[u] - pc[u]) * (pw - pc[w])) / d;
                        let l3 = 1.0 - l1 - l2;
                        if l1 < 0.0 || l2 < 0.0 || l3 < 0.0 {
                            continue;
                        }
                        let t = l1 * pa[ax] + l2 * pb[ax] + l3 * pc[ax];
                        lines[iu * n[w] + iw].push((t, sign));
                    }
                }
            }
            for l in lines.iter_mut() {
                l.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            }
            lines
        };
        let rays = [cast(0), cast(1), cast(2)];
        let idx = |i: usize, j: usize, k: usize| (i * n[1] + j) * n[2] + k;
        // inside/outside from the x rays (winding number > 0)
        let mut inside = vec![false; n[0] * n[1] * n[2]];
        for j in 0..n[1] {
            for k in 0..n[2] {
                let line = &rays[0][j * n[2] + k];
                let (mut wnd, mut c) = (0i32, 0usize);
                for i in 0..n[0] {
                    let x = coord(0, i);
                    while c < line.len() && line[c].0 < x {
                        wnd += line[c].1;
                        c += 1;
                    }
                    let kept =
                        clip.is_none_or(|(ax, v, sd)| sd * (coord(ax, [i, j, k][ax]) - v) >= 0.0);
                    inside[idx(i, j, k)] = wnd > 0 && kept;
                }
            }
        }
        // exact crossing on the grid edge from sample `g` one step along `ax`
        let crossing = |ax: usize, g: [usize; 3]| -> V3 {
            let (u, w) = ((ax + 1) % 3, (ax + 2) % 3);
            let line = &rays[ax][g[u] * n[w] + g[w]];
            let (mut t0, mut t1) = (coord(ax, g[ax]), coord(ax, g[ax] + 1));
            // an edge cut by the clip plane: only crossings on the kept side count, and
            // with none the vertex lies on the plane
            let mut plane = None;
            if let Some((cax, v, sd)) = clip {
                if cax == ax && v > t0 && v < t1 {
                    plane = Some(v);
                    if sd > 0.0 {
                        t0 = v;
                    } else {
                        t1 = v;
                    }
                }
            }
            let hits: Vec<f64> = line
                .iter()
                .filter(|c| c.0 >= t0 && c.0 <= t1)
                .map(|c| c.0)
                .collect();
            let t = if hits.is_empty() {
                plane.unwrap_or(0.5 * (t0 + t1))
            } else {
                hits.iter().sum::<f64>() / hits.len() as f64
            };
            let mut p = [coord(0, g[0]), coord(1, g[1]), coord(2, g[2])];
            p[ax] = t;
            p
        };
        // one vertex per cell whose corners disagree
        let mut cell_v = vec![u32::MAX; n[0] * n[1] * n[2]];
        let mut out = Mesh::default();
        for i in 0..n[0] - 1 {
            for j in 0..n[1] - 1 {
                for k in 0..n[2] - 1 {
                    let mut sum = [0.0; 3];
                    let mut cnt = 0usize;
                    for ax in 0..3 {
                        for e in 0..4 {
                            let mut g = [i, j, k];
                            g[(ax + 1) % 3] += e & 1;
                            g[(ax + 2) % 3] += e >> 1;
                            let mut g2 = g;
                            g2[ax] += 1;
                            if inside[idx(g[0], g[1], g[2])] != inside[idx(g2[0], g2[1], g2[2])] {
                                sum = add(sum, crossing(ax, g));
                                cnt += 1;
                            }
                        }
                    }
                    if cnt > 0 {
                        cell_v[idx(i, j, k)] = out.v.len() as u32;
                        out.v.push(scale(sum, 1.0 / cnt as f64));
                    }
                }
            }
        }
        // one quad per sign-changing grid edge, oriented outward
        for i in 1..n[0] - 1 {
            for j in 1..n[1] - 1 {
                for k in 1..n[2] - 1 {
                    for ax in 0..3 {
                        let mut g2 = [i, j, k];
                        g2[ax] += 1;
                        if g2[ax] >= n[ax] {
                            continue;
                        }
                        let a_in = inside[idx(i, j, k)];
                        if a_in == inside[idx(g2[0], g2[1], g2[2])] {
                            continue;
                        }
                        let (u, w) = ((ax + 1) % 3, (ax + 2) % 3);
                        let cell = |du: usize, dw: usize| -> u32 {
                            let mut c = [i, j, k];
                            c[u] = c[u] + du - 1;
                            c[w] = c[w] + dw - 1;
                            cell_v[idx(c[0], c[1], c[2])]
                        };
                        let mut q = [cell(0, 0), cell(1, 0), cell(1, 1), cell(0, 1)];
                        if q.contains(&u32::MAX) {
                            continue;
                        }
                        if !a_in {
                            q.reverse();
                        }
                        let p = |id: u32| out.v[id as usize];
                        if norm(sub(p(q[0]), p(q[2]))) < norm(sub(p(q[1]), p(q[3]))) {
                            out.f.push([q[0], q[1], q[2]]);
                            out.f.push([q[0], q[2], q[3]]);
                        } else {
                            out.f.push([q[0], q[1], q[3]]);
                            out.f.push([q[1], q[2], q[3]]);
                        }
                    }
                }
            }
        }
        // Taubin smoothing (lambda/mu) over the vertex graph
        let mut nb: Vec<Vec<u32>> = vec![Vec::new(); out.v.len()];
        for &[a, b, c] in &out.f {
            for (x, y) in [(a, b), (b, c), (c, a)] {
                if !nb[x as usize].contains(&y) {
                    nb[x as usize].push(y);
                }
                if !nb[y as usize].contains(&x) {
                    nb[y as usize].push(x);
                }
            }
        }
        for it in 0..2 * smooth_iters {
            let f = if it % 2 == 0 { 0.5 } else { -0.53 };
            let prev = out.v.clone();
            for (vi, ns) in nb.iter().enumerate() {
                if ns.is_empty() {
                    continue;
                }
                let mut m = [0.0; 3];
                for &q in ns {
                    m = add(m, prev[q as usize]);
                }
                m = scale(m, 1.0 / ns.len() as f64);
                out.v[vi] = add(prev[vi], scale(sub(m, prev[vi]), f));
            }
        }
        out
    }
}

pub fn minmax(x: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in x {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    (lo, hi)
}

/// Tapered cone (bristle/hair): `n` sides, base radius `r0`, tip on `base + dir*len`.
pub fn cone(base: V3, dir: V3, len: f64, r0: f64, n: usize) -> Mesh {
    let d = normalize(dir);
    let helper = if d[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let e1 = normalize(cross(d, helper));
    let e2 = cross(d, e1);
    let mut m = Mesh::default();
    for i in 0..n {
        let a = std::f64::consts::TAU * i as f64 / n as f64;
        m.v.push(add(
            base,
            add(scale(e1, r0 * a.cos()), scale(e2, r0 * a.sin())),
        ));
    }
    let tip = m.v.len() as u32;
    m.v.push(add(base, scale(d, len)));
    for i in 0..n as u32 {
        let j = (i + 1) % n as u32;
        m.f.push([i, j, tip]);
    }
    m
}

/// Curved hair of total length `len`: `segs` cone frusta bending from `dir0` to `dir1`, then
/// a short tip.
pub fn curved_hair(base: V3, dir0: V3, dir1: V3, len: f64, r0: f64, segs: usize) -> Mesh {
    let mut m = Mesh::default();
    let mut p = base;
    let n = 5usize;
    let mut ring_start: Option<u32> = None;
    for s in 0..=segs {
        let t = s as f64 / segs as f64;
        let d = normalize(lerp(dir0, dir1, t));
        let helper = if d[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let e1 = normalize(cross(d, helper));
        let e2 = cross(d, e1);
        let r = r0 * (1.0 - t * 0.85);
        let start = m.v.len() as u32;
        for i in 0..n {
            let a = std::f64::consts::TAU * i as f64 / n as f64;
            m.v.push(add(p, add(scale(e1, r * a.cos()), scale(e2, r * a.sin()))));
        }
        if let Some(prev) = ring_start {
            for i in 0..n as u32 {
                let j = (i + 1) % n as u32;
                m.f.push([prev + i, prev + j, start + j]);
                m.f.push([prev + i, start + j, start + i]);
            }
        }
        ring_start = Some(start);
        p = add(p, scale(d, len / (segs + 1) as f64));
    }
    let tip = m.v.len() as u32;
    m.v.push(p);
    let last = ring_start.unwrap();
    for i in 0..n as u32 {
        let j = (i + 1) % n as u32;
        m.f.push([last + i, last + j, tip]);
    }
    m
}

/// UV sphere (or ellipsoid with `radii`).
pub fn ellipsoid(center: V3, radii: V3, rings: usize, segs: usize) -> Mesh {
    let mut m = Mesh::default();
    for r in 0..=rings {
        let th = std::f64::consts::PI * r as f64 / rings as f64;
        for s in 0..segs {
            let ph = std::f64::consts::TAU * s as f64 / segs as f64;
            m.v.push([
                center[0] + radii[0] * th.sin() * ph.cos(),
                center[1] + radii[1] * th.sin() * ph.sin(),
                center[2] + radii[2] * th.cos(),
            ]);
        }
    }
    for r in 0..rings as u32 {
        for s in 0..segs as u32 {
            let a = r * segs as u32 + s;
            let b = r * segs as u32 + (s + 1) % segs as u32;
            let c = a + segs as u32;
            let d = b + segs as u32;
            if r > 0 {
                m.f.push([a, d, b]);
            }
            if r + 1 < rings as u32 {
                m.f.push([a, c, d]);
            }
        }
    }
    m
}
