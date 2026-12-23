// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Builds the Drosophila body from the NeuroMechFly v2 assets: Webots parts (solids),
//! anatomical joints, masses and inertia, collision primitives and visual meshes.
//! Everything here is in real fly units (mm, g, N m); `proto.rs` applies the scale.

use crate::math::*;
use crate::mesh::*;
use crate::mjcf;
use crate::texture::{self, Img};
use serde_yaml::Value;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DEG: f64 = PI / 180.0;
/// Smallest mass of a simulated body (g), as MuJoCo `boundmass` in the NeuroMechFly model.
pub const BOUND_MASS: f64 = 1e-6;
/// Smallest principal moment (g mm^2), as MuJoCo `boundinertia` in the NeuroMechFly model.
pub const BOUND_INERTIA: f64 = 1e-12;

fn io_err(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn nums(v: &Value) -> Vec<f64> {
    v.as_sequence()
        .map(|s| s.iter().filter_map(num).collect())
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct RigBody {
    pub pos: V3,
    pub quat: [f64; 4],
    pub mass: f64,
}

impl RigBody {
    pub fn pose(&self) -> Pose {
        Pose::new(quat_m3(self.quat), self.pos)
    }
}

/// Parsed asset files (read-only data; nothing from the asset tree is executed).
pub struct Assets {
    pub model: PathBuf,
    pub source_commit: String,
    pub rig: HashMap<String, RigBody>,
    /// Neutral joint angles (rad), yaw-pitch-roll file.
    pub neutral: HashMap<String, f64>,
    /// Manually specified neutral angles (rad), roll-pitch-yaw order (wings, halteres, antennae).
    pub manual: HashMap<String, f64>,
    /// flybody passive (stiffness, damping) by NeuroMechFly-style DoF name, model units.
    pub fb_params: HashMap<String, (f64, f64)>,
    /// flybody joint ranges by NeuroMechFly-style DoF name (flybody frames).
    pub fb_ranges: HashMap<String, (f64, f64)>,
    pub fb_xml: Vec<mjcf::FbJoint>,
    pub fb_body_rot: HashMap<String, M3>,
    /// Musculoskeletal (Ozdil et al.) front-leg ranges by joint name.
    pub msk: HashMap<String, (f64, f64)>,
    /// visuals.yaml base colours by visual set name.
    pub colors: HashMap<String, [f64; 4]>,
    pub n_ommatidia: usize,
    /// NeuroMechFly v2 compound-eye model (vision.yaml and the ommatidium maps).
    pub vision: Vision,
}

/// The NeuroMechFly v2 eye model: one rectilinear camera per eye (vision.yaml), a fisheye
/// lookup that bends the camera image onto the eye, and the map of which corrected-image
/// pixels belong to which ommatidium (ommatidia_id_map.npy, pale_mask.npy).
#[derive(Clone, Debug, Default)]
pub struct Vision {
    pub fovy_deg: f64,
    pub raw_rows: usize,
    pub raw_cols: usize,
    pub fisheye_k: f64,
    pub fisheye_zoom: f64,
    /// (camera name, parent body, position in the parent frame (mm), MuJoCo euler, XYZ).
    pub sensors: Vec<(String, String, V3, V3)>,
    /// Ommatidium id per corrected-image pixel (row-major, raw_rows x raw_cols; 0 = none).
    pub id_map: Vec<u16>,
    /// Pale (true) or yellow (false) type per ommatidium.
    pub pale: Vec<bool>,
}

/// One eye camera of the PROTO: pose of the Webots camera frame (x along the optical axis,
/// y left in the image, z up) in its part's frame (mm), horizontal field of view, pixels.
#[derive(Clone, Debug)]
pub struct EyeCam {
    pub name: String,
    pub pose: Pose,
    pub fov_h: f64,
    pub width: usize,
    pub height: usize,
}

/// Camera image downsampling of the PROTO's eye cameras relative to the NeuroMechFly raw
/// image (512 x 450): 2 halves both axes (256 x 225), still finer than the ommatidial
/// acceptance angle everywhere in the field (D46).
pub const EYE_CAMERA_DOWNSAMPLE: usize = 2;
/// Ommatidial acceptance angle (FWHM of the Gaussian angular sensitivity, deg) for the
/// light-adapted Drosophila R1-R6 (Gonzalez-Bellido et al. 2011 PNAS 108:4224, D46).
pub const OMMATIDIUM_ACCEPTANCE_DEG: f64 = 4.5;

/// Reads a little-endian NumPy .npy array of u1/b1/u2 values (C order); returns the shape
/// and the values widened to u16.
fn read_npy_u16(path: &Path) -> io::Result<(Vec<usize>, Vec<u16>)> {
    let b = fs::read(path)?;
    if b.len() < 10 || &b[..6] != b"\x93NUMPY" {
        return Err(io_err(format!("{} is not an .npy file", path.display())));
    }
    let (hlen, off) = if b[6] == 1 {
        (u16::from_le_bytes([b[8], b[9]]) as usize, 10)
    } else {
        (u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize, 12)
    };
    let header = String::from_utf8_lossy(&b[off..off + hlen]).to_string();
    if header.contains("'fortran_order': True") {
        return Err(io_err(format!("{}: Fortran order", path.display())));
    }
    let shape: Vec<usize> = header
        .split("'shape':")
        .nth(1)
        .and_then(|s| s.split(')').next())
        .map(|s| {
            s.trim_start_matches([' ', '('])
                .split(',')
                .filter_map(|x| x.trim().parse().ok())
                .collect()
        })
        .unwrap_or_default();
    let data = &b[off + hlen..];
    let vals: Vec<u16> = if header.contains("'<u2'") {
        data.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    } else if header.contains("'|u1'") || header.contains("'|b1'") {
        data.iter().map(|&x| x as u16).collect()
    } else {
        return Err(io_err(format!("{}: unsupported dtype", path.display())));
    };
    if vals.len() != shape.iter().product::<usize>() {
        return Err(io_err(format!("{}: size mismatch", path.display())));
    }
    Ok((shape, vals))
}

impl Vision {
    fn load(nmf: &Path, vision: &Value) -> io::Result<Vision> {
        let mut v = Vision {
            fovy_deg: num(&vision["fovy_per_eye"]).unwrap_or(157.0),
            raw_rows: num(&vision["raw_img_height_px"]).unwrap_or(512.0) as usize,
            raw_cols: num(&vision["raw_img_width_px"]).unwrap_or(450.0) as usize,
            fisheye_k: num(&vision["fisheye_distortion_coefficient"]).unwrap_or(3.8),
            fisheye_zoom: num(&vision["fisheye_zoom"]).unwrap_or(2.72),
            ..Vision::default()
        };
        if let Some(m) = vision["sensors"].as_mapping() {
            for (k, s) in m {
                let name = k.as_str().unwrap_or_default().to_string();
                let parent = s["parent"].as_str().unwrap_or_default().to_string();
                let p = nums(&s["rel_pos"]);
                let e = nums(&s["orientation"]);
                if p.len() == 3 && e.len() == 3 {
                    v.sensors
                        .push((name, parent, [p[0], p[1], p[2]], [e[0], e[1], e[2]]));
                }
            }
        }
        let (shape, ids) = read_npy_u16(&nmf.join("vision/ommatidia_id_map.npy"))?;
        if shape != [v.raw_rows, v.raw_cols] {
            return Err(io_err(format!(
                "ommatidia_id_map shape {shape:?} != {} x {}",
                v.raw_rows, v.raw_cols
            )));
        }
        v.id_map = ids;
        let (_, pale) = read_npy_u16(&nmf.join("vision/pale_mask.npy"))?;
        v.pale = pale.iter().map(|&x| x != 0).collect();
        Ok(v)
    }

    /// Rotation of a MuJoCo camera given by `euler` (the NeuroMechFly compiler uses
    /// eulerseq XYZ: extrinsic, R = Rz Ry Rx; mujoco_globals.yaml), composed with the
    /// MuJoCo -> Webots camera axes (MuJoCo looks along -z with +y up; Webots along +x with
    /// +z up and +y left).
    pub fn camera_rotation(euler: V3) -> M3 {
        let r_mj = mmul(
            &mmul(
                &rot([0.0, 0.0, 1.0], euler[2]),
                &rot([0.0, 1.0, 0.0], euler[1]),
            ),
            &rot([1.0, 0.0, 0.0], euler[0]),
        );
        mmul(
            &r_mj,
            &from_cols([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        )
    }

    /// Webots horizontal field of view of the eye camera (the MuJoCo camera's fovy is
    /// vertical; the aspect ratio is kept).
    pub fn fov_h(&self) -> f64 {
        2.0 * ((0.5 * self.fovy_deg * DEG).tan() * self.raw_cols as f64 / self.raw_rows as f64)
            .atan()
    }

    /// flygym's fisheye lookup (Retina._make_fisheye_lookup): corrected-image pixel
    /// (row, col) -> raw camera image coordinate (row, col).
    pub fn fisheye_src(&self, row: f64, col: f64) -> (f64, f64) {
        let (h, w) = (self.raw_rows as f64, self.raw_cols as f64);
        let nr = ((2.0 * row - h) / h) / self.fisheye_zoom;
        let nc = ((2.0 * col - w) / w) / self.fisheye_zoom;
        let den = 1.0 - self.fisheye_k * (nr * nr + nc * nc) + 1e-6;
        (((nr / den + 1.0) * h) / 2.0, ((nc / den + 1.0) * w) / 2.0)
    }

    /// Unit view direction in the Webots camera frame of a raw camera image coordinate
    /// (pixel centres at index + 0.5; MuJoCo image row 0 is the top).
    pub fn raw_dir(&self, row: f64, col: f64) -> V3 {
        let f = 0.5 * self.raw_rows as f64 / (0.5 * self.fovy_deg * DEG).tan();
        let x = (col + 0.5 - 0.5 * self.raw_cols as f64) / f;
        let y = -(row + 0.5 - 0.5 * self.raw_rows as f64) / f;
        // MuJoCo (x right, y up, -z forward) -> Webots (forward, left, up)
        normalize([1.0, -x, y])
    }

    /// Optical axis of each ommatidium in the Webots camera frame: the mean view direction
    /// of the raw-image points its corrected-image pixels sample (the same for both eyes;
    /// each eye's camera pose places it). Also the pixel count per ommatidium.
    pub fn ommatidia(&self) -> Vec<(V3, usize)> {
        let n = self.pale.len();
        let mut acc = vec![([0.0; 3], 0usize); n];
        for r in 0..self.raw_rows {
            for c in 0..self.raw_cols {
                let id = self.id_map[r * self.raw_cols + c] as usize;
                if id == 0 || id > n {
                    continue;
                }
                let (sr, sc) = self.fisheye_src(r as f64, c as f64);
                let e = &mut acc[id - 1];
                e.0 = add(e.0, self.raw_dir(sr, sc));
                e.1 += 1;
            }
        }
        acc.into_iter().map(|(d, k)| (normalize(d), k)).collect()
    }
}

impl Assets {
    pub fn load(checkout: &Path) -> io::Result<Assets> {
        let model = checkout.join("src/flygym/assets/model");
        let nmf = model.join("neuromechfly");
        let read_yaml = |p: PathBuf| -> io::Result<Value> {
            let s = fs::read_to_string(&p)?;
            serde_yaml::from_str(&s).map_err(|e| io_err(format!("{}: {e}", p.display())))
        };
        let source_commit = fs::read_to_string(checkout.join("SOURCE_COMMIT"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".into());

        let mut rig = HashMap::new();
        if let Value::Mapping(m) = read_yaml(nmf.join("rigging.yaml"))? {
            for (k, v) in m {
                let (Some(name), Value::Mapping(_)) = (k.as_str(), &v) else {
                    continue;
                };
                let p = nums(&v["pos"]);
                let q = nums(&v["quat"]);
                if p.len() != 3 || q.len() != 4 {
                    continue;
                }
                rig.insert(
                    name.to_string(),
                    RigBody {
                        pos: [p[0], p[1], p[2]],
                        quat: [q[0], q[1], q[2], q[3]],
                        mass: num(&v["mass"]).unwrap_or(0.0),
                    },
                );
            }
        }

        let angles = |v: &Value| -> HashMap<String, f64> {
            let unit = if v["angle_unit"].as_str() == Some("radian") {
                1.0
            } else {
                DEG
            };
            let mut out = HashMap::new();
            if let Value::Mapping(m) = &v["joint_angles"] {
                for (k, x) in m {
                    if let (Some(k), Some(x)) = (k.as_str(), num(x)) {
                        out.insert(k.to_string(), x * unit);
                    }
                }
            }
            out
        };
        let ypr = read_yaml(nmf.join("pose/neutral/yaw_pitch_roll.yaml"))?;
        let order: Vec<&str> = ypr["axis_order"]
            .as_sequence()
            .map(|s| s.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        if order != ["yaw", "pitch", "roll"] {
            return Err(io_err(format!("unexpected neutral axis order {order:?}")));
        }
        let neutral = angles(&ypr);
        let manual = angles(&read_yaml(nmf.join("pose/_manual_specs/neutral.yaml"))?);

        let fbj = read_yaml(model.join("flybody/joints.yaml"))?;
        let mut fb_params = HashMap::new();
        if let Value::Mapping(m) = &fbj["params"] {
            for (_, g) in m {
                let (Some(k), Some(c)) = (num(&g["stiffness"]), num(&g["damping"])) else {
                    continue;
                };
                for n in g["apply_to"].as_sequence().into_iter().flatten() {
                    if let Some(n) = n.as_str() {
                        fb_params.insert(n.to_string(), (k, c));
                    }
                }
            }
        }
        let mut fb_ranges = HashMap::new();
        if let Value::Mapping(m) = &fbj["ranges"] {
            for (k, v) in m {
                let r = nums(&v["range"]);
                if let (Some(k), 2) = (k.as_str(), r.len()) {
                    fb_ranges.insert(k.to_string(), (r[0], r[1]));
                }
            }
        }
        let fb_src = fs::read_to_string(model.join("flybody/fruitfly.xml"))?;
        let fb_xml = mjcf::joints(&fb_src);
        let fb_body_rot = mjcf::body_rots(&fb_src);
        let msk_src = fs::read_to_string(
            model.join("musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml"),
        )?;
        let msk = mjcf::joints(&msk_src)
            .into_iter()
            .filter_map(|j| j.range.map(|r| (j.name, r)))
            .collect();

        let mut colors = HashMap::new();
        if let Value::Mapping(m) = read_yaml(nmf.join("visuals.yaml"))? {
            for (k, v) in m {
                let Some(k) = k.as_str() else { continue };
                let rgba = nums(&v["material"]["rgba"]);
                let rgb1 = nums(&v["texture"]["rgb1"]);
                let a = rgba.get(3).copied().unwrap_or(1.0);
                let c = if rgb1.len() == 3 {
                    [rgb1[0], rgb1[1], rgb1[2], a]
                } else if rgba.len() == 4 {
                    [rgba[0], rgba[1], rgba[2], a]
                } else {
                    continue;
                };
                colors.insert(k.to_string(), c);
            }
        }
        let vision = read_yaml(nmf.join("vision.yaml"))?;
        let n_ommatidia = num(&vision["num_ommatidia_per_eye"]).unwrap_or(721.0) as usize;
        let vision = Vision::load(&nmf, &vision)?;
        if vision.pale.len() != n_ommatidia {
            return Err(io_err(format!(
                "pale_mask has {} ommatidia, vision.yaml {n_ommatidia}",
                vision.pale.len()
            )));
        }
        Ok(Assets {
            model,
            source_commit,
            rig,
            neutral,
            manual,
            fb_params,
            fb_ranges,
            fb_xml,
            fb_body_rot,
            msk,
            colors,
            n_ommatidia,
            vision,
        })
    }

    fn body(&self, name: &str) -> io::Result<&RigBody> {
        self.rig
            .get(name)
            .ok_or_else(|| io_err(format!("rigging.yaml has no body {name}")))
    }

    fn mesh(&self, name: &str) -> io::Result<Mesh> {
        read_stl(
            &self
                .model
                .join("neuromechfly/meshes/simplified_max2000faces")
                .join(format!("{name}.stl")),
        )
    }

    fn angle(&self, key: &str) -> f64 {
        self.neutral.get(key).copied().unwrap_or(0.0)
    }

    /// Manual neutral rotation (roll-pitch-yaw order, intrinsic), with the right side's
    /// roll and yaw axes flipped as in flygym.
    fn manual_rot(&self, prefix: &str, right: bool) -> M3 {
        let s = if right { -1.0 } else { 1.0 };
        let g = |ax: &str| {
            self.manual
                .get(&format!("{prefix}-{ax}"))
                .copied()
                .unwrap_or(0.0)
        };
        mmul(
            &mmul(
                &rot([0.0, 0.0, s], g("roll")),
                &rot([0.0, 1.0, 0.0], g("pitch")),
            ),
            &rot([s, 0.0, 0.0], g("yaw")),
        )
    }

    fn color(&self, set: &str, fallback: [f64; 4]) -> [f64; 4] {
        self.colors.get(set).copied().unwrap_or(fallback)
    }

    /// flybody joint axis in the flybody thorax frame and its range.
    fn fb_axis(&self, joint: &str) -> Option<(V3, (f64, f64))> {
        let j = self.fb_xml.iter().find(|j| j.name == joint)?;
        let rt = self
            .fb_body_rot
            .get("thorax")
            .copied()
            .unwrap_or_else(ident);
        Some((mvec(&transpose(&rt), j.axis_root), j.range?))
    }
}

/// Mass properties: mass (g), centre of mass (mm) and inertia about it (g mm^2).
#[derive(Clone, Copy, Debug)]
pub struct Inertial {
    pub m: f64,
    pub c: V3,
    pub i: M3,
}

impl Inertial {
    pub fn zero() -> Inertial {
        Inertial {
            m: 0.0,
            c: [0.0; 3],
            i: [[0.0; 3]; 3],
        }
    }
    pub fn from_mesh(mesh: &Mesh, mass: f64) -> Inertial {
        let mp = mesh.mass_props();
        Inertial {
            m: mass,
            c: mp.com,
            i: mscale(&mp.inertia, mass / mp.vol.max(1e-18)),
        }
    }
    pub fn sphere(c: V3, r: f64, m: f64) -> Inertial {
        let k = 0.4 * m * r * r;
        Inertial {
            m,
            c,
            i: [[k, 0.0, 0.0], [0.0, k, 0.0], [0.0, 0.0, k]],
        }
    }
    pub fn transformed(&self, p: &Pose) -> Inertial {
        Inertial {
            m: self.m,
            c: p.apply(self.c),
            i: mmul(&mmul(&p.r, &self.i), &transpose(&p.r)),
        }
    }
    pub fn scaled(&self, f: f64) -> Inertial {
        Inertial {
            m: self.m * f,
            c: self.c,
            i: mscale(&self.i, f),
        }
    }
    pub fn add(&self, o: &Inertial) -> Inertial {
        let m = self.m + o.m;
        if m <= 0.0 {
            return Inertial::zero();
        }
        let c = scale(add(scale(self.c, self.m), scale(o.c, o.m)), 1.0 / m);
        let shift = |i: &M3, mm: f64, d: V3| -> M3 {
            let d2 = dot(d, d);
            let mut r = *i;
            for a in 0..3 {
                for b in 0..3 {
                    r[a][b] += mm * (if a == b { d2 } else { 0.0 } - d[a] * d[b]);
                }
            }
            r
        };
        Inertial {
            m,
            c,
            i: madd(
                &shift(&self.i, self.m, sub(self.c, c)),
                &shift(&o.i, o.m, sub(o.c, c)),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Geom {
    Capsule(Capsule),
    Sphere { c: V3, r: f64 },
}

#[derive(Clone, Debug)]
pub struct Visual {
    pub file: String,
    pub app: String,
}

/// One rotational degree of freedom.
#[derive(Clone, Debug)]
pub struct Dof {
    /// Motor name; `None` for a passive joint.
    pub motor: Option<String>,
    pub sensor: String,
    /// Axis in the parent part frame (zero configuration).
    pub axis: V3,
    /// Neutral angle (rad), the joint's initial position; zero is the rig pose.
    pub pos: f64,
    pub lo: f64,
    pub hi: f64,
    pub range_src: String,
    /// Passive stiffness (1e-9 N m/rad) and damping (1e-9 N m s/rad), real fly units.
    pub k: f64,
    pub c: f64,
    /// Peak motor torque (N m) and speed (rad/s), real fly units.
    pub tau: f64,
    pub vmax: f64,
}

#[derive(Clone, Debug)]
pub enum Joint {
    Hinge { anchor: V3, d: Dof },
    Hinge2 { anchor: V3, d1: Dof, d2: Dof },
}

impl Joint {
    pub fn dofs(&self) -> Vec<&Dof> {
        match self {
            Joint::Hinge { d, .. } => vec![d],
            Joint::Hinge2 { d1, d2, .. } => vec![d1, d2],
        }
    }
}

/// A Webots solid: the robot root or a joint's endPoint.
#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    /// Pose in the parent part frame at the neutral joint positions (mm).
    pub pose: Pose,
    pub joint: Option<Joint>,
    /// False for kinematic (physics-less) solids such as the wing hinge chain.
    pub physics: bool,
    pub inertial: Inertial,
    pub geoms: Vec<Geom>,
    pub visuals: Vec<Visual>,
    pub children: Vec<Part>,
    /// TouchSensor device name: the solid is written as a TouchSensor (the labellar lobes).
    pub touch: Option<String>,
    /// Gustatory sensillum sites carried by this solid (part frame at neutral).
    pub sites: Vec<Site>,
    /// Eye cameras carried by this solid (the head).
    pub cameras: Vec<EyeCam>,
}

/// A gustatory sensillum site: a named point (or, for the wing margin, a segment) on a
/// solid, with the sensillum count and GRN classes of the taste evidence record
/// (docs/research/drosophila-taste-feeding-2026-12-14/gustatory_sensilla.csv).
#[derive(Clone, Debug)]
pub struct Site {
    pub name: String,
    /// Position in the part frame (mm); for a segment site, its start.
    pub pos: V3,
    /// End of a segment site (mm), `None` for a point site.
    pub end: Option<V3>,
    pub organ: &'static str,
    pub sensilla: u32,
    pub grns_per_sensillum: &'static str,
    pub grn_classes: &'static str,
    pub confidence: &'static str,
    pub source: &'static str,
}

/// Body variant. The male (D4) is the female body made Froude-similar at the published
/// male/female length ratio, with the male colour pattern, sex combs and terminalia (D30).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sex {
    Female,
    Male,
}

/// Male/female body length ratio (D30): mean of the thorax-length (0.87, David et al. 2003)
/// and wing-size (0.890, Houle et al. 2017) ratios; its cube (0.681) matches the wet-mass
/// ratio 0.67 (Liao et al. 2020).
pub const MALE_LENGTH_RATIO: f64 = 0.88;

impl Part {
    fn new(name: &str, pose: Pose) -> Part {
        Part {
            name: name.to_string(),
            pose,
            joint: None,
            physics: true,
            inertial: Inertial::zero(),
            geoms: Vec::new(),
            visuals: Vec::new(),
            children: Vec::new(),
            touch: None,
            sites: Vec::new(),
            cameras: Vec::new(),
        }
    }
    pub fn walk<'a>(&'a self, world: Pose, out: &mut Vec<(&'a Part, Pose)>) {
        let w = world.mul(&self.pose);
        out.push((self, w));
        for c in &self.children {
            c.walk(w, out);
        }
    }
}

#[derive(Clone, Debug)]
pub struct App {
    pub key: String,
    pub color: [f64; 3],
    pub tex: Option<String>,
    pub normal: Option<String>,
    pub roughness: f64,
}

/// Wing outline: span of the base and tip from the hinge (mm) and (span, chord) strips (mm).
pub type WingOutline = (f64, f64, Vec<(f64, f64)>);

/// A convex-hull chain of (span, chord) points.
type Hull = Vec<(f64, f64)>;

#[derive(Default)]
pub struct Out {
    pub meshes: Vec<(String, Mesh, String)>,
    pub textures: Vec<(String, Img, bool)>,
    pub apps: Vec<App>,
    pub notes: Vec<String>,
    /// Left wing outline for the aerodynamic model: span coordinates of the base and tip
    /// from the hinge (mm) and (span, chord) strips (mm).
    pub wing: Option<WingOutline>,
}

impl Out {
    fn mesh(&mut self, file: &str, m: Mesh, provenance: &str) -> Visual {
        self.meshes
            .push((format!("{file}.obj"), m, provenance.to_string()));
        Visual {
            file: format!("{file}.obj"),
            app: String::new(),
        }
    }
    fn vis(&mut self, file: &str, m: Mesh, provenance: &str, app: &str) -> Visual {
        let mut v = self.mesh(file, m, provenance);
        v.app = app.to_string();
        v
    }
    fn app(&mut self, key: &str, color: [f64; 3], tex: Option<&str>, normal: Option<&str>, r: f64) {
        self.apps.push(App {
            key: key.to_string(),
            color,
            tex: tex.map(|s| s.to_string()),
            normal: normal.map(|s| s.to_string()),
            roughness: r,
        });
    }
}

/// Real-unit motor ratings (N m, rad/s). Order-of-magnitude estimates from the fly's weight
/// moment (about 1e-5 N x 1 mm = 1e-8 N m); see the ExecPlan decision log.
fn rating(kind: &str) -> (f64, f64) {
    match kind {
        "thc" | "ctr" => (3e-8, 60.0),
        "fti" => (2e-8, 60.0),
        "tita" => (5e-9, 60.0),
        "neck" => (1e-8, 30.0),
        "abdomen" => (2e-8, 10.0),
        "wing" => (1e-8, 1000.0),
        // flybody's head actuator range (0.1 g cm^2 s^-2 = 1e-8 N m), also for the lobes:
        // flybody's own labrum actuator (1e-9 N m) cannot open a lobe past 0.33 rad against
        // the lobe's spring (D27)
        "proboscis" => (1e-8, 30.0),
        _ => (0.0, 0.0),
    }
}

/// Keeps the range inside Webots' (-pi, pi) stop window and the neutral angle inside it.
fn fit_range(lo: f64, hi: f64, n: f64, src: &str) -> (f64, f64, String) {
    let lim = PI - 0.02;
    let (mut lo, mut hi) = (lo.max(-lim), hi.min(lim));
    let m = 0.05;
    let mut src = src.to_string();
    if n - lo < m {
        lo = (n - m).max(-lim);
        src.push_str(", widened to hold the neutral angle");
    }
    if hi - n < m {
        hi = (n + m).min(lim);
        src.push_str(", widened to hold the neutral angle");
    }
    (lo, hi, src)
}

#[allow(clippy::too_many_arguments)]
fn dof(
    motor: Option<String>,
    sensor: String,
    axis: V3,
    pos: f64,
    range: (f64, f64, String),
    kc: (f64, f64),
    kind: &str,
) -> Dof {
    let (tau, vmax) = if motor.is_some() {
        rating(kind)
    } else {
        (0.0, 0.0)
    };
    Dof {
        motor,
        sensor,
        axis,
        pos,
        lo: range.0,
        hi: range.1,
        range_src: range.2,
        k: kc.0,
        c: kc.1,
        tau,
        vmax,
    }
}

fn motor(name: &str) -> (Option<String>, String) {
    (Some(name.to_string()), format!("{name}_sensor"))
}

/// Provenance of procedurally generated meshes (MIT; see main.rs).
pub const PROC_PROV: &str = "Procedurally generated by tools/drosophila-body (original work).";

/// Builds the whole body. Returns the root part (thorax / Robot). The male shares every
/// mesh with the female except the files suffixed `_male`; `scale_tree` then applies the
/// male/female length ratio (D30).
pub fn build(a: &Assets, out: &mut Out, sex: Sex) -> io::Result<Part> {
    let prov_nmf = format!(
        "Derived from NeuroMechFly v2 (flygym {}) mesh(es); converted from STL to OBJ,\n\
         re-posed to the neutral pose, merged per rigid body and UV-mapped by masterkiga, 2026.",
        a.source_commit
    );
    let prov_own = PROC_PROV;
    textures_and_apps(a, out, sex);

    let thorax_rig = a.body("c_thorax")?;
    let mut root = Part::new("thorax", Pose::ident());
    // thorax cuticle
    let th = a.mesh("c_thorax")?;
    let mut inert = Inertial::from_mesh(&th, thorax_rig.mass);
    let (lo, hi) = th.bbox();
    root.geoms.push(Geom::Capsule(th.fit_capsule(0.75)));
    // visual: the source rebuilt without its fins and slivers (mass and collider above)
    let mut thv = th.remeshed(REMESH_TRUNK, REMESH_SMOOTH);
    thv.set_uv_planar([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
    let bristles = thorax_bristles(&thv, lo, hi);
    out.notes.push(format!(
        "remeshed thorax visual: {} -> {} faces",
        th.f.len(),
        thv.f.len()
    ));
    root.visuals
        .push(out.vis("thorax", thv, &prov_nmf, "THORAX"));
    root.visuals
        .push(out.vis("thorax_bristles", bristles, prov_own, "BRISTLE"));
    // halteres (rigid, with the manual neutral angles)
    let mut halteres = Mesh::default();
    for right in [false, true] {
        let code = if right { "r" } else { "l" };
        let b = a.body(&format!("{code}_haltere"))?;
        let mut m = a.mesh("l_haltere")?;
        if right {
            m = m.mirrored_y();
        }
        let pose = Pose::new(
            mmul(&b.pose().r, &a.manual_rot("c_thorax-l_haltere", right)),
            b.pos,
        );
        inert = inert.add(&Inertial::from_mesh(&m, b.mass).transformed(&pose));
        halteres.append(&m.transformed(&pose));
    }
    root.visuals
        .push(out.vis("halteres", halteres, &prov_nmf, "HALTERE"));
    // wings: kinematic hinge chains; their mass is lumped into the thorax (decision D2).
    // Folded rest pose: the right wing on the abdomen, the left wing over it.
    let mut top = body_top(a)?;
    let mut chains = Vec::new();
    for right in [true, false] {
        let (chain, wi) = wing(a, right, out, &prov_nmf, &mut top, sex)?;
        inert = inert.add(&wi);
        chains.push(chain);
    }
    chains.reverse();
    root.children.extend(chains);
    root.inertial = inert;
    root.children
        .push(neck_and_head(a, out, &prov_nmf, prov_own)?);
    root.children.push(abdomen(a, out, &prov_nmf, sex)?);
    for leg in ["lf", "lm", "lh", "rf", "rm", "rh"] {
        root.children
            .push(leg_chain(a, leg, out, &prov_nmf, prov_own, sex)?);
    }
    Ok(root)
}

/// Visual-only remeshing budgets (triangles) and Taubin smoothing passes.
const REMESH_TRUNK: usize = 5000;
const REMESH_SEGMENT: usize = 2000;
const REMESH_SMOOTH: usize = 6;

fn textures_and_apps(a: &Assets, out: &mut Out, sex: Sex) {
    // Palette (M1b review): visuals.yaml hues moved toward a resting female D. melanogaster.
    // Head and thorax yellowish-brown rather than orange (the scutum duller and browner),
    // legs pale tan, abdomen warm yellow-tan with black posterior tergite bands; the eyes
    // keep the visuals.yaml brick red.
    let ar = a.color("arista", [0.26, 0.2, 0.16, 1.0]);
    let rgb = |c: [f64; 4]| [c[0], c[1], c[2]];
    let thorax_c = [0.64, 0.50, 0.31, 1.0];
    let head_c = [0.68, 0.53, 0.31, 1.0];
    // the eye texture is filled in by `neck_and_head` once the eye extent is known
    out.app(
        "EYE",
        [1.0, 1.0, 1.0],
        Some("eye.png"),
        Some("eye_normal.png"),
        0.3,
    );
    out.textures.push((
        "thorax.png".into(),
        texture::thorax(512, thorax_c, 11),
        false,
    ));
    out.app("THORAX", [1.0, 1.0, 1.0], Some("thorax.png"), None, 0.5);
    out.textures
        .push(("head.png".into(), texture::head(512, head_c, 12), false));
    out.app("HEAD", [1.0, 1.0, 1.0], Some("head.png"), None, 0.45);
    out.app("ANTENNA", [0.66, 0.52, 0.32], None, None, 0.55);
    out.app("PROBOSCIS", [0.72, 0.60, 0.42], None, None, 0.55);
    out.app("LABELLUM", [0.80, 0.70, 0.52], None, None, 0.5);
    out.app("ARISTA", rgb(ar), None, None, 0.5);
    // ocellus lens colour from the flybody head material; the triangle dark, matte cuticle
    out.app("OCELLUS", [0.128, 0.049, 0.015], None, None, 0.08);
    out.app("OCELLAR_TRIANGLE", [0.15, 0.10, 0.065], None, None, 0.55);
    out.app("BRISTLE", [0.07, 0.05, 0.035], None, None, 0.4);
    out.app("LEG_HAIR", [0.20, 0.14, 0.09], None, None, 0.5);
    out.app("HALTERE", [0.82, 0.74, 0.55], None, None, 0.4);
    // abdomen: female pattern, black bands on the posterior margin of each tergite
    let tan = [0.78, 0.61, 0.36, 1.0];
    let band = [0.10, 0.07, 0.045, 1.0];
    out.textures.push((
        "abdomen.png".into(),
        texture::abdomen(512, tan, band, 0.40, 0.0, 21),
        false,
    ));
    out.textures.push((
        "abdomen_tip.png".into(),
        texture::abdomen(512, tan, band, 0.55, 0.22, 22),
        false,
    ));
    out.app("ABDOMEN", [1.0, 1.0, 1.0], Some("abdomen.png"), None, 0.5);
    out.app(
        "ABDOMEN_TIP",
        [1.0, 1.0, 1.0],
        Some("abdomen_tip.png"),
        None,
        0.5,
    );
    if sex == Sex::Male {
        // male tergites A5 and A6 uniformly melanised (Camino et al. 2015; Foronda et al.
        // 2012), the terminalia dark brown, the sex-comb teeth heavily melanised (Kopp 2011)
        out.app("ABDOMEN_DARK", [0.085, 0.06, 0.04], None, None, 0.45);
        out.app("GENITALIA", [0.30, 0.17, 0.08], None, None, 0.4);
        out.app("SEX_COMB", [0.035, 0.022, 0.014], None, None, 0.3);
    }
    for (key, c, seed) in [
        ("COXA", [0.80, 0.68, 0.47, 1.0], 31u64),
        ("FEMUR", [0.82, 0.70, 0.49, 1.0], 32),
        ("TIBIA", [0.84, 0.72, 0.51, 1.0], 33),
        ("TARSUS", [0.80, 0.67, 0.45, 1.0], 34),
    ] {
        let file = format!("leg_{}.png", key.to_lowercase());
        let distal = [c[0] * 0.84, c[1] * 0.80, c[2] * 0.76, 1.0];
        out.textures
            .push((file.clone(), texture::leg(256, 128, c, distal, seed), false));
        out.app(key, [1.0, 1.0, 1.0], Some(&file), None, 0.5);
    }
    out.app("CLAW", [0.06, 0.04, 0.03], None, None, 0.3);
    out.app("PULVILLUS", [0.86, 0.80, 0.64], None, None, 0.6);
    // glassy wings: low roughness for a sheen; the tint and veins are in the texture
    let wing_tex = match sex {
        Sex::Female => "wing.png",
        Sex::Male => "wing_male.png",
    };
    out.app("WING", [1.0, 1.0, 1.0], Some(wing_tex), None, 0.08);
}

/// Point on the top surface of `m` at bbox fractions (fx from the anterior end, fy of the
/// half-width, signed), with its upward normal.
fn top_point(m: &Mesh, lo: V3, hi: V3, fx: f64, fy: f64) -> Option<(V3, V3)> {
    let x = hi[0] - fx * (hi[0] - lo[0]);
    let cy = 0.5 * (lo[1] + hi[1]);
    let y = cy + fy * 0.5 * (hi[1] - lo[1]);
    m.ray_down(x, y)
}

/// Thoracic macrochaetae, mirrored left/right: 2 humerals, 2 notopleurals, 2 supra-alars,
/// 2 post-alars, 2 dorsocentrals and 2 scutellars per side. Lengths are fractions of the
/// thorax length (0.28-0.45); each bristle leaves the cuticle at a low angle and curves back.
fn thorax_bristles(th: &Mesh, lo: V3, hi: V3) -> Mesh {
    let tl = hi[0] - lo[0];
    // (fx from the anterior end, fy of the half-width, length / thorax length)
    let sites: [(f64, f64, f64); 12] = [
        (0.10, 0.78, 0.28), // anterior humeral
        (0.15, 0.86, 0.28), // posterior humeral
        (0.26, 0.86, 0.30), // anterior notopleural
        (0.34, 0.88, 0.30), // posterior notopleural
        (0.42, 0.70, 0.32), // anterior supra-alar
        (0.53, 0.74, 0.34), // posterior supra-alar
        (0.66, 0.66, 0.34), // anterior post-alar
        (0.74, 0.54, 0.36), // posterior post-alar
        (0.44, 0.26, 0.36), // anterior dorsocentral
        (0.62, 0.27, 0.40), // posterior dorsocentral
        (0.84, 0.30, 0.40), // anterior (basal) scutellar
        (0.93, 0.12, 0.45), // posterior (apical) scutellar
    ];
    let mut m = Mesh::default();
    for &(fx, fy, frac) in &sites {
        for s in [1.0, -1.0] {
            // lateral sites can fall outside the narrower parts of the notum: step inward
            let hit = (0..8).find_map(|k| top_point(th, lo, hi, fx, (fy - 0.05 * k as f64) * s));
            if let Some((p, n)) = hit {
                let lat = [0.0, s * 0.18, 0.0];
                let d0 = normalize(add(add(scale(n, 0.45), [-0.9, 0.0, 0.0]), lat));
                let d1 = normalize(add(add(scale(n, -0.05), [-1.0, 0.0, -0.15]), lat));
                m.append(&curved_hair(
                    sub(p, scale(n, 0.004)),
                    d0,
                    d1,
                    frac * tl,
                    0.0055,
                    5,
                ));
            }
        }
    }
    m
}

/// Proboscis rest pose (retracted, D26): the rostrum drawn up into the head by
/// `PROBOSCIS_LIFT` mm and retracted to `PROBOSCIS_ROSTRUM` rad, the haustellum flexed to
/// `PROBOSCIS_HAUSTELLUM` rad against it. These were the M1b visual rest pose; they are now
/// the joint neutral angles (positive = protraction / extension).
const PROBOSCIS_LIFT: f64 = 0.20;
const PROBOSCIS_ROSTRUM: f64 = -0.15;
const PROBOSCIS_HAUSTELLUM: f64 = -0.55;
/// Extra retraction range (rad) below flybody's rostrum and haustellum stops (D33): flybody's
/// stops sit 0.05 and 0.15 rad from the retracted rest pose, but MN2V alone retracts the
/// rostrum 5 deg (0.087 rad) from rest (McKellar et al. 2020).
const PROBOSCIS_RETRACTION_EXTRA: f64 = 0.10;
/// Share of the labellum mass on the labellar base (the pitch link); the lobes share the
/// rest equally (D28).
const LABELLUM_BASE_SHARE: f64 = 0.2;
/// Lateral offset (mm) of each lobe hinge from the midline (flybody labrum origins).
const LOBE_HINGE_Y: f64 = 0.026;
/// Haustellum shaft half-widths (mm), lateral and dorsoventral: an estimate (D28); the
/// NeuroMechFly haustellum mesh has no shaft volume, only a midline fin.
const HAUSTELLUM_HALF_WIDTH: (f64, f64) = (0.085, 0.07);

/// Point site helper.
#[allow(clippy::too_many_arguments)]
fn site(
    name: String,
    pos: V3,
    organ: &'static str,
    sensilla: u32,
    grns: &'static str,
    classes: &'static str,
    confidence: &'static str,
    source: &'static str,
) -> Site {
    Site {
        name,
        pos,
        end: None,
        organ,
        sensilla,
        grns_per_sensillum: grns,
        grn_classes: classes,
        confidence,
        source,
    }
}

const SRC_LAB: &str = "Weiss et al. 2011 Neuron doi:10.1016/j.neuron.2011.01.001; Jaeger et al. 2018 eLife doi:10.7554/eLife.37167";
const SRC_PEG: &str = "Vosshall & Stocker 2007 Annu Rev Neurosci doi:10.1146/annurev.neuro.30.051606.094306; Shanbhag et al. 2001 Cell Tissue Res doi:10.1007/s004410100388";
const SRC_PHX: &str = "Chen & Dahanukar 2017 Cell Rep doi:10.1016/j.celrep.2017.11.041";
const SRC_LEG: &str = "Ling et al. 2014 J Neurosci doi:10.1523/JNEUROSCI.0649-14.2014";
const SRC_WING: &str = "Vosshall & Stocker 2007 Annu Rev Neurosci doi:10.1146/annurev.neuro.30.051606.094306; He et al. 2019 PLoS Biol doi:10.1371/journal.pbio.2006619";
const SRC_OVI: &str = "Vosshall & Stocker 2007 Annu Rev Neurosci doi:10.1146/annurev.neuro.30.051606.094306 (about 10 poorly characterised sensilla)";

/// Nearest mesh vertex to `p` (snaps a site onto the cuticle).
fn snap(m: &Mesh, p: V3) -> V3 {
    m.v.iter()
        .copied()
        .fold((f64::INFINITY, p), |(d, b), q| {
            let e = norm(sub(q, p));
            if e < d {
                (e, q)
            } else {
                (d, b)
            }
        })
        .1
}

/// The jointed proboscis (D26): rostrum (pitch) -> haustellum (yaw, pitch) -> labellum
/// (pitch) -> two labellar lobes (opening hinges), the lobes being TouchSensors. Joint axes
/// and ranges from flybody (packaged in flygym), segment masses from the NeuroMechFly rig.
/// Returns the rostrum part (a child of the head).
fn proboscis(a: &Assets, out: &mut Out, prov: &str) -> io::Result<Part> {
    let rb = a.body("c_rostrum")?;
    let hb = a.body("c_haustellum")?;
    let rm = a.mesh("c_rostrum")?;
    let hm = a.mesh("c_haustellum")?;
    let rng = |our: V3, fb: &str, n: f64| -> (f64, f64, String) {
        match a.fb_axis(fb) {
            Some((ax, r)) => {
                let (lo, hi, how) = map_range(our, ax, r, 1.0);
                fit_range(lo, hi, n, &format!("flybody {fb} ({how})"))
            }
            None => fit_range(n - 0.3, n + 0.3, n, "default +-0.3 rad"),
        }
    };
    // flybody's range with the retraction (lower) stop moved down (D33)
    let retract = |(lo, hi, how): (f64, f64, String)| -> (f64, f64, String) {
        (
            lo - PROBOSCIS_RETRACTION_EXTRA,
            hi,
            format!("{how}; retraction stop -{PROBOSCIS_RETRACTION_EXTRA} rad (D33)"),
        )
    };
    let y: V3 = [0.0, 1.0, 0.0];

    // --- rostrum: hinged to the head at the oral opening; + swings it down and forward
    let ax_r: V3 = [0.0, -1.0, 0.0];
    let anchor_r = add(rb.pos, [0.0, 0.0, PROBOSCIS_LIFT]);
    let mut ros = Part::new(
        "rostrum",
        Pose::new(mmul(&rot(ax_r, PROBOSCIS_ROSTRUM), &rb.pose().r), anchor_r),
    );
    ros.inertial = Inertial::from_mesh(&rm, rb.mass);
    ros.geoms.push(Geom::Capsule(rm.fit_capsule(0.75)));
    ros.visuals
        .push(out.vis("rostrum", rm.remeshed(1400, 5), prov, "PROBOSCIS"));
    let (m, s) = motor("rostrum_pitch");
    ros.joint = Some(Joint::Hinge {
        anchor: anchor_r,
        d: dof(
            m,
            s,
            ax_r,
            PROBOSCIS_ROSTRUM,
            retract(rng(ax_r, "rostrum", PROBOSCIS_ROSTRUM)),
            param(a, "c_head-c_rostrum-pitch"),
            "proboscis",
        ),
    });
    // pharyngeal (cibarial) sense organs in the rostrum (positions approximate, D29)
    for (side, sd) in [("l", 1.0), ("r", -1.0)] {
        ros.sites.push(site(
            format!("pharynx_{side}_VCSO"),
            [-0.12, sd * 0.02, -0.06],
            "pharynx: ventral cibarial sense organ (VCSO)",
            3,
            "8 GRNs in total",
            "sugar Gr43a; water ppk28; Ir76b",
            "medium (sensillum count disagrees: 3 vs 2)",
            SRC_PHX,
        ));
        ros.sites.push(site(
            format!("pharynx_{side}_DCSO"),
            [-0.10, sd * 0.02, 0.03],
            "pharynx: dorsal cibarial sense organ (DCSO)",
            2,
            "3",
            "no Gr-GAL4 expression; Ir76b in 2 of 3",
            "high",
            SRC_PHX,
        ));
    }

    // --- haustellum: the NeuroMechFly mesh is the labellar bulb plus a zero-width midline
    // fin, which the remesh drops; the shaft is a procedural ellipsoid (D28)
    let bulb = hm.remeshed(1100, 5);
    let (blo, bhi) = bulb.bbox();
    let top = |fx: f64| -> V3 {
        let x = blo[0] + fx * (bhi[0] - blo[0]);
        bulb.ray_down(x, 0.01)
            .map(|h| h.0)
            .unwrap_or([x, 0.0, bhi[2]])
    };
    let (p1, p2) = (top(0.2), top(0.8));
    // dorsal junction line of the two lobes (forward and down) and its proximal end L0
    let dl = normalize([p2[0] - p1[0], 0.0, p2[2] - p1[2]]);
    let l0 = {
        let t = (blo[0] - p1[0]) / dl[0];
        [blo[0], 0.0, p1[2] + t * dl[2]]
    };
    let half_len = 0.5 * norm(l0) + 0.03;
    let shaft_frame = from_cols(normalize(l0), y, cross(normalize(l0), y));
    let shaft = ellipsoid(
        [0.0; 3],
        [half_len, HAUSTELLUM_HALF_WIDTH.0, HAUSTELLUM_HALF_WIDTH.1],
        8,
        14,
    )
    .transformed(&Pose::new(shaft_frame, scale(l0, 0.5)));
    let v_shaft = 4.0 / 3.0 * PI * half_len * HAUSTELLUM_HALF_WIDTH.0 * HAUSTELLUM_HALF_WIDTH.1;
    let v_bulb = bulb.mass_props().vol;
    let m_shaft = hb.mass * v_shaft / (v_shaft + v_bulb);
    let m_lab = hb.mass - m_shaft;
    out.notes.push(format!(
        "proboscis: labellar bulb x {:.3}..{:.3} mm, dorsal line ({:.3}, {:.3}, {:.3}), L0 ({:.3}, {:.3}, {:.3}); \
         haustellum mass split shaft {:.2e} g / labellum {:.2e} g by volume",
        blo[0], bhi[0], dl[0], dl[1], dl[2], l0[0], l0[1], l0[2], m_shaft, m_lab
    ));
    let mut hau = Part::new(
        "haustellum",
        Pose::new(mmul(&rot(y, PROBOSCIS_HAUSTELLUM), &hb.pose().r), hb.pos),
    );
    hau.inertial = Inertial::from_mesh(&shaft, m_shaft);
    hau.geoms.push(Geom::Capsule(Capsule {
        center: scale(l0, 0.5),
        axis: normalize(l0),
        radius: 0.065,
        height: norm(l0),
    }));
    hau.visuals
        .push(out.vis("haustellum", shaft, PROC_PROV, "PROBOSCIS"));
    let ax_yaw = a
        .fb_axis("haustellum_abduct")
        .map(|x| normalize(x.0))
        .unwrap_or_else(|| normalize([0.539, 0.0, 0.843]));
    let (m1, s1) = motor("haustellum_yaw");
    let (m2, s2) = motor("haustellum_pitch");
    hau.joint = Some(Joint::Hinge2 {
        anchor: hb.pos,
        d1: dof(
            m1,
            s1,
            ax_yaw,
            0.0,
            rng(ax_yaw, "haustellum_abduct", 0.0),
            param(a, "c_rostrum-c_haustellum-yaw"),
            "proboscis",
        ),
        d2: dof(
            m2,
            s2,
            y,
            PROBOSCIS_HAUSTELLUM,
            retract(rng(y, "haustellum", PROBOSCIS_HAUSTELLUM)),
            param(a, "c_rostrum-c_haustellum-pitch"),
            "proboscis",
        ),
    });
    for (side, sd) in [("l", 1.0), ("r", -1.0)] {
        hau.sites.push(site(
            format!("pharynx_{side}_LSO"),
            [0.55 * l0[0], sd * 0.02, 0.55 * l0[2] + 0.02],
            "pharynx: labral sense organ (LSO)",
            9,
            "#7: 8; #8, #9: 1 each; #1-6 mechanosensory only",
            "sugar Gr43a, Gr61a/Gr64d/Gr64e; water ppk28; bitter Gr66a; Ir76b",
            "high",
            SRC_PHX,
        ));
    }

    // --- labellum: a pitch link at the proximal end of the dorsal line (MN6 extends it)
    let mut lab = Part::new("labellum", Pose::new(ident(), l0));
    lab.inertial = Inertial::from_mesh(&bulb, m_lab * LABELLUM_BASE_SHARE)
        .transformed(&Pose::new(ident(), scale(l0, -1.0)));
    let (m, s) = motor("labellum_pitch");
    lab.joint = Some(Joint::Hinge {
        anchor: l0,
        d: dof(
            m,
            s,
            y,
            0.0,
            fit_range(
                -0.35,
                0.70,
                0.0,
                "estimate: no published haustellum-labellum angle (D27)",
            ),
            param(a, "c_haustellum-l_labrum-pitch"),
            "proboscis",
        ),
    });
    // --- labellar lobes: the bulb split at the midline, each hinged along the dorsal line
    // (+ opens it outward, as flybody's labrum joints); TouchSensors for contact
    for (side, sd) in [("l", 1.0), ("r", -1.0)] {
        let hinge = [0.0, sd * LOBE_HINGE_Y, 0.0];
        let to_lobe = Pose::new(ident(), scale(add(l0, hinge), -1.0));
        let half = hm
            .remeshed_clipped(900, 5, Some((1, 0.0, sd)))
            .transformed(&to_lobe);
        let axis = if sd > 0.0 {
            dl
        } else {
            [-dl[0], dl[1], -dl[2]]
        };
        let mut lobe = Part::new(&format!("labellum_{side}"), Pose::new(ident(), hinge));
        lobe.inertial = Inertial::from_mesh(&half, 0.5 * m_lab * (1.0 - LABELLUM_BASE_SHARE));
        lobe.geoms.push(Geom::Capsule(half.fit_capsule(0.8)));
        lobe.touch = Some(format!("labellum_{side}_touch"));
        let fbn = if sd > 0.0 {
            "labrum_left"
        } else {
            "labrum_right"
        };
        let (m, s) = motor(&format!("labellum_{side}_open"));
        lobe.joint = Some(Joint::Hinge {
            anchor: hinge,
            d: dof(
                m,
                s,
                axis,
                0.0,
                rng(axis, fbn, 0.0),
                param(a, &format!("c_haustellum-{side}_labrum-pitch")),
                "proboscis",
            ),
        });
        // taste sensilla by type, placed by rule on the lobe (D29): L-type long bristles on
        // the outer lateral margin, I-type between, S-type short ones anteroventrally, the
        // taste pegs on the oral (medial) surface between the pseudotracheae
        let (lo, hi) = half.bbox();
        let at = |fx: f64, fy: f64, fz: f64| -> V3 {
            // fy: 0 medial (the midline) .. 1 lateral, signed by side
            let ymed = -sd * LOBE_HINGE_Y;
            let ylat = if sd > 0.0 { hi[1] } else { lo[1] };
            snap(
                &half,
                [
                    lo[0] + fx * (hi[0] - lo[0]),
                    ymed + fy * (ylat - ymed),
                    lo[2] + fz * (hi[2] - lo[2]),
                ],
            )
        };
        let sites = [
            (
                "Ltype",
                at(0.55, 1.0, 0.55),
                "labellum: L-type taste bristles (L1-L9)",
                9,
                "4",
                "sugar Gr64f; water ppk28; high salt Ppk23-glut/IR7c; Ir94e",
                "high",
                SRC_LAB,
            ),
            (
                "Itype",
                at(0.55, 0.75, 0.2),
                "labellum: I-type taste bristles (I0-I10)",
                11,
                "2",
                "sugar Gr64f; bitter Gr66a",
                "high (count); medium (subclass split)",
                SRC_LAB,
            ),
            (
                "Stype",
                at(0.85, 0.5, 0.15),
                "labellum: S-type taste bristles (S0-S10)",
                11,
                "4",
                "water ppk28; sugar Gr64f; bitter Gr66a; Ppk23",
                "high (count); medium (subclass split)",
                SRC_LAB,
            ),
            (
                "pegs",
                at(0.5, 0.0, 0.35),
                "labellum: taste pegs (oral surface, between pseudotracheae)",
                30,
                "1",
                "carbonation (E409); yeast / amino acid Ir76b; fatty acid Ir56d",
                "medium",
                SRC_PEG,
            ),
        ];
        for (k, p, organ, n, g, c, conf, src) in sites {
            lobe.sites.push(site(
                format!("labellum_{side}_{k}"),
                p,
                organ,
                n,
                g,
                c,
                conf,
                src,
            ));
        }
        lobe.visuals
            .push(out.vis(&format!("labellum_{side}"), half, prov, "LABELLUM"));
        lab.children.push(lobe);
    }
    hau.children.push(lab);
    ros.children.push(hau);
    Ok(ros)
}

fn neck_and_head(a: &Assets, out: &mut Out, prov: &str, own: &str) -> io::Result<Part> {
    let hb = a.body("c_head")?;
    // --- head capsule: mass properties from the source mesh (the jointed proboscis is a
    // child chain with its own masses, D26)
    let cut = a.mesh("c_head")?;
    let mut inert = Inertial::from_mesh(&cut, hb.mass);
    let (hlo, hhi) = cut.bbox();
    let mut collide = cut.clone();
    // visual head capsule: rebuilt without the source's fins, slivers and midline crease
    let mut headv = cut.remeshed(REMESH_TRUNK, REMESH_SMOOTH);
    headv.set_uv_planar([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    out.notes.push(format!(
        "remeshed head visual: {} -> {} faces",
        cut.f.len(),
        headv.f.len()
    ));
    // --- compound eyes
    let mut eyes = Mesh::default();
    let mut eye_ext = (0.0, 0.0);
    for right in [false, true] {
        let code = if right { "r" } else { "l" };
        let b = a.body(&format!("{code}_eye"))?;
        let mut m = a.mesh("l_eye")?;
        let (_, axes, _) = m.pca();
        let (e1, e2) = (col(&axes, 0), col(&axes, 1));
        m.set_uv_planar(e1, e2);
        if !right {
            let us: Vec<f64> = m.v.iter().map(|&p| dot(p, e1)).collect();
            let vs: Vec<f64> = m.v.iter().map(|&p| dot(p, e2)).collect();
            let (u0, u1) = minmax(&us);
            let (v0, v1) = minmax(&vs);
            eye_ext = (u1 - u0, v1 - v0);
        }
        if right {
            m = m.mirrored_y();
        }
        inert = inert.add(&Inertial::from_mesh(&m, b.mass).transformed(&b.pose()));
        collide.append(&m.transformed(&b.pose()));
        eyes.append(&m.transformed(&b.pose()));
    }
    let base = a.color("eye", [0.67, 0.21, 0.12, 1.0]);
    let (ec, en) = texture::eye(a.n_ommatidia, eye_ext.0, eye_ext.1, 512, base);
    out.textures.push(("eye.png".into(), ec, false));
    out.textures.push(("eye_normal.png".into(), en, false));
    out.notes.push(format!(
        "eye texture: {} facets over {:.3} x {:.3} mm",
        a.n_ommatidia, eye_ext.0, eye_ext.1
    ));
    // --- antennae: scape and pedicel as smooth solids spanning the NeuroMechFly pedicel, the
    // scanned funiculus (third segment), plus the feathery arista
    let mut ant = Mesh::default();
    let mut aristae = Mesh::default();
    let mut ant_bristles = Mesh::default();
    for right in [false, true] {
        let code = if right { "r" } else { "l" };
        let ped = a.body(&format!("{code}_pedicel"))?;
        let fun = a.body(&format!("{code}_funiculus"))?;
        let ari = a.body(&format!("{code}_arista"))?;
        let pp = Pose::new(
            mmul(&ped.pose().r, &a.manual_rot("c_head-l_pedicel", right)),
            ped.pos,
        );
        let fp = pp.mul(&fun.pose());
        let ap = fp.mul(&Pose::new(
            mmul(&ari.pose().r, &a.manual_rot("l_funiculus-l_arista", right)),
            ari.pos,
        ));
        let mir = |m: Mesh| if right { m.mirrored_y() } else { m };
        let pm = mir(a.mesh("l_pedicel")?);
        let fm = mir(a.mesh("l_funiculus")?);
        let am = mir(a.mesh("l_arista")?);
        inert = inert.add(&Inertial::from_mesh(&pm, ped.mass).transformed(&pp));
        inert = inert.add(&Inertial::from_mesh(&fm, fun.mass).transformed(&fp));
        inert = inert.add(&Inertial::from_mesh(&am, ari.mass).transformed(&ap));
        let fw = fm.transformed(&fp);
        let (sp, rim) = scape_pedicel(&pm.transformed(&pp), fw.pca().0);
        ant.append(&sp);
        // the funiculus from the scan, rebuilt watertight (D31); the NeuroMechFly pedicel
        // spans scape and pedicel, so those two stay the split solids above
        ant.append(&fw.remeshed(900, 5));
        ant_bristles.append(&rim);
        let aw = am.transformed(&ap);
        aristae.append(&arista_branches(&aw));
        aristae.append(&am.decimated(0.006).transformed(&ap));
    }
    // --- ocelli and head bristles on the vertex of the visible head
    let mut surface = headv.clone();
    surface.append(&eyes);
    let (ocelli, mut hbr, tri) = head_vertex(&surface, hlo, hhi);
    hbr.append(&ant_bristles);
    // --- parts
    let mut head = Part::new("head", Pose::ident());
    // the cervical sclerite link takes 2 % of the head mass
    let link_m = 0.02 * inert.m;
    head.inertial = inert.scaled(0.98);
    head.geoms.push(Geom::Capsule(collide.fit_capsule(0.8)));
    head.visuals.push(out.vis("head", headv, prov, "HEAD"));
    head.visuals.push(out.vis("eyes", eyes, prov, "EYE"));
    head.visuals.push(out.vis("antennae", ant, prov, "ANTENNA"));
    head.visuals
        .push(out.vis("aristae", aristae, prov, "ARISTA"));
    head.visuals
        .push(out.vis("ocellar_triangle", tri, own, "OCELLAR_TRIANGLE"));
    head.visuals.push(out.vis("ocelli", ocelli, own, "OCELLUS"));
    head.visuals
        .push(out.vis("head_bristles", hbr, own, "BRISTLE"));
    // eye cameras (NeuroMechFly v2 vision.yaml): on the eye bodies, which sit in the head
    // frame; the PROTO halves the raw image size (D46)
    let v = &a.vision;
    for (name, parent, rel, euler) in &v.sensors {
        let pb = a.body(parent)?.pose();
        let local = Pose::new(Vision::camera_rotation(*euler), *rel);
        head.cameras.push(EyeCam {
            name: name.clone(),
            pose: pb.mul(&local),
            fov_h: v.fov_h(),
            width: v.raw_cols / EYE_CAMERA_DOWNSAMPLE,
            height: v.raw_rows / EYE_CAMERA_DOWNSAMPLE,
        });
    }
    // neck: yaw (z) and pitch (y) through a Hinge2Joint, roll (x) through a HingeJoint
    let kc = |ax: &str| param(a, &format!("c_thorax-c_head-{ax}"));
    let rng = |our: V3, fb: &str, kind: &str| -> (f64, f64, String) {
        match a.fb_axis(fb) {
            Some((ax, r)) => {
                let (lo, hi, how) = map_range(our, ax, r, 1.0);
                fit_range(lo, hi, 0.0, &format!("flybody {fb} ({how})"))
            }
            None => fit_range(-0.3, 0.3, 0.0, &format!("default ({kind})")),
        }
    };
    let (m1, s1) = motor("neck_yaw");
    let (m2, s2) = motor("neck_pitch");
    let (m3, s3) = motor("neck_roll");
    head.joint = Some(Joint::Hinge {
        anchor: [0.0; 3],
        d: dof(
            m3,
            s3,
            [1.0, 0.0, 0.0],
            0.0,
            rng([1.0, 0.0, 0.0], "head_twist", "roll"),
            kc("roll"),
            "neck",
        ),
    });
    let mut link = Part::new("neck_link", Pose::new(ident(), hb.pos));
    link.inertial = Inertial::sphere([0.0; 3], 0.08, link_m);
    link.joint = Some(Joint::Hinge2 {
        anchor: hb.pos,
        d1: dof(
            m1,
            s1,
            [0.0, 0.0, 1.0],
            0.0,
            rng([0.0, 0.0, 1.0], "head_abduct", "yaw"),
            kc("yaw"),
            "neck",
        ),
        d2: dof(
            m2,
            s2,
            [0.0, 1.0, 0.0],
            0.0,
            rng([0.0, 1.0, 0.0], "head", "pitch"),
            kc("pitch"),
            "neck",
        ),
    });
    head.children.push(proboscis(a, out, prov)?);
    link.children.push(head);
    Ok(link)
}

/// Splits the NeuroMechFly pedicel (which spans the scape and pedicel) along its long axis
/// into a short scape at the head and a cup-shaped pedicel toward `distal_ref`; returns the
/// two solids and four short bristles on the pedicel's distal rim.
fn scape_pedicel(pw: &Mesh, distal_ref: V3) -> (Mesh, Mesh) {
    let (mean, axes, _) = pw.pca();
    let mut e1 = col(&axes, 0);
    let e2 = col(&axes, 1);
    let ts: Vec<f64> = pw.v.iter().map(|&p| dot(sub(p, mean), e1)).collect();
    let (mut t0, mut t1) = minmax(&ts);
    if dot(sub(distal_ref, mean), e1) < 0.0 {
        e1 = scale(e1, -1.0);
        (t0, t1) = (-t1, -t0);
    }
    let e2 = normalize(sub(e2, scale(e1, dot(e2, e1))));
    let e3 = cross(e1, e2);
    let half = |e: V3| {
        let v: Vec<f64> = pw.v.iter().map(|&p| dot(sub(p, mean), e)).collect();
        let (a, b) = minmax(&v);
        0.5 * (b - a)
    };
    let (r2, r3) = (half(e2), half(e3));
    let l = t1 - t0;
    let frame = from_cols(e1, e2, e3);
    let at = |t: f64| add(mean, scale(e1, t0 + t * l));
    let mut m = ellipsoid([0.0; 3], [0.15 * l, 0.6 * r2, 0.6 * r3], 6, 12)
        .transformed(&Pose::new(frame, at(0.14)));
    m.append(
        &ellipsoid([0.0; 3], [0.36 * l, 0.92 * r2, 0.92 * r3], 8, 14)
            .transformed(&Pose::new(frame, at(0.62))),
    );
    let mut br = Mesh::default();
    for k in 0..4 {
        let ang = std::f64::consts::TAU * (k as f64 + 0.3) / 4.0;
        let radial = add(scale(e2, ang.cos()), scale(e3, ang.sin()));
        let b = add(
            at(0.86),
            add(
                scale(e2, 0.75 * r2 * ang.cos()),
                scale(e3, 0.75 * r3 * ang.sin()),
            ),
        );
        let d0 = normalize(add(scale(radial, 0.8), scale(e1, 0.6)));
        let d1 = normalize(add(scale(radial, 0.4), e1));
        br.append(&curved_hair(b, d0, d1, 0.05, 0.003, 3));
    }
    (m, br)
}

/// Maps a flybody range onto our axis: same sign, flipped, or a symmetric envelope.
fn map_range(our: V3, fb: V3, r: (f64, f64), mult: f64) -> (f64, f64, &'static str) {
    let d = dot(normalize(our), normalize(fb));
    if d > 0.5 {
        (r.0 * mult, r.1 * mult, "same sign")
    } else if d < -0.5 {
        (-r.1 * mult, -r.0 * mult, "sign flipped")
    } else {
        let h = 0.5 * (r.1 - r.0) * mult;
        (-h, h, "symmetric envelope")
    }
}

/// Abdomen pitch hinge, ESTIMATED passive stiffness (uN mm/rad, female, real fly; the male
/// gets it Froude-scaled like every other joint): the abdomen's weight torque over a 5 degree
/// sag, m g L / theta = 0.450 mg x 9.81 m/s^2 x 0.588 mm / 0.0873 rad. Derivation and range:
/// tools/fly-pair-mujoco/fly_pair_world.cpp, "Estimated: the abdomen hinge".
const ABDOMEN_HINGE_K: f64 = 29.8;
/// Abdomen pitch hinge, ESTIMATED passive damping (uN mm s/rad): k times the relaxation time
/// c / k = 0.612 s of the hawkmoth thorax-abdomen joint (eta / kappa as tabulated by
/// Bustamante et al. 2022, eta "from Dyhr et al. (2013)"), taken as a tissue property that does
/// not change with size.
const ABDOMEN_HINGE_C: f64 = 18.24;

fn param(a: &Assets, name: &str) -> (f64, f64) {
    a.fb_params.get(name).copied().unwrap_or((1.0, 0.5))
}

fn arista_branches(aw: &Mesh) -> Mesh {
    let (mean, axes, _) = aw.pca();
    let mut ax = col(&axes, 0);
    // orient from the base (nearest the head centre) to the tip
    let ts: Vec<f64> = aw.v.iter().map(|&p| dot(sub(p, mean), ax)).collect();
    let (t0, t1) = minmax(&ts);
    let p0 = add(mean, scale(ax, t0));
    let p1 = add(mean, scale(ax, t1));
    let (mut base, mut len) = (p0, t1 - t0);
    if norm(p1) < norm(p0) {
        ax = scale(ax, -1.0);
        base = p1;
        len = t1 - t0;
    }
    let up = normalize(sub([0.0, 0.0, 1.0], scale(ax, ax[2])));
    let mut m = Mesh::default();
    // about seven dorsal and four ventral branches, longest in the middle
    for k in 0..7 {
        let t = 0.30 + 0.09 * k as f64;
        let l = len * 1.33 * (0.30 - 0.025 * (k as f64 - 2.0).abs());
        let b = add(base, scale(ax, len * t));
        let d0 = normalize(add(scale(up, 0.9), scale(ax, 0.45)));
        let d1 = normalize(add(scale(up, 0.45), scale(ax, 0.9)));
        m.append(&curved_hair(b, d0, d1, l, 0.0018, 3));
    }
    for k in 0..4 {
        let t = 0.42 + 0.12 * k as f64;
        let l = len * 1.33 * 0.18;
        let b = add(base, scale(ax, len * t));
        let d0 = normalize(add(scale(up, -0.9), scale(ax, 0.45)));
        let d1 = normalize(add(scale(up, -0.4), scale(ax, 0.9)));
        m.append(&curved_hair(b, d0, d1, l, 0.0016, 3));
    }
    m
}

/// Ocellus lens radius (mm), the median and lateral lens offsets from the vertex along x
/// (mm), and the lateral lens half-spacing (mm), D31.
const OCELLUS_RADIUS: f64 = 0.02;
const OCELLUS_DX: (f64, f64) = (0.025, -0.012);
const OCELLUS_HALF_SPACING: f64 = 0.0395;
/// How far the ocellar triangle extends beyond the lens centres (mm), an estimate.
const OCELLAR_TRIANGLE_MARGIN: f64 = 0.035;

/// The ocellar triangle: a thin dark patch draped on the vertex around the three lenses.
fn ocellar_triangle(head: &Mesh, tp: V3) -> Mesh {
    let c = [
        (OCELLUS_DX.0, 0.0),
        (OCELLUS_DX.1, OCELLUS_HALF_SPACING),
        (OCELLUS_DX.1, -OCELLUS_HALF_SPACING),
    ];
    let cx = (c[0].0 + c[1].0 + c[2].0) / 3.0;
    // corners pushed outward from the centroid by the margin
    let k: Vec<(f64, f64)> = c
        .iter()
        .map(|&(x, y)| {
            let (dx, dy) = (x - cx, y);
            let r = dx.hypot(dy);
            (
                x + dx / r * OCELLAR_TRIANGLE_MARGIN,
                y + dy / r * OCELLAR_TRIANGLE_MARGIN,
            )
        })
        .collect();
    let n = 8usize;
    let mut m = Mesh::default();
    let mut ids = HashMap::new();
    for i in 0..=n {
        for j in 0..=(n - i) {
            let (u, v) = (i as f64 / n as f64, j as f64 / n as f64);
            let w = 1.0 - u - v;
            let x = w * k[0].0 + u * k[1].0 + v * k[2].0;
            let y = w * k[0].1 + u * k[1].1 + v * k[2].1;
            if let Some((p, nrm)) = head.ray_down(tp[0] + x, y) {
                ids.insert((i, j), m.v.len() as u32);
                m.v.push(add(p, scale(nrm, 0.002)));
            }
        }
    }
    for i in 0..n {
        for j in 0..(n - i) {
            let a = ids.get(&(i, j));
            let b = ids.get(&(i + 1, j));
            let c = ids.get(&(i, j + 1));
            if let (Some(&a), Some(&b), Some(&c)) = (a, b, c) {
                m.f.push([a, b, c]);
            }
            if j + 1 < n - i {
                let d = ids.get(&(i + 1, j + 1));
                if let (Some(&b), Some(&c), Some(&d)) = (b, c, d) {
                    m.f.push([b, d, c]);
                }
            }
        }
    }
    // upward-facing winding (the patch is seen from above)
    if let Some(&[a, b, c]) = m.f.first() {
        let nz = cross(
            sub(m.v[b as usize], m.v[a as usize]),
            sub(m.v[c as usize], m.v[a as usize]),
        )[2];
        if nz < 0.0 {
            for f in m.f.iter_mut() {
                f.swap(1, 2);
            }
        }
    }
    m
}

/// Ocelli (three on the vertex), the ocellar triangle and the main head bristles.
fn head_vertex(head: &Mesh, lo: V3, hi: V3) -> (Mesh, Mesh, Mesh) {
    // the vertex: highest midline point
    let mut top: Option<(V3, V3)> = None;
    for i in 0..40 {
        let x = lo[0] + (hi[0] - lo[0]) * i as f64 / 39.0;
        if let Some((p, n)) = head.ray_down(x, 0.0) {
            if top.is_none_or(|(q, _)| p[2] > q[2]) {
                top = Some((p, n));
            }
        }
    }
    let mut oc = Mesh::default();
    let mut br = Mesh::default();
    let Some((tp, _)) = top else {
        return (oc, br, Mesh::default());
    };
    let tri = ocellar_triangle(head, tp);
    // three glossy ocelli in a triangle, the median one in front: lenses about 40 um across
    // (Caldwell et al. 2007), lateral-lateral 79 um and median-lateral 54 um apart (flybody
    // head mesh); on a dark cuticular ocellar triangle (D31)
    let lenses = [
        (OCELLUS_DX.0, 0.0),
        (OCELLUS_DX.1, OCELLUS_HALF_SPACING),
        (OCELLUS_DX.1, -OCELLUS_HALF_SPACING),
    ];
    for (dx, dy) in lenses {
        if let Some((p, n)) = head.ray_down(tp[0] + dx, dy) {
            oc.append(&ellipsoid(
                sub(p, scale(n, 0.004)),
                [OCELLUS_RADIUS, OCELLUS_RADIUS, 0.7 * OCELLUS_RADIUS],
                6,
                12,
            ));
        }
    }
    // (dx from the vertex, |y| mm, length mm, direction): ocellar, postvertical, inner and
    // outer vertical, one proclinate and two reclinate orbitals per side
    let sites: [(f64, f64, f64, V3); 7] = [
        (0.010, 0.045, 0.13, [0.70, 0.55, 0.45]),   // ocellar
        (-0.06, 0.060, 0.10, [-0.85, -0.25, 0.45]), // postvertical (converging)
        (-0.05, 0.190, 0.17, [-0.75, 0.15, 0.50]),  // inner vertical
        (-0.06, 0.270, 0.15, [-0.35, 0.85, 0.35]),  // outer vertical
        (0.150, 0.170, 0.11, [0.80, 0.20, 0.55]),   // proclinate orbital
        (0.110, 0.180, 0.09, [-0.60, 0.15, 0.70]),  // anterior reclinate orbital
        (0.070, 0.185, 0.13, [-0.75, 0.15, 0.60]),  // posterior reclinate orbital
    ];
    for &(dx, y, len, d) in &sites {
        for s in [1.0, -1.0] {
            if let Some((p, n)) = head.ray_down(tp[0] + dx, s * y) {
                let dir = normalize([d[0], s * d[1], d[2]]);
                let d1 = normalize(add(dir, [0.0, 0.0, -0.6]));
                br.append(&curved_hair(
                    sub(p, scale(n, 0.004)),
                    dir,
                    d1,
                    len,
                    0.005,
                    4,
                ));
            }
        }
    }
    (oc, br, tri)
}

/// Male terminal segment: the visual of NeuroMechFly's last segment shortened toward its
/// anterior rim (males have no A7 and a blunt, rounded tip; Foronda et al. 2012). Estimate.
const MALE_TIP_LENGTH: f64 = 0.72;

fn abdomen(a: &Assets, out: &mut Out, prov: &str, sex: Sex) -> io::Result<Part> {
    let names = [
        "c_abdomen12",
        "c_abdomen3",
        "c_abdomen4",
        "c_abdomen5",
        "c_abdomen6",
    ];
    let b12 = a.body(names[0])?;
    let mut part = Part::new("abdomen", b12.pose());
    let mut pose = Pose::ident();
    let mut inert = Inertial::zero();
    let mut all = Mesh::default();
    for (i, n) in names.iter().enumerate() {
        let b = a.body(n)?;
        if i > 0 {
            pose = pose.mul(&b.pose());
        }
        let m = a.mesh(n)?;
        inert = inert.add(&Inertial::from_mesh(&m, b.mass).transformed(&pose));
        // the collider is fitted to the source vertices exactly as in M1 (including the
        // vertices duplicated at the UV seam), so the boundingObject does not change
        let mut src = m.clone();
        src.set_uv_cylindrical([0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
        fix_uv_seam(&mut src);
        all.append(&src.transformed(&pose));
        // visual: rebuilt without fins and slivers (mass and collider from the source)
        let mut v = m.remeshed(REMESH_SEGMENT, REMESH_SMOOTH);
        let last = i == names.len() - 1;
        let male = sex == Sex::Male;
        if male && last {
            // the segment extends toward -x from its anterior rim at x = 0
            for p in v.v.iter_mut() {
                if p[0] < 0.0 {
                    p[0] *= MALE_TIP_LENGTH;
                }
            }
        }
        v.set_uv_cylindrical([0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
        fix_uv_seam(&mut v);
        let mw = v.transformed(&pose);
        let file = n.replace("c_", "");
        let (file, app) = match (male, i) {
            (true, 4) => (format!("{file}_male"), "ABDOMEN_DARK"),
            (true, 3) => (file, "ABDOMEN_DARK"),
            (_, _) if last => (file, "ABDOMEN_TIP"),
            _ => (file, "ABDOMEN"),
        };
        if last {
            // posterior tip of the terminal segment, the genitalia or ovipositor site
            let tip =
                mw.v.iter()
                    .copied()
                    .fold(
                        [f64::INFINITY, 0.0, 0.0],
                        |b, p| if p[0] < b[0] { p } else { b },
                    );
            let (lo, hi) = mw.bbox();
            let tip = [tip[0], 0.0, lo[2] + 0.4 * (hi[2] - lo[2])];
            if male {
                part.visuals.push(out.vis(
                    "genitalia_male",
                    male_terminalia(tip),
                    PROC_PROV,
                    "GENITALIA",
                ));
            } else {
                part.sites.push(site(
                    "ovipositor_taste".into(),
                    [tip[0] + 0.02, 0.0, tip[2] - 0.03],
                    "female genitalia: vaginal plates / hypogynium (ovipositor)",
                    10,
                    "'multiply innervated' (number unverified)",
                    "unverified (no receptor data found)",
                    "low",
                    SRC_OVI,
                ));
            }
        }
        part.visuals.push(out.vis(&file, mw, prov, app));
    }
    part.inertial = inert;
    part.geoms.push(Geom::Capsule(all.fit_capsule(0.8)));
    // one pitch hinge at the thorax-abdomen junction; flybody's 7 pitch joints lumped in
    // series (range x7, stiffness and damping / 7)
    let our = [0.0, 1.0, 0.0];
    let (lo, hi, src) = match a.fb_axis("abdomen") {
        Some((ax, r)) => {
            let (lo, hi, how) = map_range(our, ax, r, 7.0);
            (lo, hi, format!("flybody abdomen x7 in series ({how})"))
        }
        None => (-0.7, 0.7, "default".to_string()),
    };
    // Stiffness and damping: ESTIMATED passive hinge (cuticle, intersegmental membrane,
    // passive muscle and tendon), not flybody's 7 joints / 7 (5 / 7 = 0.71 uN mm/rad, which
    // cannot carry the abdomen: about 2.6 uN mm of weight torque). Derivation, inputs and
    // range: tools/fly-pair-mujoco/fly_pair_world.cpp, "Estimated: the abdomen hinge".
    let (m, s) = motor("abdomen_pitch");
    part.joint = Some(Joint::Hinge {
        anchor: b12.pos,
        d: dof(
            m,
            s,
            our,
            0.0,
            fit_range(lo, hi, 0.0, &src),
            (ABDOMEN_HINGE_K, ABDOMEN_HINGE_C),
            "abdomen",
        ),
    });
    Ok(part)
}

/// Male terminalia at the abdomen tip (procedural, sizes estimated, D30): the epandrium
/// (genital arch) as a dark cap, the paired cerci (anal plates) dorsally with short
/// bristles, and the paired surstyli (claspers) ventrally (Rice et al. 2019, Fly 13:51).
fn male_terminalia(tip: V3) -> Mesh {
    let mut m = ellipsoid(add(tip, [0.025, 0.0, -0.02]), [0.06, 0.10, 0.085], 8, 14);
    for sd in [1.0, -1.0] {
        let c = add(tip, [-0.01, sd * 0.035, 0.035]);
        m.append(&ellipsoid(c, [0.03, 0.022, 0.04], 6, 10));
        for k in 0..3 {
            let b = add(c, [-0.02, sd * 0.01, 0.01 * k as f64]);
            m.append(&curved_hair(
                b,
                normalize([-0.8, sd * 0.3, 0.5]),
                normalize([-0.9, sd * 0.2, -0.2]),
                0.04,
                0.003,
                3,
            ));
        }
        let b = add(tip, [0.0, sd * 0.04, -0.07]);
        m.append(&curved_hair(
            b,
            normalize([-0.2, sd * 0.3, -0.9]),
            normalize([0.8, sd * 0.1, -0.4]),
            0.055,
            0.009,
            4,
        ));
    }
    m
}

/// Duplicates seam vertices so that no face spans the v = 1 -> 0 wrap.
pub fn fix_uv_seam(m: &mut Mesh) {
    if m.uv.len() != m.v.len() {
        return;
    }
    let mut dup: HashMap<u32, u32> = HashMap::new();
    for fi in 0..m.f.len() {
        let t = m.f[fi];
        let vs: Vec<f64> = t.iter().map(|&i| m.uv[i as usize][1]).collect();
        let (v0, v1) = minmax(&vs);
        if v1 - v0 <= 0.5 {
            continue;
        }
        let mut nt = t;
        for (k, &i) in t.iter().enumerate() {
            if m.uv[i as usize][1] < 0.5 {
                let id = *dup.entry(i).or_insert_with(|| {
                    m.v.push(m.v[i as usize]);
                    let mut uv = m.uv[i as usize];
                    uv[1] += 1.0;
                    m.uv.push(uv);
                    (m.v.len() - 1) as u32
                });
                nt[k] = id;
            }
        }
        m.f[fi] = nt;
    }
}

/// Height of the dorsal body surface (thorax and abdomen source meshes, thorax frame) on a
/// regular xy grid.
struct HeightMap {
    lo: [f64; 2],
    cell: f64,
    nx: usize,
    ny: usize,
    z: Vec<f64>,
}

impl HeightMap {
    fn at(&self, x: f64, y: f64) -> Option<f64> {
        let i = ((x - self.lo[0]) / self.cell).floor();
        let j = ((y - self.lo[1]) / self.cell).floor();
        if i < 0.0 || j < 0.0 || i as usize >= self.nx || j as usize >= self.ny {
            return None;
        }
        let z = self.z[i as usize * self.ny + j as usize];
        if z.is_nan() {
            None
        } else {
            Some(z)
        }
    }
}

fn body_top(a: &Assets) -> io::Result<HeightMap> {
    let mut m = a.mesh("c_thorax")?;
    let b12 = a.body("c_abdomen12")?;
    let mut pose = b12.pose();
    for (i, n) in [
        "c_abdomen12",
        "c_abdomen3",
        "c_abdomen4",
        "c_abdomen5",
        "c_abdomen6",
    ]
    .iter()
    .enumerate()
    {
        if i > 0 {
            pose = pose.mul(&a.body(n)?.pose());
        }
        m.append(&a.mesh(n)?.transformed(&pose));
    }
    let (lo, hi) = m.bbox();
    let cell = 0.02;
    let nx = ((hi[0] - lo[0]) / cell).ceil() as usize;
    let ny = ((hi[1] - lo[1]) / cell).ceil() as usize;
    let mut z = vec![f64::NAN; nx * ny];
    for i in 0..nx {
        for j in 0..ny {
            let (x, y) = (
                lo[0] + (i as f64 + 0.5) * cell,
                lo[1] + (j as f64 + 0.5) * cell,
            );
            if let Some((p, _)) = m.ray_down(x, y) {
                z[i * ny + j] = p[2];
            }
        }
    }
    Ok(HeightMap {
        lo: [lo[0], lo[1]],
        cell,
        nx,
        ny,
        z,
    })
}

/// Lower and upper convex hulls of 2-D points, each in ascending x (monotone chain).
fn hulls(pts: &mut [(f64, f64)]) -> (Hull, Hull) {
    pts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let turn = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower: Vec<(f64, f64)> = Vec::new();
    for &p in pts.iter() {
        while lower.len() >= 2 && turn(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<(f64, f64)> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && turn(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    upper.reverse();
    (lower, upper)
}

/// Piecewise-linear value of a polyline (ascending x) at `x`, clamped at the ends.
fn interp(h: &[(f64, f64)], x: f64) -> f64 {
    if x <= h[0].0 {
        return h[0].1;
    }
    for w in h.windows(2) {
        if x <= w[1].0 {
            let t = (x - w[0].0) / (w[1].0 - w[0].0).max(1e-12);
            return w[0].1 + t * (w[1].1 - w[0].1);
        }
    }
    h[h.len() - 1].1
}

/// Wing overlap at rest: each folded wing's medial margin crosses the midline by this much.
const WING_OVERLAP: f64 = 0.30;

/// Builds one wing. The NeuroMechFly rest pose puts the folded wings inside the abdomen, so
/// the rest pose gets the smallest correction (stroke, deviation, pitch) that lays the
/// distal 55 % of the membrane on `top` (at least 10 um above it, as low as possible, span
/// along the body) with its medial margin `WING_OVERLAP` past the midline. The hinge sits
/// below the domed abdomen in this rig, so the basal part may pass into the body. The fitted membrane is then added
/// to `top`, so the second wing folds over the first.
/// Wing landmark means of Houle et al. 2017 (Nature 548:447; Dryad doi:10.5061/dryad.5fr18,
/// CC0), D. melanogaster, in mm with the origin at the centroid, +x proximal, +y anterior:
/// 1 L5 tip, 2 L4 tip, 3 L3 tip, 4 L2 tip, 5 L1 on the costa, 6 humeral break, 7 PCV on
/// L5, 8 PCV on L4, 9 ACV on L4, 10 ACV on L3, 11 L2/L3 fork, 12 proximal L5 (6 and 12
/// approximate identities).
const WING_LM_FEMALE: [(f64, f64); 12] = [
    (-0.314, -0.491),
    (-1.057, -0.124),
    (-1.123, 0.076),
    (-0.724, 0.398),
    (0.476, 0.248),
    (0.825, 0.190),
    (-0.050, -0.263),
    (-0.074, -0.083),
    (0.337, -0.012),
    (0.332, 0.064),
    (0.662, 0.066),
    (0.708, -0.071),
];
const WING_LM_MALE: [(f64, f64); 12] = [
    (-0.289, -0.446),
    (-0.940, -0.120),
    (-1.003, 0.065),
    (-0.629, 0.371),
    (0.416, 0.227),
    (0.731, 0.170),
    (-0.042, -0.230),
    (-0.062, -0.077),
    (0.306, -0.010),
    (0.301, 0.055),
    (0.584, 0.057),
    (0.626, -0.061),
];

/// Fits the landmarks onto the wing outline with a similarity transform (scale, angle,
/// translation) that puts the vein tips 1-5 on the margin, and returns them as (span
/// fraction, chord fraction from the leading edge), with the fit (scale, angle) and the
/// margin residuals of landmarks 1-5 (mm).
type WingFit = ([(f64, f64); 12], (f64, f64), [f64; 5]);

fn fit_landmarks(lm: &[(f64, f64); 12], lead: &[f64], trail: &[f64], s0: f64, s1: f64) -> WingFit {
    let n = lead.len();
    let at = |arr: &[f64], s: f64| -> f64 {
        let x = ((s - s0) / (s1 - s0)).clamp(0.0, 1.0) * (n - 1) as f64;
        let i = (x.floor() as usize).min(n - 2);
        let t = x - i as f64;
        arr[i] * (1.0 - t) + arr[i + 1] * t
    };
    let map = |p: &[f64; 4], (x, y): (f64, f64)| -> (f64, f64) {
        let (u, v) = (-x, y);
        let (sn, cs) = p[1].sin_cos();
        (
            p[2] + p[0] * (cs * u - sn * v),
            p[3] + p[0] * (sn * u + cs * v),
        )
    };
    let (tip_lo, tip_hi) = (trail[n - 1], lead[n - 1]);
    let edge = |arr: &[f64], (s, c): (f64, f64)| -> f64 {
        if s > s1 {
            (s - s1).hypot(c - arr[n - 1])
        } else {
            (c - at(arr, s)).abs()
        }
    };
    let tipd = |(s, c): (f64, f64)| -> f64 {
        (s - s1).abs() + (c - tip_hi).max(0.0) + (tip_lo - c).max(0.0)
    };
    let resid = |p: &[f64; 4]| -> [f64; 5] {
        let q: Vec<(f64, f64)> = (0..5).map(|i| map(p, lm[i])).collect();
        [
            edge(trail, q[0]),
            edge(trail, q[1]).min(tipd(q[1])),
            edge(lead, q[2]).min(edge(trail, q[2])).min(tipd(q[2])),
            edge(lead, q[3]),
            edge(lead, q[4]),
        ]
    };
    let cost = |p: &[f64; 4]| resid(p).iter().map(|r| r * r).sum::<f64>();
    // start: real size, no rotation, the L3 tip just inside the apex
    let mut p = [1.0, 0.0, 0.0, 0.0];
    let q3 = map(&p, lm[2]);
    p[2] = s1 - 0.02 - q3.0;
    p[3] = 0.5 * (tip_lo + tip_hi) - q3.1;
    // pattern search
    let mut step = [0.05, 0.05, 0.05, 0.05];
    let mut best = cost(&p);
    while step[0] > 1e-6 {
        let mut improved = false;
        for k in 0..4 {
            for sg in [1.0, -1.0] {
                let mut t = p;
                t[k] += sg * step[k];
                let c = cost(&t);
                if c < best {
                    best = c;
                    p = t;
                    improved = true;
                }
            }
        }
        if !improved {
            for x in step.iter_mut() {
                *x *= 0.5;
            }
        }
    }
    let mut out = [(0.0, 0.0); 12];
    for (o, &l) in out.iter_mut().zip(lm.iter()) {
        let (s, c) = map(&p, l);
        let (cl, ct) = (at(lead, s), at(trail, s));
        *o = ((s - s0) / (s1 - s0), (cl - c) / (cl - ct).max(1e-9));
    }
    (out, (p[0], p[1]), resid(&p))
}

/// Span fractions of the anterior-margin chemosensory bristle row (site segment): from just
/// past the humeral break to the L3 tip (He et al. 2019 Fig. 1; approximate).
const WING_MARGIN_SITE: (f64, f64) = (0.15, 0.95);

fn wing(
    a: &Assets,
    right: bool,
    out: &mut Out,
    prov: &str,
    top: &mut HeightMap,
    sex: Sex,
) -> io::Result<(Part, Inertial)> {
    let code = if right { "r" } else { "l" };
    let side = if right { "rw" } else { "lw" };
    let rig = a.body(&format!("{code}_wing"))?;
    let mut mesh = a.mesh("l_wing")?;
    if right {
        mesh = mesh.mirrored_y();
    }
    let rest = mmul(&rig.pose().r, &a.manual_rot("c_thorax-l_wing", right));
    let inert = Inertial::from_mesh(&mesh, rig.mass).transformed(&Pose::new(rest, rig.pos));
    // wing frame from its shape: e1 span (hinge to tip), e2 chord toward the leading edge
    // (local +x), e3 = e1 x e2
    let (mean, axes, _) = mesh.pca();
    let mut e1 = col(&axes, 0);
    if dot(e1, mean) < 0.0 {
        e1 = scale(e1, -1.0);
    }
    let mut e2 = normalize(sub(col(&axes, 1), scale(e1, dot(col(&axes, 1), e1))));
    if e2[0] < 0.0 {
        e2 = scale(e2, -1.0);
    }
    let e3 = cross(e1, e2);
    let b = from_cols(e1, e2, e3);
    let span: V3 = if right {
        [0.0, -1.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let chord: V3 = [1.0, 0.0, 0.0];
    let r0w = mmul(&from_cols(span, chord, cross(span, chord)), &transpose(&b));
    // stroke, deviation, pitch axes (thorax frame): positive = forward, up, nose-up
    let (a1, a2, a3): (V3, V3, V3) = if right {
        ([0.0, 0.0, 1.0], [-1.0, 0.0, 0.0], [0.0, -1.0, 0.0])
    } else {
        ([0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0])
    };
    let bp = from_cols(a1, a2, a3);
    let m = mmul(&transpose(&bp), &mmul(&mmul(&rest, &transpose(&r0w)), &bp));
    let [q1, q2, q3] = decompose_xyz(&m);
    let rec = mmul(&mmul(&mmul(&rot(a1, q1), &rot(a2, q2)), &rot(a3, q3)), &r0w);
    let err = (0..3)
        .flat_map(|i| (0..3).map(move |j| (i, j)))
        .map(|(i, j)| (rec[i][j] - rest[i][j]).abs())
        .fold(0.0, f64::max);
    out.notes.push(format!(
        "{side} NeuroMechFly rest: stroke {:.3} deviation {:.3} pitch {:.3} rad (reconstruction error {err:.1e})",
        q1, q2, q3
    ));
    // wing outline in (span, chord): the venation texture and a clean visual membrane
    let n = 64;
    let ss: Vec<f64> = mesh.v.iter().map(|&p| dot(p, e1)).collect();
    let cs: Vec<f64> = mesh.v.iter().map(|&p| dot(p, e2)).collect();
    let (s0, s1) = minmax(&ss);
    // margins from the convex hull of the (span, chord) points: the simplified vertices are
    // too sparse along the margin for a binned outline, which made the veins (drawn between
    // the margins) zigzag
    let mut sc: Vec<(f64, f64)> = ss.iter().copied().zip(cs.iter().copied()).collect();
    let (lower, upper) = hulls(&mut sc);
    let span_at = |i: usize| s0 + (s1 - s0) * i as f64 / (n - 1) as f64;
    let lead: Vec<f64> = (0..n).map(|i| interp(&upper, span_at(i))).collect();
    let trail: Vec<f64> = (0..n).map(|i| interp(&lower, span_at(i))).collect();
    let c0 = trail.iter().copied().fold(f64::INFINITY, f64::min);
    let c1 = lead.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !right {
        let (lm, tex, who) = match sex {
            Sex::Female => (&WING_LM_FEMALE, "wing.png", "female"),
            Sex::Male => (&WING_LM_MALE, "wing_male.png", "male"),
        };
        let (pts, (k, th), res) = fit_landmarks(lm, &lead, &trail, s0, s1);
        out.textures.push((
            tex.into(),
            texture::wing(&lead, &trail, c0, c1, 1024, &pts),
            true,
        ));
        out.notes.push(format!(
            "wing venation: Houle et al. 2017 {who} landmark means on the outline, scale {k:.3} \
             angle {th:+.3} rad, margin residuals LM1-5 {:.3} {:.3} {:.3} {:.3} {:.3} mm",
            res[0], res[1], res[2], res[3], res[4]
        ));
        out.notes.push(format!(
            "wing: span {:.3} mm, max chord {:.3} mm",
            s1 - s0,
            c1 - c0
        ));
        out.wing = Some((
            s0,
            s1,
            (0..n).map(|i| (span_at(i), lead[i] - trail[i])).collect(),
        ));
    }
    // The NeuroMechFly wing is a thin closed plate whose simplification left folded fins
    // along the margins; drawn with the venation they show as dark zigzags. The visual is
    // a flat two-sided membrane on the same outline, in the plate's mid-plane.
    let z0 = mesh.v.iter().map(|&p| dot(p, e3)).sum::<f64>() / mesh.v.len().max(1) as f64;
    let blade = wing_membrane(&lead, &trail, (s0, s1), (e1, e2, e3), z0);
    // folded rest pose: membrane samples outside the hinge region, one layer
    let m_ch = 14;
    let pts: Vec<V3> = (n * 9 / 20..n)
        .step_by(2)
        .flat_map(|i| (0..m_ch).step_by(2).map(move |j| i * m_ch + j))
        .map(|k| blade.v[k])
        .collect();
    let pose_of = |d: [f64; 3]| -> M3 {
        mmul(
            &mmul(
                &mmul(&rot(a1, q1 + d[0]), &rot(a2, q2 + d[1])),
                &rot(a3, q3 + d[2]),
            ),
            &r0w,
        )
    };
    let side_s = if right { -1.0 } else { 1.0 };
    // (min clearance, mean clearance, medial margin past the midline, span lateral component)
    let eval = |d: [f64; 3]| -> (f64, f64, f64, f64) {
        let r = pose_of(d);
        let (mut cmin, mut csum, mut cn) = (f64::INFINITY, 0.0, 0usize);
        let mut medial = f64::NEG_INFINITY;
        for &v in &pts {
            let w = add(rig.pos, mvec(&r, v));
            medial = medial.max(-side_s * w[1]);
            if let Some(zt) = top.at(w[0], w[1]) {
                cmin = cmin.min(w[2] - zt);
                csum += w[2] - zt;
                cn += 1;
            }
        }
        let sd = mvec(&r, e1);
        (cmin, csum / cn.max(1) as f64, medial, sd[1].abs())
    };
    let (c_nmf, _, m_nmf, _) = eval([0.0; 3]);
    let mut best: Option<(f64, [f64; 3])> = None;
    for is in -24..=24 {
        for id in -8..=40 {
            for ip in -14..=14 {
                let d = [is as f64 * 0.025, id as f64 * 0.025, ip as f64 * 0.05];
                let (cmin, cmean, medial, lat) = eval(d);
                if cmin.is_nan() || cmin < 0.01 {
                    continue;
                }
                let cost = (medial - WING_OVERLAP).abs()
                    + 1.0 * cmean
                    + 0.15 * lat
                    + 0.02 * (d[0].abs() + d[1].abs() + d[2].abs());
                if best.is_none_or(|(c, _)| cost < c) {
                    best = Some((cost, d));
                }
            }
        }
    }
    let d = best.map_or([0.0; 3], |b| b.1);
    let (cmin, cmean, medial, _) = eval(d);
    out.notes.push(format!(
        "{side} fold: NeuroMechFly rest lies {:.3} mm into the body (medial margin {:.3} mm \
         past the midline); correction stroke {:+.3} deviation {:+.3} pitch {:+.3} rad gives \
         clearance {:.3} mm (mean {:.3}), medial margin {:.3} mm past the midline",
        -c_nmf, m_nmf, d[0], d[1], d[2], cmin, cmean, medial
    ));
    // the folded membrane becomes part of the surface the other wing rests on
    let r = pose_of(d);
    for &v in &blade.v {
        let w = add(rig.pos, mvec(&r, v));
        let i = ((w[0] - top.lo[0]) / top.cell).floor();
        let j = ((w[1] - top.lo[1]) / top.cell).floor();
        for di in -1i64..=1 {
            for dj in -1i64..=1 {
                let (ii, jj) = (i as i64 + di, j as i64 + dj);
                if ii < 0 || jj < 0 || ii as usize >= top.nx || jj as usize >= top.ny {
                    continue;
                }
                let z = &mut top.z[ii as usize * top.ny + jj as usize];
                if z.is_nan() || *z < w[2] {
                    *z = w[2];
                }
            }
        }
    }
    let (p1, p2, p3) = (q1 + d[0], q2 + d[1], q3 + d[2]);
    out.notes.push(format!(
        "{side} rest (folded on the body): stroke {:.3} deviation {:.3} pitch {:.3} rad",
        p1, p2, p3
    ));
    let wv = out.vis(&format!("wing_{code}"), blade, prov, "WING");
    let (k, c) = param(a, "c_thorax-l_wing-yaw");
    let env = |p: f64, lo: f64, hi: f64, what: &str| {
        fit_range(lo.min(p - 0.05), hi.max(p + 0.05), p, what)
    };
    let (ms, ss) = motor(&format!("{side}_stroke"));
    let (md, sd) = motor(&format!("{side}_deviation"));
    let (mp, sp) = motor(&format!("{side}_pitch"));
    let mut w = Part::new(
        &format!("{side}_blade"),
        Pose::new(mmul(&rot(a3, p3), &r0w), [0.0; 3]),
    );
    w.physics = false;
    w.visuals.push(wv);
    let margin = |f: f64| -> V3 {
        let i = (f * (n - 1) as f64).round() as usize;
        add(
            add(scale(e1, span_at(i)), scale(e2, lead[i])),
            scale(e3, z0),
        )
    };
    w.sites.push(Site {
        name: format!("{side}_margin_taste"),
        pos: margin(WING_MARGIN_SITE.0),
        end: Some(margin(WING_MARGIN_SITE.1)),
        organ: "wing: anterior margin chemosensory bristles",
        sensilla: 40,
        grns_per_sensillum: "4",
        grn_classes:
            "sweet and bitter responses; IR52a (fru+), Ir25a, Ir76b, ppk23/25/29 transcripts",
        confidence: "medium (count definitions disagree: per wing or per wing face)",
        source: SRC_WING,
    });
    w.joint = Some(Joint::Hinge {
        anchor: [0.0; 3],
        d: dof(
            mp,
            sp,
            a3,
            p3,
            env(p3, -2.0, 2.0, "flybody pitch width 4.2 rad"),
            (k, c),
            "wing",
        ),
    });
    let mut l2 = Part::new(
        &format!("{side}_deviation_link"),
        Pose::new(rot(a2, p2), [0.0; 3]),
    );
    l2.physics = false;
    l2.joint = Some(Joint::Hinge {
        anchor: [0.0; 3],
        d: dof(
            md,
            sd,
            a2,
            p2,
            env(p2, -1.2, 1.2, "flybody roll width 2.5 rad"),
            (k, c),
            "wing",
        ),
    });
    l2.children.push(w);
    let mut l1 = Part::new(
        &format!("{side}_stroke_link"),
        Pose::new(rot(a1, p1), rig.pos),
    );
    l1.physics = false;
    l1.joint = Some(Joint::Hinge {
        anchor: rig.pos,
        d: dof(
            ms,
            ss,
            a1,
            p1,
            env(
                p1,
                p1 - 0.05,
                1.6,
                "folded rest to full forward stroke (flybody yaw width 3.0 rad)",
            ),
            (k, c),
            "wing",
        ),
    });
    l1.children.push(l2);
    Ok((l1, inert))
}

/// Flat wing membrane on the outline (`lead`/`trail` chord coordinates at evenly spaced
/// span positions from `span.0` to `span.1`), at height `z0` along the plate normal. Two
/// layers with opposite winding make it visible from both sides; UVs match `texture::wing`.
fn wing_membrane(lead: &[f64], trail: &[f64], span: (f64, f64), e: (V3, V3, V3), z0: f64) -> Mesh {
    let (e1, e2, e3) = e;
    let n = lead.len();
    let m = 14;
    let mut out = Mesh::default();
    for side in [1.0, -1.0] {
        let base = out.v.len() as u32;
        for i in 0..n {
            let s = span.0 + (span.1 - span.0) * i as f64 / (n - 1) as f64;
            for j in 0..m {
                let c = trail[i] + (lead[i] - trail[i]) * j as f64 / (m - 1) as f64;
                let z = z0 + side * 0.0008;
                out.v
                    .push(add(add(scale(e1, s), scale(e2, c)), scale(e3, z)));
            }
        }
        for i in 0..n - 1 {
            for j in 0..m - 1 {
                let a = base + (i * m + j) as u32;
                let b = a + m as u32;
                let (t1, t2) = if side > 0.0 {
                    ([a, b, b + 1], [a, b + 1, a + 1])
                } else {
                    ([a, b + 1, b], [a, a + 1, b + 1])
                };
                out.f.push(t1);
                out.f.push(t2);
            }
        }
    }
    out.set_uv_planar(e1, e2);
    out
}

/// Leg hairs: short cones over the segment capsule, pointing distally.
fn leg_hairs(c: &Capsule, n: usize, len: f64, seed: u64, distal: V3) -> Mesh {
    let mut rng = texture::Rng(seed);
    let ax = if dot(c.axis, distal) < 0.0 {
        scale(c.axis, -1.0)
    } else {
        c.axis
    };
    let helper = if ax[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let e1 = normalize(cross(ax, helper));
    let e2 = cross(ax, e1);
    let mut m = Mesh::default();
    for _ in 0..n {
        let t = rng.range(-0.45, 0.5) * c.height;
        let ang = rng.range(0.0, std::f64::consts::TAU);
        let radial = add(scale(e1, ang.cos()), scale(e2, ang.sin()));
        let base = add(add(c.center, scale(ax, t)), scale(radial, c.radius * 0.9));
        let dir = normalize(add(scale(ax, 1.0), scale(radial, 0.55)));
        m.append(&cone(base, dir, len * rng.range(0.7, 1.2), len * 0.07, 4));
    }
    m
}

/// Tarsal taste sensilla per tarsomere 1-5 (Ling et al. 2014, Fig. 1C; female, and male mid
/// and hind legs). The male foreleg: tarsomere 1 about 11, tarsomeres 3/4/5 = 6/9/8 (Ling et
/// al. 2014, Fig. 9B); tarsomere 2 unverified, the female count is kept (D29).
fn tarsal_sensilla(leg: &str, sex: Sex) -> [u32; 5] {
    match (&leg[1..2], sex) {
        ("f", Sex::Female) => [7, 4, 4, 5, 8],
        ("f", Sex::Male) => [11, 4, 6, 9, 8],
        ("m", _) => [6, 4, 1, 4, 6],
        _ => [6, 4, 2, 4, 6],
    }
}

/// Sex comb on the male foreleg basitarsus (D30): 11 teeth (10-12, range 7-14; Kopp 2011,
/// Cloud-Richardson et al. 2016) in a row turned about 90 degrees to run along the leg on its
/// prolateral-ventral face over the distal half; blunt, curved, thicker than bristles.
/// Tooth length 0.025 mm is an estimate.
const SEX_COMB_TEETH: usize = 11;
const SEX_COMB_TOOTH_LEN: f64 = 0.025;

fn sex_comb(m: &Mesh, cap: &Capsule, down: V3, medial: V3) -> Mesh {
    let mut ax = normalize(cap.axis);
    if dot(ax, cap.center) < 0.0 {
        ax = scale(ax, -1.0);
    }
    let perp = |d: V3| normalize(sub(d, scale(ax, dot(d, ax))));
    let face = normalize(add(perp(down), perp(medial)));
    let mut out = Mesh::default();
    for k in 0..SEX_COMB_TEETH {
        let t = 0.05 + 0.40 * k as f64 / (SEX_COMB_TEETH - 1) as f64;
        let c = add(cap.center, scale(ax, t * cap.height));
        let b = snap(m, add(c, scale(face, cap.radius)));
        let d1 = normalize(add(face, scale(ax, 0.8)));
        out.append(&curved_hair(
            sub(b, scale(face, 0.003)),
            face,
            d1,
            SEX_COMB_TOOTH_LEN,
            0.0045,
            4,
        ));
    }
    out
}

const LEG_TASTE_CLASSES: &str =
    "sugar Gr5a/Gr64f; bitter Gr33a/Gr66a; pheromone ppk23/ppk25/ppk29; Ir52a/b; amino acid Ir76b";

#[allow(clippy::too_many_arguments)]
fn leg_chain(
    a: &Assets,
    leg: &str,
    out: &mut Out,
    prov: &str,
    own: &str,
    sex: Sex,
) -> io::Result<Part> {
    let right = leg.starts_with('r');
    let l = format!("l{}", &leg[1..2]);
    let s = if right { -1.0 } else { 1.0 };
    let (yaw_ax, pitch_ax, roll_ax) = ([s, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, s]);
    let seg = |n: &str| format!("{leg}_{n}");
    let nm = |n: &str| format!("{l}_{n}");
    let load = |n: &str| -> io::Result<Mesh> {
        let m = a.mesh(&nm(n))?;
        Ok(if right { m.mirrored_y() } else { m })
    };
    let thc = |ax: &str| format!("c_thorax-{l}_coxa-{ax}");
    let ctr = |ax: &str| format!("{l}_coxa-{l}_trochanterfemur-{ax}");
    let fti = format!("{l}_trochanterfemur-{l}_tibia-pitch");
    let tita = format!("{l}_tibia-{l}_tarsus1-pitch");
    let tata = format!("{l}_tarsus1-{l}_tarsus2-pitch");
    let t1 = leg.ends_with('f');
    let msk = |j: &str| a.msk.get(&format!("joint_LF{j}")).copied();
    // ranges: front legs from the musculoskeletal model (same rig and convention); T2/T3
    // proximal joints from flybody's excursion widths centred on the neutral angle; the
    // femur-tibia and coxa-trochanter joints share the front leg's measured ranges.
    let centred = |key: &str, n: f64| -> (f64, f64, String) {
        match a.fb_ranges.get(key) {
            Some(&(lo, hi)) => {
                let h = 0.5 * (hi - lo);
                fit_range(
                    n - h,
                    n + h,
                    n,
                    &format!("flybody width {:.2} rad centred on neutral", hi - lo),
                )
            }
            None => fit_range(n - 0.5, n + 0.5, n, "default +-0.5 rad"),
        }
    };
    let measured = |j: &str, key: &str, n: f64| -> (f64, f64, String) {
        match msk(j) {
            Some((lo, hi)) => {
                fit_range(lo, hi, n, &format!("musculoskeletal LF {j} (Ozdil et al.)"))
            }
            None => centred(key, n),
        }
    };
    let ny = a.angle(&thc("yaw"));
    let np = a.angle(&thc("pitch"));
    let nr = a.angle(&thc("roll"));
    let (thc_y, thc_p, thc_r) = if t1 {
        (
            measured("Coxa_yaw", &thc("yaw"), ny),
            measured("Coxa_pitch", &thc("pitch"), np),
            measured("Coxa_roll", &thc("roll"), nr),
        )
    } else {
        (
            centred(&thc("yaw"), ny),
            centred(&thc("pitch"), np),
            centred(&thc("roll"), nr),
        )
    };
    let ncp = a.angle(&ctr("pitch"));
    let ncr = a.angle(&ctr("roll"));
    let nf = a.angle(&fti);
    let nt = a.angle(&tita);
    let nta = a.angle(&tata);
    let ctr_p = measured("Trochanter_pitch", &ctr("pitch"), ncp);
    let ctr_r = measured("Trochanter_roll", &ctr("roll"), ncr);
    let fti_r = measured("Tibia_pitch", &fti, nf);
    let tita_r = centred(&tita, nt);
    let tata_r = match a.fb_ranges.get(&tata) {
        Some(&(lo, hi)) => fit_range(lo, hi, nta, "flybody tarsus2"),
        None => fit_range(-0.36, 0.36, nta, "default"),
    };

    // --- coxa (split between the ThC link and the coxa so the pair keeps its inertia)
    let coxa_rig = a.body(&seg("coxa"))?;
    let mut coxa_m = load("coxa")?;
    let coxa_i = Inertial::from_mesh(&coxa_m, coxa_rig.mass);
    let r_roll = rot(roll_ax, nr);
    let mut link = Part::new(
        &seg("thc_link"),
        Pose::new(mmul(&rot(yaw_ax, ny), &rot(pitch_ax, np)), coxa_rig.pos),
    );
    link.inertial = coxa_i.scaled(0.5).transformed(&Pose::new(r_roll, [0.0; 3]));
    let (m1, s1) = motor(&format!("{leg}_thc_yaw"));
    let (m2, s2) = motor(&format!("{leg}_thc_pitch"));
    let (m3, s3) = motor(&format!("{leg}_thc_roll"));
    link.joint = Some(Joint::Hinge2 {
        anchor: coxa_rig.pos,
        d1: dof(m1, s1, yaw_ax, ny, thc_y, param(a, &thc("yaw")), "thc"),
        d2: dof(m2, s2, pitch_ax, np, thc_p, param(a, &thc("pitch")), "thc"),
    });
    let mut coxa = Part::new(&seg("coxa"), Pose::new(r_roll, [0.0; 3]));
    coxa.inertial = coxa_i.scaled(0.5);
    coxa.joint = Some(Joint::Hinge {
        anchor: [0.0; 3],
        d: dof(m3, s3, roll_ax, nr, thc_r, param(a, &thc("roll")), "thc"),
    });
    let cap = coxa_m.fit_capsule(0.75);
    coxa.geoms.push(Geom::Capsule(cap));
    leg_uv(&mut coxa_m, right);
    coxa.visuals
        .push(out.vis(&seg("coxa"), coxa_m, prov, "COXA"));

    // --- trochanter + femur (fused, as in NeuroMechFly)
    let tf_rig = a.body(&seg("trochanterfemur"))?;
    let mut fem_m = load("trochanterfemur")?;
    let mut femur = Part::new(
        &seg("femur"),
        Pose::new(mmul(&rot(pitch_ax, ncp), &rot(roll_ax, ncr)), tf_rig.pos),
    );
    femur.inertial = Inertial::from_mesh(&fem_m, tf_rig.mass);
    let (m1, s1) = motor(&format!("{leg}_ctr_pitch"));
    let (m2, s2) = motor(&format!("{leg}_ctr_roll"));
    femur.joint = Some(Joint::Hinge2 {
        anchor: tf_rig.pos,
        d1: dof(m1, s1, pitch_ax, ncp, ctr_p, param(a, &ctr("pitch")), "ctr"),
        d2: dof(m2, s2, roll_ax, ncr, ctr_r, param(a, &ctr("roll")), "ctr"),
    });
    let cap = fem_m.fit_capsule(0.75);
    femur.geoms.push(Geom::Capsule(cap));
    let hairs_f = leg_hairs(&cap, 26, 0.05, hash(leg, 1), [0.0, 0.0, -1.0]);
    leg_uv(&mut fem_m, right);
    femur
        .visuals
        .push(out.vis(&seg("femur"), fem_m, prov, "FEMUR"));
    femur
        .visuals
        .push(out.vis(&seg("femur_hairs"), hairs_f, own, "LEG_HAIR"));

    // --- tibia
    let tib_rig = a.body(&seg("tibia"))?;
    let mut tib_m = load("tibia")?;
    let mut tibia = Part::new(&seg("tibia"), Pose::new(rot(pitch_ax, nf), tib_rig.pos));
    tibia.inertial = Inertial::from_mesh(&tib_m, tib_rig.mass);
    let (m1, s1) = motor(&format!("{leg}_fti"));
    tibia.joint = Some(Joint::Hinge {
        anchor: tib_rig.pos,
        d: dof(m1, s1, pitch_ax, nf, fti_r, param(a, &fti), "fti"),
    });
    let cap = tib_m.fit_capsule(0.75);
    tibia.geoms.push(Geom::Capsule(cap));
    let hairs_t = leg_hairs(&cap, 30, 0.045, hash(leg, 2), [0.0, 0.0, -1.0]);
    leg_uv(&mut tib_m, right);
    tibia
        .visuals
        .push(out.vis(&seg("tibia"), tib_m, prov, "TIBIA"));
    tibia
        .visuals
        .push(out.vis(&seg("tibia_hairs"), hairs_t, own, "LEG_HAIR"));

    // --- tarsus 1 (basitarsus)
    let ta1_rig = a.body(&seg("tarsus1"))?;
    let ta1_full = load("tarsus1")?;
    let mut tarsus1 = Part::new(&seg("tarsus1"), Pose::new(rot(pitch_ax, nt), ta1_rig.pos));
    tarsus1.inertial = Inertial::from_mesh(&ta1_full, ta1_rig.mass);
    let (m1, s1) = motor(&format!("{leg}_tita"));
    tarsus1.joint = Some(Joint::Hinge {
        anchor: ta1_rig.pos,
        d: dof(m1, s1, pitch_ax, nt, tita_r, param(a, &tita), "tita"),
    });
    let cap = ta1_full.fit_capsule(0.75);
    tarsus1.geoms.push(Geom::Capsule(cap));
    let hairs_1 = leg_hairs(&cap, 14, 0.03, hash(leg, 3), [0.0, 0.0, -1.0]);
    let mut ta1_m = ta1_full.decimated(0.010);
    leg_uv(&mut ta1_m, right);
    tarsus1
        .visuals
        .push(out.vis(&seg("tarsus1"), ta1_m, prov, "TARSUS"));
    tarsus1
        .visuals
        .push(out.vis(&seg("tarsus1_hairs"), hairs_1, own, "LEG_HAIR"));

    // --- gustatory sites on the tibia (presumptive) and basitarsus, on the ventral face
    let counts = tarsal_sensilla(leg, sex);
    let r_tib = link.pose.r;
    let r_tib = mmul(
        &mmul(&mmul(&r_tib, &coxa.pose.r), &femur.pose.r),
        &tibia.pose.r,
    );
    let r_ta1 = mmul(&r_tib, &tarsus1.pose.r);
    let on_face = |m: &Mesh, c: &Capsule, r: &M3, frac: f64| -> V3 {
        let mut ax = normalize(c.axis);
        if dot(ax, c.center) < 0.0 {
            ax = scale(ax, -1.0);
        }
        let down = mvec(&transpose(r), [0.0, 0.0, -1.0]);
        let v = normalize(sub(down, scale(ax, dot(down, ax))));
        snap(
            m,
            add(
                add(c.center, scale(ax, frac * c.height)),
                scale(v, c.radius),
            ),
        )
    };
    if let Some(Geom::Capsule(c)) = tibia.geoms.first().copied() {
        let p = on_face(&load("tibia")?, &c, &r_tib, 0.3);
        tibia.sites.push(site(
            format!("{leg}_tibia_taste"),
            p,
            "leg: tibia, presumptive taste sensilla",
            11,
            "unverified",
            "unverified",
            "low (10-12 presumptive)",
            SRC_LEG,
        ));
    }
    if let Some(Geom::Capsule(c)) = tarsus1.geoms.first().copied() {
        let p = on_face(&ta1_full, &c, &r_ta1, 0.15);
        tarsus1.sites.push(site(
            format!("{leg}_tarsomere1_taste"),
            p,
            "leg: tarsomere 1 taste bristles",
            counts[0],
            "2-4",
            LEG_TASTE_CLASSES,
            if t1 && sex == Sex::Male {
                "medium (male foreleg count read from a figure)"
            } else {
                "high (total); medium (per-tarsomere split)"
            },
            SRC_LEG,
        ));
        if t1 && sex == Sex::Male {
            let down = mvec(&transpose(&r_ta1), [0.0, 0.0, -1.0]);
            let medial = mvec(&transpose(&r_ta1), [0.0, -s, 0.0]);
            tarsus1.visuals.push(out.vis(
                &format!("{leg}_sex_comb_male"),
                sex_comb(&ta1_full, &c, down, medial),
                own,
                "SEX_COMB",
            ));
        }
    }

    // --- distal tarsus: tarsomeres 2-5 fused at their neutral angles, passive hinge at 1|2
    let ta2_rig = a.body(&seg("tarsus2"))?;
    let mut distal = Part::new(
        &seg("tarsus_distal"),
        Pose::new(rot(pitch_ax, nta), ta2_rig.pos),
    );
    let mut pose = Pose::ident();
    let mut inert = Inertial::zero();
    let mut dm = Mesh::default();
    let mut full = Mesh::default();
    let mut last = Mesh::default();
    let mut centres = Vec::new();
    for k in 2..=5 {
        let b = a.body(&seg(&format!("tarsus{k}")))?;
        if k > 2 {
            let jn = a.angle(&format!("{l}_tarsus{}-{l}_tarsus{k}-pitch", k - 1));
            pose = pose.mul(&Pose::new(rot(pitch_ax, jn), b.pos));
        }
        let m = load(&format!("tarsus{k}"))?;
        inert = inert.add(&Inertial::from_mesh(&m, b.mass).transformed(&pose));
        let mut v = m.decimated(0.010);
        leg_uv(&mut v, right);
        dm.append(&v.transformed(&pose));
        full.append(&m.transformed(&pose));
        centres.push(m.transformed(&pose).mass_props().com);
        if k == 5 {
            last = m.transformed(&pose);
        }
    }
    distal.inertial = inert;
    let (m_none, s_tata) = (None, format!("{leg}_tata_sensor"));
    distal.joint = Some(Joint::Hinge {
        anchor: ta2_rig.pos,
        d: dof(
            m_none,
            s_tata,
            pitch_ax,
            nta,
            tata_r,
            param(a, &tata),
            "passive",
        ),
    });
    let mut cap = full.fit_capsule(0.75);
    cap.radius *= 0.8;
    distal.geoms.push(Geom::Capsule(cap));
    // tip: farthest tarsus-5 point from the 1|2 joint; claw/pulvillus contact sphere there
    let tip = last
        .v
        .iter()
        .copied()
        .fold([0.0; 3], |b, p| if norm(p) > norm(b) { p } else { b });
    let dir = normalize(tip);
    let r_tip = (last.fit_capsule(0.75).radius * 1.25).clamp(0.015, 0.03);
    distal.geoms.push(Geom::Sphere {
        c: sub(tip, scale(dir, 0.4 * r_tip)),
        r: r_tip,
    });
    // ventral direction at the neutral pose: world down expressed in this frame
    let to_world = link
        .pose
        .mul(&coxa.pose)
        .mul(&femur.pose)
        .mul(&tibia.pose)
        .mul(&tarsus1.pose)
        .mul(&distal.pose);
    let down = mvec(&transpose(&to_world.r), [0.0, 0.0, -1.0]);
    let ventral = normalize(sub(down, scale(dir, dot(down, dir))));
    let lateral = cross(dir, ventral);
    let mut claws = Mesh::default();
    let mut pulv = Mesh::default();
    for sd in [1.0, -1.0] {
        let b = add(sub(tip, scale(dir, 0.012)), scale(lateral, 0.006 * sd));
        let d1 = normalize(add(scale(dir, 0.25), ventral));
        claws.append(&curved_hair(b, dir, d1, 0.05, 0.0055, 4));
        let pc = add(
            add(sub(tip, scale(dir, 0.006)), scale(ventral, 0.008)),
            scale(lateral, 0.007 * sd),
        );
        pulv.append(&ellipsoid(pc, [0.011, 0.011, 0.011], 5, 8));
    }
    for (i, c) in centres.iter().enumerate() {
        let p = snap(&full, add(*c, scale(ventral, 0.05)));
        distal.sites.push(site(
            format!("{leg}_tarsomere{}_taste", i + 2),
            p,
            "leg: tarsomere taste bristles",
            counts[i + 1],
            "2-4",
            LEG_TASTE_CLASSES,
            if t1 && sex == Sex::Male && i == 0 {
                "unverified (male tarsomere 2: female count kept)"
            } else {
                "high (total); medium (per-tarsomere split)"
            },
            SRC_LEG,
        ));
    }
    let hairs_d = leg_hairs(&cap, 12, 0.025, hash(leg, 4), dir);
    distal
        .visuals
        .push(out.vis(&seg("tarsus_distal"), dm, prov, "TARSUS"));
    distal
        .visuals
        .push(out.vis(&seg("tarsus_distal_hairs"), hairs_d, own, "LEG_HAIR"));
    distal
        .visuals
        .push(out.vis(&seg("claws"), claws, own, "CLAW"));
    distal
        .visuals
        .push(out.vis(&seg("pulvilli"), pulv, own, "PULVILLUS"));

    tarsus1.children.push(distal);
    tibia.children.push(tarsus1);
    femur.children.push(tibia);
    coxa.children.push(femur);
    link.children.push(coxa);
    Ok(link)
}

fn hash(leg: &str, k: u64) -> u64 {
    leg.bytes().fold(0x9E37_79B9_7F4A_7C15u64 ^ k, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01B3)
    }) | 1
}

/// Cylindrical UV about the segment's long axis (local z), u = 0 at the distal end,
/// seam on the medial side.
fn leg_uv(m: &mut Mesh, right: bool) {
    let zero = if right {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, -1.0, 0.0]
    };
    m.set_uv_cylindrical([0.0; 3], [0.0, 0.0, 1.0], zero);
    fix_uv_seam(m);
}

/// ODE constraint rows under position control (and with motors off, as in torque control).
pub fn count_rows(p: &Part, contacts: usize, physical_hinge2: bool) -> (usize, usize, usize) {
    fn walk(p: &Part, acc: &mut (usize, usize), physical_hinge2: bool) {
        if let (Some(j), true) = (&p.joint, p.physics) {
            let ds = j.dofs();
            // a physical 2-DOF joint is a Hinge2Joint (3 ball rows + 1 hinge row) on a Webots
            // with the axis-2 stop fix, otherwise two hinges through a link (proto.rs, D18)
            let base = match j {
                Joint::Hinge { .. } => 5,
                Joint::Hinge2 { .. } if physical_hinge2 => 4,
                Joint::Hinge2 { .. } => 10,
            };
            let springs = ds.iter().filter(|d| d.k > 0.0 || d.c > 0.0).count();
            let motors = ds.iter().filter(|d| d.motor.is_some()).count();
            acc.0 += base + springs + motors;
            acc.1 += base + springs;
        }
        for c in &p.children {
            walk(c, acc, physical_hinge2);
        }
    }
    let mut acc = (0, 0);
    walk(p, &mut acc, physical_hinge2);
    (acc.0 + 3 * contacts, acc.1 + 3 * contacts, acc.0)
}

/// Re-expresses the root (thorax) content in a frame rotated by `q`: used to make the
/// stance plane of the neutral pose the robot's horizontal plane.
pub fn reframe_root(root: &mut Part, q: &M3, out: &mut Out) {
    let qp = Pose::new(*q, [0.0; 3]);
    root.inertial = root.inertial.transformed(&qp);
    for g in root.geoms.iter_mut() {
        match g {
            Geom::Capsule(c) => {
                c.center = mvec(q, c.center);
                c.axis = mvec(q, c.axis);
            }
            Geom::Sphere { c, .. } => *c = mvec(q, *c),
        }
    }
    for v in &root.visuals {
        if let Some(e) = out.meshes.iter_mut().find(|m| m.0 == v.file) {
            e.1 = e.1.transformed(&qp);
        }
    }
    for st in root.sites.iter_mut() {
        st.pos = mvec(q, st.pos);
        st.end = st.end.map(|e| mvec(q, e));
    }
    for c in root.children.iter_mut() {
        c.pose = qp.mul(&c.pose);
        match &mut c.joint {
            Some(Joint::Hinge { anchor, d }) => {
                *anchor = mvec(q, *anchor);
                d.axis = mvec(q, d.axis);
            }
            Some(Joint::Hinge2 { anchor, d1, d2 }) => {
                *anchor = mvec(q, *anchor);
                d1.axis = mvec(q, d1.axis);
                d2.axis = mvec(q, d2.axis);
            }
            None => {}
        }
    }
}

/// Makes the body Froude-similar at length ratio `l` (the male, D30): lengths x l, masses
/// x l^3, inertia x l^5, stiffness and torques x l^4, damping x l^4.5, speeds x l^-0.5.
/// Visual meshes are shared and keep their millimetres: the PROTO scales them instead.
pub fn scale_tree(p: &mut Part, l: f64) {
    p.pose.t = scale(p.pose.t, l);
    p.inertial = Inertial {
        m: p.inertial.m * l.powi(3),
        c: scale(p.inertial.c, l),
        i: mscale(&p.inertial.i, l.powi(5)),
    };
    for g in p.geoms.iter_mut() {
        match g {
            Geom::Capsule(c) => {
                c.center = scale(c.center, l);
                c.radius *= l;
                c.height *= l;
            }
            Geom::Sphere { c, r } => {
                *c = scale(*c, l);
                *r *= l;
            }
        }
    }
    for st in p.sites.iter_mut() {
        st.pos = scale(st.pos, l);
        st.end = st.end.map(|e| scale(e, l));
    }
    for cam in p.cameras.iter_mut() {
        cam.pose.t = scale(cam.pose.t, l);
    }
    let dof = |d: &mut Dof| {
        d.k *= l.powi(4);
        d.c *= l.powf(4.5);
        d.tau *= l.powi(4);
        d.vmax /= l.sqrt();
    };
    match &mut p.joint {
        Some(Joint::Hinge { anchor, d }) => {
            *anchor = scale(*anchor, l);
            dof(d);
        }
        Some(Joint::Hinge2 { anchor, d1, d2 }) => {
            *anchor = scale(*anchor, l);
            dof(d1);
            dof(d2);
        }
        None => {}
    }
    for c in p.children.iter_mut() {
        scale_tree(c, l);
    }
}

/// Compares NeuroMechFly rig masses with flybody's densities applied to the same meshes.
pub fn density_check(a: &Assets) -> io::Result<Vec<String>> {
    let groups: [(&str, Vec<String>, Option<f64>); 4] = [
        ("thorax", vec!["c_thorax".into()], None),
        (
            "head",
            [
                "c_head",
                "c_rostrum",
                "c_haustellum",
                "l_eye",
                "l_pedicel",
                "l_funiculus",
                "l_arista",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            Some(0.713e-3),
        ),
        (
            "abdomen",
            ([
                "c_abdomen12",
                "c_abdomen3",
                "c_abdomen4",
                "c_abdomen5",
                "c_abdomen6",
            ])
            .iter()
            .map(|s| s.to_string())
            .collect(),
            Some(0.555e-3),
        ),
        (
            "left legs",
            ["lf", "lm", "lh"]
                .iter()
                .flat_map(|l| {
                    [
                        "coxa",
                        "trochanterfemur",
                        "tibia",
                        "tarsus1",
                        "tarsus2",
                        "tarsus3",
                        "tarsus4",
                        "tarsus5",
                    ]
                    .iter()
                    .map(move |s| format!("{l}_{s}"))
                })
                .collect(),
            Some(1.18e-3),
        ),
    ];
    let mut out = Vec::new();
    for (name, bodies, dens) in groups.iter() {
        let mut m = 0.0;
        let mut v = 0.0;
        for b in bodies {
            let mut k = 1.0;
            if b.starts_with("l_") && *name == "head" {
                k = 2.0; // left + right
            }
            m += k * a.body(b)?.mass;
            v += k * a.mesh(b)?.mass_props().vol;
        }
        let fb = dens.map(|d| d * v);
        out.push(format!(
            "density check {name}: NMF {:.4} mg, volume {:.4} mm^3 (implied {:.3} g/cm^3){}",
            m * 1e3,
            v,
            m / v * 1e3,
            fb.map_or(" | flybody thorax mass 0.340 mg".to_string(), |f| format!(
                " | at flybody density {:.4} mg",
                f * 1e3
            ))
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto;

    /// The flygym asset checkout: DROSOPHILA_BODY_ASSETS, or the local cache. Tests that need
    /// it are skipped when it is absent.
    fn assets() -> Option<Assets> {
        let dir = std::env::var("DROSOPHILA_BODY_ASSETS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default())
                    .join(".cache/aarnn-assets/flygym-a63dc91a7ce432452e6521c2f3dcc1a7c2c7c6bc")
            });
        if !dir.join("src/flygym/assets/model").exists() {
            eprintln!("skipped: no flygym assets at {}", dir.display());
            return None;
        }
        Assets::load(&dir).ok()
    }

    fn body(a: &Assets, sex: Sex) -> (Part, Out) {
        let mut out = Out::default();
        let mut root = build(a, &mut out, sex).expect("build");
        if sex == Sex::Male {
            scale_tree(&mut root, MALE_LENGTH_RATIO);
        }
        (root, out)
    }

    fn parts(root: &Part) -> Vec<&Part> {
        let mut ps = Vec::new();
        root.walk(Pose::ident(), &mut ps);
        ps.into_iter().map(|(p, _)| p).collect()
    }

    fn find<'a>(root: &'a Part, name: &str) -> &'a Part {
        parts(root)
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no part {name}"))
    }

    #[test]
    fn clipped_remesh_keeps_one_closed_half() {
        let m = ellipsoid([0.0; 3], [0.3, 0.2, 0.25], 24, 48);
        let full = m.remeshed(4000, 3);
        for sd in [1.0, -1.0] {
            let half = m.remeshed_clipped(4000, 3, Some((1, 0.0, sd)));
            let (lo, hi) = half.bbox();
            assert!(
                sd * if sd > 0.0 { lo[1] } else { hi[1] } > -0.02,
                "half crosses the plane"
            );
            let r = half.mass_props().vol / full.mass_props().vol;
            assert!((r - 0.5).abs() < 0.05, "half volume ratio {r}");
        }
        // without a clip the result is the plain remesh
        let again = m.remeshed_clipped(4000, 3, None);
        assert_eq!(again.v, full.v);
        assert_eq!(again.f, full.f);
    }

    #[test]
    fn scale_tree_is_froude_similar() {
        let mut p = Part::new("x", Pose::new(ident(), [1.0, 2.0, 3.0]));
        p.inertial = Inertial::sphere([0.1, 0.0, 0.0], 0.5, 2.0);
        p.geoms.push(Geom::Sphere {
            c: [0.0, 0.0, 1.0],
            r: 0.2,
        });
        let (m, s) = motor("m");
        p.joint = Some(Joint::Hinge {
            anchor: [1.0, 0.0, 0.0],
            d: dof(
                m,
                s,
                [0.0, 1.0, 0.0],
                0.0,
                (-1.0, 1.0, String::new()),
                (3.0, 0.1),
                "proboscis",
            ),
        });
        let l: f64 = 0.5;
        let mut q = p.clone();
        scale_tree(&mut q, l);
        assert!((q.pose.t[2] - 3.0 * l).abs() < 1e-12);
        assert!((q.inertial.m - 2.0 * l.powi(3)).abs() < 1e-12);
        assert!((q.inertial.i[0][0] - p.inertial.i[0][0] * l.powi(5)).abs() < 1e-12);
        let Some(Joint::Hinge { anchor, d }) = &q.joint else {
            panic!()
        };
        assert!((anchor[0] - l).abs() < 1e-12);
        assert!((d.k - 3.0 * l.powi(4)).abs() < 1e-12);
        assert!((d.c - 0.1 * l.powf(4.5)).abs() < 1e-12);
        assert!((d.tau - 1e-8 * l.powi(4)).abs() < 1e-20);
        assert!((d.vmax - 30.0 / l.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn proboscis_chain_motors_ranges_and_touch() {
        let Some(a) = assets() else { return };
        let (root, _) = body(&a, Sex::Female);
        let chain = [
            ("rostrum", vec!["rostrum_pitch"]),
            ("haustellum", vec!["haustellum_yaw", "haustellum_pitch"]),
            ("labellum", vec!["labellum_pitch"]),
            ("labellum_l", vec!["labellum_l_open"]),
            ("labellum_r", vec!["labellum_r_open"]),
        ];
        for (part, motors) in &chain {
            let p = find(&root, part);
            assert!(p.physics && p.inertial.m > BOUND_MASS, "{part} mass");
            // the labellar base link has no collider: the lobes carry the contact surface
            assert_eq!(p.geoms.is_empty(), *part == "labellum", "{part} collider");
            let ds = p.joint.as_ref().expect("joint").dofs();
            let names: Vec<&str> = ds.iter().filter_map(|d| d.motor.as_deref()).collect();
            assert_eq!(&names, motors);
            for d in ds {
                assert!(
                    d.lo < d.pos && d.pos < d.hi,
                    "{part}: neutral inside the range"
                );
                assert_eq!(d.tau, 1e-8, "{part}: proboscis rating");
                assert!(d.k > 0.0 && d.c > 0.0, "{part}: passive spring and damper");
            }
        }
        // ranges mapped from flybody: rostrum protraction 1.24 rad, haustellum extension 1.59
        let r = &find(&root, "rostrum").joint.as_ref().unwrap().dofs()[0].clone();
        assert!((r.hi - 1.24).abs() < 0.01 && r.pos == PROBOSCIS_ROSTRUM);
        let h = find(&root, "haustellum").joint.as_ref().unwrap().dofs()[1].clone();
        assert!((h.hi - 1.59).abs() < 0.01 && h.pos == PROBOSCIS_HAUSTELLUM);
        // retraction room below the rest pose: at least MN2V's 5 deg (McKellar 2020, D33)
        for d in [r, &h] {
            assert!(
                d.pos - d.lo >= 5f64.to_radians(),
                "retraction room {}",
                d.pos - d.lo
            );
        }
        // the lobes are the TouchSensors and open outward (mirror axes)
        let l = find(&root, "labellum_l");
        let rr = find(&root, "labellum_r");
        assert_eq!(l.touch.as_deref(), Some("labellum_l_touch"));
        assert_eq!(rr.touch.as_deref(), Some("labellum_r_touch"));
        let al = l.joint.as_ref().unwrap().dofs()[0].axis;
        let ar = rr.joint.as_ref().unwrap().dofs()[0].axis;
        assert!((al[0] + ar[0]).abs() < 1e-12 && (al[2] + ar[2]).abs() < 1e-12);
        // proboscis rows in torque mode: rostrum 6 + haustellum pair 12 + labellum 6 + lobes 12
        let (_, torque, _) = count_rows(find(&root, "rostrum"), 0, false);
        assert_eq!(torque, 36);
    }

    #[test]
    fn gustatory_sites_follow_the_taste_record() {
        let Some(a) = assets() else { return };
        for (sex, n) in [(Sex::Female, 53), (Sex::Male, 52)] {
            let (root, _) = body(&a, sex);
            let sites: Vec<(&str, &Site)> = parts(&root)
                .into_iter()
                .flat_map(|p| p.sites.iter().map(move |s| (p.name.as_str(), s)))
                .collect();
            assert_eq!(sites.len(), n, "{sex:?} site count");
            let mut names: Vec<&str> = sites.iter().map(|(_, s)| s.name.as_str()).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), n, "site names unique");
            let get = |name: &str| sites.iter().find(|(_, s)| s.name == name).copied();
            for leg in ["lf", "lm", "lh", "rf", "rm", "rh"] {
                let counts = tarsal_sensilla(leg, sex);
                for k in 1..=5 {
                    let (solid, s) =
                        get(&format!("{leg}_tarsomere{k}_taste")).expect("tarsal site");
                    assert_eq!(s.sensilla, counts[k - 1]);
                    let want = if k == 1 { "tarsus1" } else { "tarsus_distal" };
                    assert_eq!(solid, format!("{leg}_{want}"));
                }
                assert!(get(&format!("{leg}_tibia_taste")).is_some());
            }
            let fore1 = get("lf_tarsomere1_taste").unwrap().1.sensilla;
            assert_eq!(fore1, if sex == Sex::Male { 11 } else { 7 });
            for side in ["l", "r"] {
                for (k, cnt) in [("Ltype", 9), ("Itype", 11), ("Stype", 11), ("pegs", 30)] {
                    let (solid, s) = get(&format!("labellum_{side}_{k}")).expect("labellar site");
                    assert_eq!(solid, format!("labellum_{side}"));
                    assert_eq!(s.sensilla, cnt);
                }
                for k in ["LSO", "VCSO", "DCSO"] {
                    assert!(get(&format!("pharynx_{side}_{k}")).is_some());
                }
                let (_, w) = get(&format!("{side}w_margin_taste")).expect("wing margin");
                assert!(w.end.is_some() && w.sensilla == 40);
            }
            assert_eq!(get("ovipositor_taste").is_some(), sex == Sex::Female);
        }
    }

    #[test]
    fn male_variant_is_smaller_and_shares_meshes() {
        let Some(a) = assets() else { return };
        let (f, fo) = body(&a, Sex::Female);
        let (m, mo) = body(&a, Sex::Male);
        let mass = |r: &Part| {
            parts(r)
                .iter()
                .filter(|p| p.physics)
                .map(|p| p.inertial.m)
                .sum::<f64>()
        };
        let ratio = mass(&m) / mass(&f);
        assert!(
            (ratio - MALE_LENGTH_RATIO.powi(3)).abs() < 1e-9,
            "mass ratio {ratio}"
        );
        let fm: HashMap<&str, &Mesh> = fo.meshes.iter().map(|(n, m, _)| (n.as_str(), m)).collect();
        let mut male_only = Vec::new();
        for (n, mesh, _) in &mo.meshes {
            match fm.get(n.as_str()) {
                Some(fmesh) => {
                    assert_eq!(fmesh.v, mesh.v, "{n}: shared mesh differs");
                    assert_eq!(fmesh.f, mesh.f, "{n}: shared mesh differs");
                }
                None => {
                    assert!(
                        n.ends_with("_male.obj"),
                        "{n}: male-only file without _male"
                    );
                    male_only.push(n.as_str());
                }
            }
        }
        male_only.sort();
        assert_eq!(
            male_only,
            [
                "abdomen6_male.obj",
                "genitalia_male.obj",
                "lf_sex_comb_male.obj",
                "rf_sex_comb_male.obj"
            ]
        );
        // the sex combs: 11 teeth on each foreleg basitarsus
        let comb = &mo
            .meshes
            .iter()
            .find(|x| x.0 == "lf_sex_comb_male.obj")
            .unwrap()
            .1;
        let one = curved_hair([0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 0.025, 0.0045, 4);
        assert_eq!(comb.v.len(), SEX_COMB_TEETH * one.v.len());
        assert!(mo.apps.iter().any(|x| x.key == "ABDOMEN_DARK"));
        assert!(mo
            .apps
            .iter()
            .any(|x| x.tex.as_deref() == Some("wing_male.png")));
        assert!(!fo.apps.iter().any(|x| x.key == "ABDOMEN_DARK"));
    }

    #[test]
    fn wing_landmarks_land_on_the_margin() {
        let Some(a) = assets() else { return };
        for sex in [Sex::Female, Sex::Male] {
            let (_, out) = body(&a, sex);
            let note = out
                .notes
                .iter()
                .find(|n| n.starts_with("wing venation"))
                .expect("venation note");
            let res: Vec<f64> = note
                .split("LM1-5 ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            assert_eq!(res.len(), 5);
            assert!(res.iter().all(|&r| r < 0.03), "{sex:?} residuals {res:?}");
        }
    }

    /// The eye cameras sit on the eyes and look sideways and forward like the NeuroMechFly
    /// cameras; the ommatidium axes tile each eye's field (721 axes, about 4-5 deg apart,
    /// mirror-symmetric fields with a narrow frontal binocular band).
    #[test]
    fn eye_cameras_and_ommatidium_axes() {
        let Some(a) = assets() else { return };
        let (root, _) = body(&a, Sex::Female);
        let head = find(&root, "head");
        assert_eq!(head.cameras.len(), 2);
        let v = &a.vision;
        assert!(
            (v.fov_h().to_degrees() - 153.9).abs() < 0.2,
            "{}",
            v.fov_h()
        );
        let om = v.ommatidia();
        assert_eq!(om.len(), 721);
        assert!(
            om.iter().all(|(_, k)| *k > 50),
            "every ommatidium samples pixels"
        );
        let pale = v.pale.iter().filter(|&&p| p).count();
        assert!((200..320).contains(&pale), "pale {pale}");
        let mut az = [Vec::new(), Vec::new()];
        for cam in &head.cameras {
            let right = cam.name.starts_with('r');
            // optical axis about 27 deg off the sagittal plane's normal, in the horizontal plane
            let axis = cam.pose.dir([1.0, 0.0, 0.0]);
            assert!(
                axis[0] > 0.4 && axis[2].abs() < 0.01,
                "{} {axis:?}",
                cam.name
            );
            assert_eq!(axis[1] > 0.0, !right, "{} looks to its own side", cam.name);
            let up = cam.pose.dir([0.0, 0.0, 1.0]);
            assert!(up[2] > 0.99, "{} up {up:?}", cam.name);
            for (d, _) in &om {
                let w = cam.pose.dir(*d);
                az[right as usize].push(w[1].atan2(w[0]).to_degrees());
            }
        }
        // fields: left eye from just right of the midline to behind the head, mirrored
        let span = |x: &Vec<f64>| {
            x.iter()
                .cloned()
                .fold((f64::MAX, f64::MIN), |m, a| (m.0.min(a), m.1.max(a)))
        };
        let (l0, l1) = span(&az[0]);
        let (r0, r1) = span(&az[1]);
        assert!(l0 > -20.0 && l0 < 0.0 && l1 > 120.0, "left {l0} {l1}");
        assert!(
            (l0 + r1).abs() < 1.0 && (l1 + r0).abs() < 1.0,
            "mirror {l0} {l1} {r0} {r1}"
        );
        // nearest-neighbour separation of the axes: the interommatidial angle
        let mut nn: Vec<f64> = om
            .iter()
            .map(|(d, _)| {
                om.iter()
                    .filter(|(e, _)| e != d)
                    .map(|(e, _)| dot(*d, *e).clamp(-1.0, 1.0).acos().to_degrees())
                    .fold(f64::MAX, f64::min)
            })
            .collect();
        nn.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let med = nn[nn.len() / 2];
        assert!((3.5..5.5).contains(&med), "interommatidial angle {med}");
    }

    #[test]
    fn proto_writes_touch_sensors_sites_and_proboscis_motors() {
        let Some(a) = assets() else { return };
        let (root, out) = body(&a, Sex::Female);
        let text = proto::write(
            &root,
            &out.apps,
            proto::Cfg { s: 8.0, p: 3.0 },
            &proto::ProtoText {
                name: "T",
                header: "",
                stand_z: 1.0,
                mesh_dir: "m",
                tethered: false,
                physical_hinge2: false,
                vis_scale: 1.0,
                description: "nm_substances: chc_711hd=1",
            },
        );
        assert_eq!(text.matches(" TouchSensor {").count(), 2);
        assert_eq!(text.matches(" Camera {").count(), 2);
        for def in [
            "L_EYE_CAM",
            "R_EYE_CAM",
            "HEAD_VIS",
            "THORAX_VIS",
            "LF_COXA_VIS",
        ] {
            assert!(text.contains(&format!("DEF {def} ")), "{def}");
        }
        assert!(text.contains("description IS description"));
        assert!(text.contains("\"nm_substances: chc_711hd=1\""));
        assert_eq!(text.matches("type \"bumper\"").count(), 2);
        assert_eq!(text.matches("DEF GUST_").count(), 53);
        for m in [
            "rostrum_pitch",
            "haustellum_yaw",
            "haustellum_pitch",
            "labellum_pitch",
            "labellum_l_open",
            "labellum_r_open",
        ] {
            assert!(text.contains(&format!("name \"{m}\"")), "{m}");
        }
        assert!(text.contains("name \"labellum_l_touch\""));
    }

    /// Hinge2Joints (the default, D57) and the D18 hinge pairs (`--hinge-pairs`) carry the
    /// same motors and sensors: only the joint nodes and the light links differ.
    #[test]
    fn hinge2_and_hinge_pairs_expose_the_same_devices() {
        let Some(a) = assets() else { return };
        let (root, out) = body(&a, Sex::Female);
        let write = |physical_hinge2: bool| {
            proto::write(
                &root,
                &out.apps,
                proto::Cfg { s: 8.0, p: 3.0 },
                &proto::ProtoText {
                    name: "T",
                    header: "",
                    stand_z: 1.0,
                    mesh_dir: "m",
                    tethered: false,
                    physical_hinge2,
                    vis_scale: 1.0,
                    description: "",
                },
            )
        };
        let (h2, pairs) = (write(true), write(false));
        assert!(h2.matches("Hinge2Joint {").count() > 0);
        assert_eq!(pairs.matches("Hinge2Joint {").count(), 0);
        // device names: every motor and its position sensor
        let devices = |text: &str| {
            let mut v: Vec<String> = text
                .lines()
                .filter_map(|l| l.split("name \"").nth(1))
                .filter_map(|n| n.split('"').next())
                .filter(|n| n.ends_with("_sensor"))
                .map(str::to_string)
                .collect();
            v.sort();
            v
        };
        let (d2, dp) = (devices(&h2), devices(&pairs));
        for m in [
            "lf_thc_yaw",
            "lf_thc_pitch",
            "lf_ctr_roll",
            "rh_fti",
            "neck_yaw",
        ] {
            assert!(d2.contains(&format!("{m}_sensor")), "{m}");
            assert!(h2.contains(&format!("name \"{m}\"")), "{m}");
        }
        assert_eq!(d2, dp);
    }
}
