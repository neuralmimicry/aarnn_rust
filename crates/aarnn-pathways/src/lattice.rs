// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Receptor lattices: where each photoreceptor looks.
//!
//! * Primate camera eye: receptor spacing grows linearly with eccentricity,
//!   s(e) = s0 (1 + e / e2), the form of primate cone and midget-ganglion-cell
//!   spacing and of cortical magnification (Drasdo et al. 2007; Watson 2014,
//!   J Vis 14(7):15; Horton & Hoyt 1991). s0 is solved so the lattice holds
//!   the tier's receptor budget; e2 is 2.5 deg. Receptors are laid on rings
//!   one local spacing apart, half-step staggered (a hexagonal-like mosaic).
//!   L:M:S cones ~ 0.6:0.3:0.1 with an S-cone-free foveola (< 0.35 deg;
//!   Roorda & Williams 1999; Curcio et al. 1991).
//! * Insect compound eye: a hexagonal lattice of ommatidia with
//!   interommatidial angle dphi and acceptance angle drho (FWHM). The shared
//!   format "aarnn-ommatidia-lattice-v1" (agreed with the fly-vision work)
//!   gives every ommatidium's direction in the HEAD frame.
//!
//! Head frame: +x anterior, +y left, +z up. Azimuth positive to the left,
//! elevation positive up, both in degrees unless named `_rad`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::framework::CameraSpec;

pub const OMMATIDIA_SCHEMA: &str = "aarnn-ommatidia-lattice-v1";

/// Linear eccentricity constant of receptor spacing (deg).
pub const PRIMATE_E2_DEG: f64 = 2.5;

pub fn dir_from_az_el(az_deg: f64, el_deg: f64) -> [f64; 3] {
    let (a, e) = (az_deg.to_radians(), el_deg.to_radians());
    [e.cos() * a.cos(), e.cos() * a.sin(), e.sin()]
}

pub fn az_el_from_dir(d: [f64; 3]) -> (f64, f64) {
    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-12);
    let (x, y, z) = (d[0] / n, d[1] / n, d[2] / n);
    (
        y.atan2(x).to_degrees(),
        z.clamp(-1.0, 1.0).asin().to_degrees(),
    )
}

/// Great-circle angle between two directions given as (az, el) in degrees.
pub fn angle_between(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (u, v) = (dir_from_az_el(a.0, a.1), dir_from_az_el(b.0, b.1));
    (u[0] * v[0] + u[1] * v[1] + u[2] * v[2])
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

/// Camera basis in the head frame: forward, right, up.
pub fn camera_basis(cam: &CameraSpec) -> [[f64; 3]; 3] {
    let (y, p) = (cam.yaw_rad, cam.pitch_down_rad);
    let f = [p.cos() * y.cos(), p.cos() * y.sin(), -p.sin()];
    let r = [y.sin(), -y.cos(), 0.0];
    let u = [
        r[1] * f[2] - r[2] * f[1],
        r[2] * f[0] - r[0] * f[2],
        r[0] * f[1] - r[1] * f[0],
    ];
    [f, r, u]
}

/// Image-plane tangents (tx right, ty up) of a head-frame direction for a
/// camera; `None` behind the camera.
pub fn camera_tangents(cam: &CameraSpec, d: [f64; 3]) -> Option<(f64, f64)> {
    let [f, r, u] = camera_basis(cam);
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let z = dot(d, f);
    if z <= 1e-9 {
        return None;
    }
    Some((dot(d, r) / z, dot(d, u) / z))
}

pub fn in_camera_fov(cam: &CameraSpec, az_deg: f64, el_deg: f64) -> bool {
    match camera_tangents(cam, dir_from_az_el(az_deg, el_deg)) {
        Some((tx, ty)) => {
            tx.abs() <= (cam.hfov_deg.to_radians() / 2.0).tan()
                && ty.abs() <= (cam.vfov_deg.to_radians() / 2.0).tan()
        }
        None => false,
    }
}

/// Head-frame (az, el) of a camera's optical axis.
pub fn camera_axis(cam: &CameraSpec) -> (f64, f64) {
    az_el_from_dir(camera_basis(cam)[0])
}

pub(crate) fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic uniform in [0, 1) from a seed and an index.
pub(crate) fn unit(seed: u64, i: u64) -> f64 {
    (splitmix(seed ^ splitmix(i)) >> 11) as f64 / (1u64 << 53) as f64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConeType {
    L,
    M,
    S,
}

impl ConeType {
    pub fn tag(self) -> &'static str {
        match self {
            Self::L => "cone_L",
            Self::M => "cone_M",
            Self::S => "cone_S",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receptor {
    pub id: usize,
    pub camera: String,
    pub az_deg: f64,
    pub el_deg: f64,
    /// Eccentricity from the fovea (deg).
    pub ecc_deg: f64,
    /// Local receptor spacing (deg), also the aperture (Gaussian FWHM).
    pub spacing_deg: f64,
    pub cone: ConeType,
}

/// A primate retina spanning all of a body's cameras, with its fovea on the
/// first camera's optical axis (the NAO's top camera looks ahead; the bottom
/// one sees the lower periphery).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrimateRetinaLattice {
    pub fovea: (f64, f64),
    pub s0_deg: f64,
    pub e2_deg: f64,
    pub receptors: Vec<Receptor>,
}

impl PrimateRetinaLattice {
    pub fn spacing(s0: f64, e2: f64, ecc: f64) -> f64 {
        s0 * (1.0 + ecc / e2)
    }

    /// Points of a staggered-ring mosaic with spacing s(e) = mult * s0 (1 +
    /// e / e2) around the fovea, kept where `keep(az, el)` holds.
    pub fn rings(
        fovea: (f64, f64),
        s0: f64,
        e2: f64,
        mult: f64,
        max_ecc: f64,
        mut keep: impl FnMut(f64, f64) -> bool,
    ) -> Vec<(f64, f64, f64, f64)> {
        let mut out = Vec::new();
        let s = |e: f64| mult * Self::spacing(s0, e2, e);
        if keep(fovea.0, fovea.1) {
            out.push((fovea.0, fovea.1, 0.0, s(0.0)));
        }
        let mut e = s(0.0);
        let mut ring = 0u64;
        while e <= max_ecc {
            let n = ((2.0 * std::f64::consts::PI * e / s(e)).round() as usize).max(6);
            let offset = if ring % 2 == 1 { 0.5 } else { 0.0 };
            for k in 0..n {
                let th = 2.0 * std::f64::consts::PI * (k as f64 + offset) / n as f64;
                // Offsets on the tangent plane at the fovea (small-angle
                // gnomonic map, exact enough within a camera's field).
                let (dx, dy) = (e * th.cos(), e * th.sin());
                let el = fovea.1 + dy;
                let az = fovea.0 + dx / fovea.1.to_radians().cos().max(0.2);
                if keep(az, el) {
                    out.push((az, el, e, s(e)));
                }
            }
            e += s(e);
            ring += 1;
        }
        out
    }

    /// Builds the lattice with about `target` receptors over the cameras.
    pub fn build(cameras: &[CameraSpec], target: usize, seed: u64) -> Self {
        assert!(!cameras.is_empty() && target > 0);
        let fovea = camera_axis(&cameras[0]);
        let axes: Vec<(f64, f64)> = cameras.iter().map(camera_axis).collect();
        let keep = |az: f64, el: f64| -> bool {
            // In some camera's field; the overlap goes to the nearest axis.
            let mut best: Option<(usize, f64)> = None;
            for (i, c) in cameras.iter().enumerate() {
                if in_camera_fov(c, az, el) {
                    let d = angle_between((az, el), axes[i]);
                    if best.is_none_or(|(_, b)| d < b) {
                        best = Some((i, d));
                    }
                }
            }
            best.is_some()
        };
        let max_ecc = 90.0;
        let count = |s0: f64| Self::rings(fovea, s0, PRIMATE_E2_DEG, 1.0, max_ecc, keep).len();
        let (mut lo, mut hi) = (0.01f64, 20.0f64);
        for _ in 0..60 {
            let mid = (lo * hi).sqrt();
            if count(mid) > target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let s0 = hi;
        let mut receptors = Vec::new();
        for (az, el, ecc, sp) in Self::rings(fovea, s0, PRIMATE_E2_DEG, 1.0, max_ecc, keep) {
            let mut best = (0usize, f64::INFINITY);
            for (i, c) in cameras.iter().enumerate() {
                if in_camera_fov(c, az, el) {
                    let d = angle_between((az, el), axes[i]);
                    if d < best.1 {
                        best = (i, d);
                    }
                }
            }
            let id = receptors.len();
            let r = unit(seed, id as u64);
            let cone = if ecc < 0.35 {
                if r < 0.667 { ConeType::L } else { ConeType::M }
            } else if r < 0.6 {
                ConeType::L
            } else if r < 0.9 {
                ConeType::M
            } else {
                ConeType::S
            };
            receptors.push(Receptor {
                id,
                camera: cameras[best.0].name.clone(),
                az_deg: az,
                el_deg: el,
                ecc_deg: ecc,
                spacing_deg: sp,
                cone,
            });
        }
        Self {
            fovea,
            s0_deg: s0,
            e2_deg: PRIMATE_E2_DEG,
            receptors,
        }
    }
}

/// One ommatidium of the shared lattice format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ommatidium {
    pub id: usize,
    pub hex: [i32; 2],
    pub az_rad: f64,
    pub el_rad: f64,
    pub pale: bool,
    /// Receptor channels of this ommatidium (optional).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Eye {
    pub side: String,
    /// Record only: eye position (head frame, m) and optical axis (rad).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub mount: Value,
    /// Per-body mounts (the fly lattice: female / male), record only.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub mounts: Value,
    pub ommatidia: Vec<Ommatidium>,
}

/// "aarnn-ommatidia-lattice-v1".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OmmatidiaLattice {
    pub schema: String,
    pub source: String,
    pub interommatidial_rad: f64,
    /// Acceptance angle; this IS drho (FWHM of the angular sensitivity).
    pub acceptance_fwhm_rad: f64,
    #[serde(default)]
    pub channels: Vec<String>,
    /// Label pattern of the lattice's own body (record only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_pattern: Option<String>,
    pub eyes: Vec<Eye>,
}

impl OmmatidiaLattice {
    /// A hexagonal lattice tiling one camera's field, split into a left and
    /// a right eye at the midline with `overlap_deg` of binocular overlap
    /// (Drosophila: ~10-15 deg frontal overlap). A single robot camera is a
    /// frontal window of the two eyes, which is all a robot camera can be.
    pub fn for_camera(
        cam: &CameraSpec,
        dphi_deg: f64,
        overlap_deg: f64,
        pale_fraction: f64,
        seed: u64,
    ) -> Self {
        let (ax_az, ax_el) = camera_axis(cam);
        let dphi = dphi_deg;
        let row_h = dphi * 3f64.sqrt() / 2.0;
        let half_w = cam.hfov_deg / 2.0;
        let half_h = cam.vfov_deg / 2.0;
        let mut eyes = Vec::new();
        for (side, sign) in [("left", 1.0), ("right", -1.0)] {
            let mut om = Vec::new();
            let rows = (half_h / row_h).floor() as i32;
            let cols = ((half_w + overlap_deg / 2.0) / dphi).ceil() as i32 + 1;
            for v in -rows..=rows {
                for u in -cols..=cols {
                    // Axial hex coordinates on (az, el): rows offset by half.
                    let x = (u as f64 + if v.rem_euclid(2) == 1 { 0.5 } else { 0.0 }) * dphi;
                    let y = v as f64 * row_h;
                    let el = ax_el + y;
                    let az = ax_az + x / el.to_radians().cos().max(0.2);
                    // This eye covers its own side plus half the overlap.
                    if sign * x < -overlap_deg / 2.0 - 1e-9 {
                        continue;
                    }
                    if !in_camera_fov(cam, az, el) {
                        continue;
                    }
                    let id = om.len();
                    // Offset rows -> axial (q, r).
                    let q = u - (v - v.rem_euclid(2)) / 2;
                    om.push(Ommatidium {
                        id,
                        hex: [q, v],
                        az_rad: az.to_radians(),
                        el_rad: el.to_radians(),
                        pale: unit(seed ^ if sign > 0.0 { 1 } else { 2 }, id as u64)
                            < pale_fraction,
                        channels: Vec::new(),
                    });
                }
            }
            eyes.push(Eye {
                side: side.into(),
                mount: json!({"camera": cam.name, "mount_m": cam.mount_m,
                              "axis_az_rad": ax_az.to_radians(), "axis_el_rad": ax_el.to_radians()}),
                mounts: Value::Null,
                ommatidia: om,
            });
        }
        Self {
            schema: OMMATIDIA_SCHEMA.into(),
            source: format!(
                "aarnn-pathways hexagonal lattice over camera {} (generated)",
                cam.name
            ),
            interommatidial_rad: dphi.to_radians(),
            acceptance_fwhm_rad: dphi.to_radians(),
            channels: vec!["R1-6".into(), "R7".into(), "R8".into()],
            label_pattern: None,
            eyes,
        }
    }

    pub fn from_json(v: Value) -> Result<Self, String> {
        let l: Self = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if l.schema != OMMATIDIA_SCHEMA {
            return Err(format!("schema {} is not {OMMATIDIA_SCHEMA}", l.schema));
        }
        for e in &l.eyes {
            for (i, o) in e.ommatidia.iter().enumerate() {
                if !o.az_rad.is_finite() || !o.el_rad.is_finite() {
                    return Err(format!(
                        "eye {} ommatidium {i} has a non-finite direction",
                        e.side
                    ));
                }
            }
        }
        Ok(l)
    }

    pub fn len(&self) -> usize {
        self.eyes.iter().map(|e| e.ommatidia.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Neighbours of a column in the shared axial hex coordinates [q, r]
/// (pointy-top: az offset (q + r / 2) dphi, el offset r dphi sqrt(3) / 2).
pub fn hex_neighbours(hex: [i32; 2]) -> [[i32; 2]; 6] {
    let [q, r] = hex;
    [
        [q - 1, r],
        [q + 1, r],
        [q + 1, r - 1],
        [q - 1, r + 1],
        [q, r - 1],
        [q, r + 1],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::BodySpec;

    #[test]
    fn camera_axis_and_fov() {
        let nao = BodySpec::nao_v6();
        let (az, el) = camera_axis(&nao.cameras[1]);
        assert!(az.abs() < 1e-9 && (el + 39.7).abs() < 0.05, "{az} {el}");
        assert!(in_camera_fov(&nao.cameras[0], 25.0, 0.0));
        assert!(!in_camera_fov(&nao.cameras[0], 35.0, 0.0));
        assert!(!in_camera_fov(&nao.cameras[0], 0.0, -40.0));
        assert!(in_camera_fov(&nao.cameras[1], 0.0, -40.0));
    }

    #[test]
    fn primate_lattice_is_foveated_and_on_budget() {
        let nao = BodySpec::nao_v6();
        let l = PrimateRetinaLattice::build(&nao.cameras, 900, 7);
        let n = l.receptors.len();
        assert!((850..=950).contains(&n), "{n}");
        // Density falls with eccentricity: more receptors within 5 deg of
        // the fovea than in an equal-area annulus far out.
        let near = l.receptors.iter().filter(|r| r.ecc_deg < 5.0).count();
        let far = l
            .receptors
            .iter()
            .filter(|r| r.ecc_deg >= 20.0 && r.ecc_deg < 20.6)
            .count();
        assert!(near > 10 * far.max(1), "near {near} far {far}");
        assert!(l.receptors.iter().any(|r| r.camera == "CameraBottom"));
        assert!(
            l.receptors
                .iter()
                .filter(|r| r.ecc_deg < 0.35)
                .all(|r| r.cone != ConeType::S)
        );
        let s = l.receptors.iter().filter(|r| r.cone == ConeType::S).count() as f64 / n as f64;
        assert!((0.05..0.15).contains(&s), "{s}");
    }

    #[test]
    fn ommatidia_lattice_round_trips_and_is_hexagonal() {
        let hex = BodySpec::freenove_hexapod();
        let l = OmmatidiaLattice::for_camera(&hex.cameras[0], 4.0, 10.0, 0.3, 3);
        assert_eq!(l.eyes.len(), 2);
        let left = &l.eyes[0];
        assert!(left.ommatidia.len() > 60, "{}", left.ommatidia.len());
        // Left eye sits at positive azimuth apart from the overlap.
        assert!(
            left.ommatidia
                .iter()
                .all(|o| o.az_rad.to_degrees() > -5.0 - 1e-6)
        );
        // Neighbours are one dphi apart.
        let by_hex: std::collections::HashMap<[i32; 2], &Ommatidium> =
            left.ommatidia.iter().map(|o| (o.hex, o)).collect();
        let mut checked = 0;
        for o in &left.ommatidia {
            for n in hex_neighbours(o.hex) {
                if let Some(p) = by_hex.get(&n) {
                    let d = angle_between(
                        (o.az_rad.to_degrees(), o.el_rad.to_degrees()),
                        (p.az_rad.to_degrees(), p.el_rad.to_degrees()),
                    );
                    assert!((d - 4.0).abs() < 0.25, "{d}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 200);
        let back = OmmatidiaLattice::from_json(serde_json::to_value(&l).unwrap()).unwrap();
        assert_eq!(back, l);
    }

    /// The fly agent's NeuroMechFly-derived eye (same schema): set
    /// AARNN_FLY_LATTICE to tools/fly-pair-mujoco/lattice/drosophila_eye_lattice.json.
    #[test]
    fn reads_the_fly_eye_lattice_when_given() {
        let Ok(path) = std::env::var("AARNN_FLY_LATTICE") else {
            return;
        };
        let raw = std::fs::read_to_string(&path).unwrap();
        let l = OmmatidiaLattice::from_json(serde_json::from_str(&raw).unwrap()).unwrap();
        assert_eq!(l.eyes.len(), 2);
        assert_eq!(l.eyes[0].ommatidia.len(), 721);
        let left = &l.eyes[0];
        let by_hex: std::collections::HashMap<[i32; 2], &Ommatidium> =
            left.ommatidia.iter().map(|o| (o.hex, o)).collect();
        let dphi = l.interommatidial_rad.to_degrees();
        let mut near = 0;
        let mut pairs = 0;
        for o in &left.ommatidia {
            for n in hex_neighbours(o.hex) {
                if let Some(p) = by_hex.get(&n) {
                    let d = angle_between(
                        (o.az_rad.to_degrees(), o.el_rad.to_degrees()),
                        (p.az_rad.to_degrees(), p.el_rad.to_degrees()),
                    );
                    pairs += 1;
                    near += usize::from(d < 1.75 * dphi);
                }
            }
        }
        assert!(pairs > 3000 && near == pairs, "{near}/{pairs}");
    }
}
