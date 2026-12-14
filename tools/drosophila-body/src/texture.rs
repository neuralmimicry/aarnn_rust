// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Procedurally generated, original textures (no photographs): compound-eye lattice and
//! normal map, wing membrane with venation, thorax/head/abdomen/leg cuticle patterns.

use std::f64::consts::PI;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::Path;

pub type Rgba = [f64; 4];

pub struct Img {
    pub w: usize,
    pub h: usize,
    pub px: Vec<Rgba>,
}

/// Deterministic xorshift generator so textures are reproducible.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
}

impl Img {
    pub fn new(w: usize, h: usize, fill: Rgba) -> Img {
        Img {
            w,
            h,
            px: vec![fill; w * h],
        }
    }
    pub fn blend(&mut self, x: i64, y: i64, c: Rgba, a: f64) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        let p = &mut self.px[y as usize * self.w + x as usize];
        let a = (a * c[3]).clamp(0.0, 1.0);
        for k in 0..3 {
            p[k] = p[k] * (1.0 - a) + c[k] * a;
        }
        p[3] = p[3] * (1.0 - a) + a;
    }
    /// Anti-aliased disc in pixel coordinates.
    pub fn disc(&mut self, cx: f64, cy: f64, r: f64, c: Rgba) {
        let (x0, x1) = ((cx - r - 1.0).floor() as i64, (cx + r + 1.0).ceil() as i64);
        let (y0, y1) = ((cy - r - 1.0).floor() as i64, (cy + r + 1.0).ceil() as i64);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.0 {
                    self.blend(x, y, c, a);
                }
            }
        }
    }
    /// Anti-aliased thick segment in pixel coordinates.
    pub fn line(&mut self, p0: (f64, f64), p1: (f64, f64), width: f64, c: Rgba) {
        let r = width * 0.5;
        let (x0, x1) = (
            (p0.0.min(p1.0) - r - 1.0).floor() as i64,
            (p0.0.max(p1.0) + r + 1.0).ceil() as i64,
        );
        let (y0, y1) = (
            (p0.1.min(p1.1) - r - 1.0).floor() as i64,
            (p0.1.max(p1.1) + r + 1.0).ceil() as i64,
        );
        let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
        let l2 = (dx * dx + dy * dy).max(1e-12);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let t = (((px - p0.0) * dx + (py - p0.1) * dy) / l2).clamp(0.0, 1.0);
                let d = ((px - p0.0 - t * dx).powi(2) + (py - p0.1 - t * dy).powi(2)).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.0 {
                    self.blend(x, y, c, a);
                }
            }
        }
    }
    pub fn polyline(&mut self, pts: &[(f64, f64)], w0: f64, w1: f64, c: Rgba) {
        let n = pts.len().max(2) - 1;
        for i in 0..pts.len().saturating_sub(1) {
            let w = w0 + (w1 - w0) * (i as f64 / n as f64);
            self.line(pts[i], pts[i + 1], w, c);
        }
    }
    pub fn save_png(&self, path: &Path, alpha: bool) -> io::Result<()> {
        let f = File::create(path)?;
        let mut enc = png::Encoder::new(BufWriter::new(f), self.w as u32, self.h as u32);
        enc.set_color(if alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc
            .write_header()
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut data = Vec::with_capacity(self.w * self.h * 4);
        // PNG rows run top to bottom; texture v runs bottom to top.
        for y in (0..self.h).rev() {
            for x in 0..self.w {
                let p = self.px[y * self.w + x];
                let n = if alpha { 4 } else { 3 };
                for &ch in p.iter().take(n) {
                    data.push((ch.clamp(0.0, 1.0) * 255.0).round() as u8);
                }
            }
        }
        wr.write_image_data(&data)
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

/// Blocky value noise in [-1, 1] (constant over `cell`-pixel squares, so PNGs stay small).
fn cnoise(x: usize, y: usize, cell: usize, seed: u64) -> f64 {
    let (i, j) = ((x / cell) as u64, (y / cell) as u64);
    let mut h =
        seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ j.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    (h >> 11) as f64 / (1u64 << 52) as f64 - 1.0
}

fn mix(a: Rgba, b: Rgba, t: f64) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn smooth(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Compound eye: hexagonal ommatidial lattice sized so that the eye surface (physical
/// extent `wu` x `wv` mm in UV space, elliptic outline) holds about `n_facets` facets.
/// Returns (base colour, tangent-space normal map).
pub fn eye(n_facets: usize, wu: f64, wv: f64, size: usize, base: Rgba) -> (Img, Img) {
    let area = PI * 0.25 * wu * wv * 1.15; // projected outline, slight allowance for curvature
    let d = (2.0 * area / (3f64.sqrt() * n_facets as f64)).sqrt(); // facet spacing (mm)
    let mut col = Img::new(size, size, base);
    let mut nrm = Img::new(size, size, [0.5, 0.5, 1.0, 1.0]);
    let dark = [base[0] * 0.30, base[1] * 0.25, base[2] * 0.25, 1.0];
    let light = [
        (base[0] * 1.25).min(1.0),
        base[1] * 1.6 + 0.04,
        base[2] * 1.5 + 0.03,
        1.0,
    ];
    let dirs = [
        (1.0, 0.0),
        (0.5, 3f64.sqrt() * 0.5),
        (-0.5, 3f64.sqrt() * 0.5),
    ];
    let row = d * 3f64.sqrt() * 0.5;
    for y in 0..size {
        for x in 0..size {
            let px = (x as f64 + 0.5) / size as f64 * wu;
            let py = (y as f64 + 0.5) / size as f64 * wv;
            let j = (py / row).round();
            let mut best = (f64::INFINITY, 0.0, 0.0);
            for jj in [j - 1.0, j, j + 1.0] {
                let off = if (jj as i64).rem_euclid(2) == 1 {
                    0.5 * d
                } else {
                    0.0
                };
                let i = ((px - off) / d).round();
                for ii in [i - 1.0, i, i + 1.0] {
                    let cx = ii * d + off;
                    let cy = jj * row;
                    let dd = (px - cx).powi(2) + (py - cy).powi(2);
                    if dd < best.0 {
                        best = (dd, px - cx, py - cy);
                    }
                }
            }
            let (_, dx, dy) = best;
            let h = dirs
                .iter()
                .map(|(ux, uy)| (dx * ux + dy * uy).abs())
                .fold(0.0, f64::max)
                / (0.5 * d);
            let rr = (dx * dx + dy * dy).sqrt() / (0.5 * d);
            let border = smooth(0.78, 0.95, h);
            let mut c = mix(light, base, smooth(0.0, 0.8, rr));
            c = mix(c, dark, border);
            col.px[y * size + x] = c;
            // dome-shaped facet lens
            let k = 0.55 * (1.0 - border);
            let (nx, ny) = (dx / (0.5 * d) * k, dy / (0.5 * d) * k);
            let nz = (1.0 - nx * nx - ny * ny).max(0.05).sqrt();
            nrm.px[y * size + x] = [nx * 0.5 + 0.5, ny * 0.5 + 0.5, nz * 0.5 + 0.5, 1.0];
        }
    }
    (col, nrm)
}

/// Wing membrane with Drosophila venation. `lead`/`trail` give the chord coordinate of the
/// leading and trailing margins at span fractions 0..1 (sampled uniformly); the texture
/// maps u = span fraction, v = (c - c_min) / (c_max - c_min). The veins are traced through
/// the 12 landmarks `lm` (Houle et al. 2017), given as (span fraction, chord fraction from
/// the leading edge); the vein bases, L6 and the costa outside the landmarks are drawn by
/// rule.
pub fn wing(
    lead: &[f64],
    trail: &[f64],
    cmin: f64,
    cmax: f64,
    size: usize,
    lm: &[(f64, f64); 12],
) -> Img {
    // smoky grey, glassy membrane (the appearance adds a low-roughness sheen)
    let membrane = [0.56, 0.57, 0.60, 0.30];
    let mut img = Img::new(size, size, membrane);
    let n = lead.len();
    let at = |arr: &[f64], s: f64| -> f64 {
        let x = s.clamp(0.0, 1.0) * (n - 1) as f64;
        let i = (x.floor() as usize).min(n - 2);
        let t = x - i as f64;
        arr[i] * (1.0 - t) + arr[i + 1] * t
    };
    // (span fraction, chord fraction from the leading edge) -> pixel
    let to_px = |s: f64, f: f64| -> (f64, f64) {
        let c = at(lead, s) + f * (at(trail, s) - at(lead, s));
        (
            s * size as f64,
            (c - cmin) / (cmax - cmin).max(1e-9) * size as f64,
        )
    };
    let vein = [0.25, 0.18, 0.11, 1.0];
    let pale = [0.36, 0.29, 0.21, 0.85];
    // smooth curve (uniform Catmull-Rom) through the (s, f) control points
    let curve = |pts: &[(f64, f64)]| -> Vec<(f64, f64)> {
        let m = pts.len();
        let p = |i: isize| pts[i.clamp(0, m as isize - 1) as usize];
        let mut out = Vec::new();
        for i in 0..m.saturating_sub(1) {
            let (p0, p1, p2, p3) = (
                p(i as isize - 1),
                p(i as isize),
                p(i as isize + 1),
                p(i as isize + 2),
            );
            for k in 0..12 {
                let t = k as f64 / 12.0;
                let (t2, t3) = (t * t, t * t * t);
                let cr = |a: f64, b: f64, c: f64, d: f64| {
                    0.5 * (2.0 * b
                        + (-a + c) * t
                        + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                        + (-a + 3.0 * b - 3.0 * c + d) * t3)
                };
                out.push(to_px(
                    cr(p0.0, p1.0, p2.0, p3.0),
                    cr(p0.1, p1.1, p2.1, p3.1),
                ));
            }
        }
        let l = pts[m - 1];
        out.push(to_px(l.0, l.1));
        out
    };
    let px = size as f64 / 1024.0;
    // landmarks (Houle et al. 2017), fitted to this outline by the caller
    let l = |i: usize| lm[i - 1];
    let mid = |a: (f64, f64), b: (f64, f64), t: f64, df: f64| {
        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t + df)
    };
    // costa along the leading margin to the L3 tip; it thins after L1 joins (landmark 5)
    img.polyline(
        &curve(&[(0.02, 0.02), (0.5 * l(5).0, 0.015), (l(5).0, 0.01)]),
        16.0 * px,
        12.0 * px,
        vein,
    );
    img.polyline(
        &curve(&[
            (l(5).0, 0.01),
            (0.5 * (l(5).0 + l(4).0), 0.01),
            (l(4).0, 0.01),
            (l(3).0, l(3).1.min(0.2)),
        ]),
        11.0 * px,
        8.0 * px,
        vein,
    );
    // L1 (R1) from the base to the costa
    img.polyline(
        &curve(&[(0.05, 0.06), mid((0.05, 0.06), l(5), 0.5, -0.005), l(5)]),
        8.0 * px,
        6.0 * px,
        vein,
    );
    // L2 (R2+3) from the L2/L3 fork, bowing slightly toward the costa
    img.polyline(
        &curve(&[l(11), mid(l(11), l(4), 0.55, -0.02), l(4)]),
        7.5 * px,
        6.0 * px,
        vein,
    );
    // L3 (R4+5) from the base through the fork and the anterior crossvein to its tip
    img.polyline(
        &curve(&[(0.08, 0.16), l(11), l(10), mid(l(10), l(3), 0.5, 0.0), l(3)]),
        7.5 * px,
        6.0 * px,
        vein,
    );
    // L4 (M1) through both crossveins
    img.polyline(
        &curve(&[(0.05, 0.30), l(9), l(8), mid(l(8), l(2), 0.5, 0.0), l(2)]),
        7.0 * px,
        5.5 * px,
        vein,
    );
    // L5 (CuA1) to the posterior margin
    img.polyline(
        &curve(&[(0.05, 0.42), l(12), l(7), l(1)]),
        7.0 * px,
        5.5 * px,
        vein,
    );
    // L6 (A1), short and pale (not landmarked)
    img.polyline(
        &curve(&[(0.04, 0.55), (0.18, 0.80), (0.28, 0.97)]),
        6.0 * px,
        4.0 * px,
        pale,
    );
    // anterior crossvein (L3-L4) and posterior crossvein (L4-L5)
    img.polyline(&curve(&[l(10), l(9)]), 7.0 * px, 7.0 * px, vein);
    img.polyline(&curve(&[l(8), l(7)]), 7.0 * px, 7.0 * px, vein);
    // humeral crossvein at the humeral break (landmark 6)
    img.polyline(
        &curve(&[(l(6).0, 0.02), (l(6).0 + 0.01, 0.12)]),
        6.0 * px,
        6.0 * px,
        vein,
    );
    // marginal fringe of microtrichia: a faint darker rim along the posterior margin
    let mut s = 0.25;
    while s < 0.995 {
        let a = to_px(s, 0.985);
        let b = to_px(s + 0.01, 0.99);
        img.line(a, b, 4.0 * px, [0.30, 0.28, 0.28, 0.55]);
        s += 0.01;
    }
    img
}

/// Thorax (notum) cuticle viewed from above: u along the body axis, v across.
pub fn thorax(size: usize, base: Rgba, seed: u64) -> Img {
    let mut img = Img::new(size, size, base);
    let mut rng = Rng(seed);
    // faint longitudinal stripes of the scutum
    for y in 0..size {
        let v = y as f64 / size as f64 - 0.5;
        let stripe = 0.5 + 0.5 * (v * 2.0 * PI * 3.0).cos();
        for x in 0..size {
            let n = 0.025 * cnoise(x, y, 3, seed);
            let p = &mut img.px[y * size + x];
            let k = 1.0 - 0.06 * stripe + n;
            for c in p.iter_mut().take(3) {
                *c *= k;
            }
        }
    }
    // microchaetae: short dark dashes pointing backward (toward u = 0) on a jittered grid,
    // densest on the scutum, thinning toward the sides (no long hairs: those are geometry)
    let hair = [0.16, 0.10, 0.05, 0.75];
    let step = size as f64 / 58.0;
    let mut gy = 0.5 * step;
    while gy < size as f64 {
        let v = gy / size as f64;
        let lateral = ((v - 0.5).abs() / 0.5).clamp(0.0, 1.0);
        let mut gx = 0.5 * step + rng.range(0.0, step);
        while gx < size as f64 {
            let u = gx / size as f64;
            // u = 0 is the scutellum (bare of microchaetae), u = 1 the neck
            let density =
                (1.0 - lateral * lateral) * smooth(0.15, 0.22, u) * (1.0 - smooth(0.93, 0.99, u));
            if rng.next() < density {
                let (x, y) = (
                    gx + rng.range(-0.3, 0.3) * step,
                    gy + rng.range(-0.3, 0.3) * step,
                );
                let l = step * rng.range(0.35, 0.55);
                let dy = (v - 0.5) * 0.6 * l;
                img.line((x, y), (x - l, y + dy), 1.1, hair);
            }
            gx += step;
        }
        gy += step * 0.87;
    }
    img
}

/// Head capsule seen from the front: u lateral, v dorsoventral. A slightly warmer frontal
/// vitta in the middle; the ocelli are separate geometry.
pub fn head(size: usize, base: Rgba, seed: u64) -> Img {
    let mut img = Img::new(size, size, base);
    let mut rng = Rng(seed);
    for y in 0..size {
        let v = y as f64 / size as f64;
        for x in 0..size {
            let u = x as f64 / size as f64 - 0.5;
            let vitta =
                (-(u * u) / 0.012).exp() * smooth(0.25, 0.55, v) * (1.0 - smooth(0.75, 0.9, v));
            let mut c = mix(base, [0.80, 0.60, 0.34, 1.0], 0.45 * vitta);
            let k = 1.0 + 0.03 * cnoise(x, y, 3, seed);
            for ch in c.iter_mut().take(3) {
                *ch *= k;
            }
            img.px[y * size + x] = c;
        }
    }
    for _ in 0..(size * size / 2500) {
        let (u, v) = (rng.next(), rng.next());
        img.disc(
            u * size as f64,
            v * size as f64,
            0.7,
            [0.2, 0.12, 0.05, 0.5],
        );
    }
    img
}

/// Abdominal segment, cylindrical UV: u along the body axis (0 = posterior edge of the
/// segment), v around it with v = 0 on the ventral midline. A dark tergite band lies on the
/// posterior margin: `dark_frac` of the segment at the dorsal midline, narrowing laterally
/// and absent on the sternites. `cap` darkens the posterior end all round (female terminalia).
pub fn abdomen(size: usize, pale: Rgba, band: Rgba, dark_frac: f64, cap: f64, seed: u64) -> Img {
    let mut img = Img::new(size, size, pale);
    let mut rng = Rng(seed);
    for y in 0..size {
        let v = y as f64 / size as f64;
        let dorsal = (0.5 - 0.5 * (2.0 * PI * v).cos()).powf(0.8); // 1 at the dorsal midline
        let width =
            dark_frac * (0.3 + 0.7 * smooth(0.3, 0.95, dorsal)) * smooth(0.12, 0.32, dorsal);
        for x in 0..size {
            let u = x as f64 / size as f64;
            let band_t = if width > 0.01 {
                1.0 - smooth(width - 0.03, width + 0.03, u)
            } else {
                0.0
            };
            let cap_t = if cap > 0.0 {
                1.0 - smooth(cap - 0.03, cap + 0.03, u)
            } else {
                0.0
            };
            let t = band_t.max(cap_t);
            let mut c = mix(pale, band, t);
            let k = 1.0 + 0.035 * cnoise(x, y, 3, seed);
            for ch in c.iter_mut().take(3) {
                *ch *= k;
            }
            img.px[y * size + x] = c;
        }
    }
    // tergite hairs: a row along the posterior margin plus scattered hairs
    for _ in 0..(size * size / 900) {
        let (u, v) = (rng.next(), rng.next());
        img.disc(
            u * size as f64,
            v * size as f64,
            0.8,
            [0.1, 0.07, 0.04, 0.7],
        );
    }
    img
}

/// Leg segment, cylindrical UV, darker toward the distal end (u = 0 distal).
pub fn leg(w: usize, h: usize, base: Rgba, distal: Rgba, seed: u64) -> Img {
    let mut img = Img::new(w, h, base);
    let mut rng = Rng(seed);
    for y in 0..h {
        for x in 0..w {
            let u = x as f64 / w as f64;
            let mut c = mix(distal, base, smooth(0.0, 0.6, u));
            let k = 1.0 + 0.03 * cnoise(x, y, 2, seed);
            for ch in c.iter_mut().take(3) {
                *ch *= k;
            }
            img.px[y * w + x] = c;
        }
    }
    for _ in 0..(w * h / 300) {
        let (u, v) = (rng.next(), rng.next());
        img.disc(u * w as f64, v * h as f64, 0.7, [0.12, 0.08, 0.04, 0.7]);
    }
    img
}
