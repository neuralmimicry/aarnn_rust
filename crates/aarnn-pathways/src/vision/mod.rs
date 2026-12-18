// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Eye-to-brain visual pathways, chosen by the body's biomimicry.
pub mod insect;
pub mod primate;

use crate::lattice::angle_between;

/// A population mosaic: staggered rings around the fovea with local spacing
/// `spacing(ecc)`, kept where `keep(az, el)`. Returns (az, el, ecc, spacing).
pub fn mosaic(
    fovea: (f64, f64),
    spacing: impl Fn(f64) -> f64,
    max_ecc: f64,
    keep: impl Fn(f64, f64) -> bool,
) -> Vec<(f64, f64, f64, f64)> {
    let mut out = Vec::new();
    if keep(fovea.0, fovea.1) {
        out.push((fovea.0, fovea.1, 0.0, spacing(0.0)));
    }
    let mut e = spacing(0.0);
    let mut ring = 0u64;
    while e <= max_ecc {
        let s = spacing(e);
        let n = ((2.0 * std::f64::consts::PI * e / s).round() as usize).max(6);
        let offset = if ring % 2 == 1 { 0.5 } else { 0.0 };
        for k in 0..n {
            let th = 2.0 * std::f64::consts::PI * (k as f64 + offset) / n as f64;
            let el = fovea.1 + e * th.sin();
            let az = fovea.0 + e * th.cos() / fovea.1.to_radians().cos().max(0.2);
            if keep(az, el) {
                out.push((az, el, e, s));
            }
        }
        e += s;
        ring += 1;
    }
    out
}

/// Indices of points within `radius` deg of (az, el), with their distance.
pub fn within(points: &[(f64, f64)], az: f64, el: f64, radius: f64) -> Vec<(usize, f64)> {
    points
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            if (p.1 - el).abs() > radius || (p.0 - az).abs() > radius * 2.0 {
                return None;
            }
            let d = angle_between((az, el), *p);
            (d <= radius).then_some((i, d))
        })
        .collect()
}

pub fn gauss(d: f64, sigma: f64) -> f64 {
    (-(d * d) / (2.0 * sigma * sigma)).exp()
}
