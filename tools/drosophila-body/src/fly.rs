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
}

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

#[derive(Default)]
pub struct Out {
    pub meshes: Vec<(String, Mesh, String)>,
    pub textures: Vec<(String, Img, bool)>,
    pub apps: Vec<App>,
    pub notes: Vec<String>,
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

/// Builds the whole body. Returns the root part (thorax / Robot).
pub fn build(a: &Assets, out: &mut Out) -> io::Result<Part> {
    let prov_nmf = format!(
        "Derived from NeuroMechFly v2 (flygym {}) mesh(es); converted from STL to OBJ,\n\
         re-posed to the neutral pose, merged per rigid body and UV-mapped by masterkiga, 2026.",
        a.source_commit
    );
    let prov_own = "Procedurally generated by tools/drosophila-body (original work).";
    textures_and_apps(a, out);

    let thorax_rig = a.body("c_thorax")?;
    let mut root = Part::new("thorax", Pose::ident());
    // thorax cuticle
    let mut th = a.mesh("c_thorax")?;
    let mut inert = Inertial::from_mesh(&th, thorax_rig.mass);
    let (lo, hi) = th.bbox();
    th.set_uv_planar([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
    let bristles = thorax_bristles(&th, lo, hi);
    root.geoms.push(Geom::Capsule(th.fit_capsule(0.75)));
    root.visuals
        .push(out.vis("thorax", th, &prov_nmf, "THORAX"));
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
    // wings: kinematic hinge chains; their mass is lumped into the thorax (decision D2)
    for right in [false, true] {
        let (chain, wi) = wing(a, right, out, &prov_nmf)?;
        inert = inert.add(&wi);
        root.children.push(chain);
    }
    root.inertial = inert;
    root.children
        .push(neck_and_head(a, out, &prov_nmf, prov_own)?);
    root.children.push(abdomen(a, out, &prov_nmf)?);
    for leg in ["lf", "lm", "lh", "rf", "rm", "rh"] {
        root.children
            .push(leg_chain(a, leg, out, &prov_nmf, prov_own)?);
    }
    Ok(root)
}

fn textures_and_apps(a: &Assets, out: &mut Out) {
    let eye = a.color("eye", [0.67, 0.21, 0.12, 1.0]);
    let ht = a.color("headthorax", [0.59, 0.39, 0.12, 1.0]);
    let ap = a.color("antennaproboscis", [0.59, 0.39, 0.12, 1.0]);
    let ar = a.color("arista", [0.26, 0.2, 0.16, 1.0]);
    let hl = a.color("haltere", [0.59, 0.43, 0.24, 1.0]);
    let wg = a.color("wing", [0.8, 0.8, 0.9, 0.3]);
    let ab = a.color("abdomen12345", [0.59, 0.39, 0.12, 1.0]);
    let ab6 = a.color("abdomen6", [0.39, 0.2, 0.0, 1.0]);
    let cx = a.color("coxa", [0.59, 0.39, 0.12, 1.0]);
    let fe = a.color("trochanterfemur", [0.63, 0.43, 0.16, 1.0]);
    let ti = a.color("tibia", [0.67, 0.47, 0.2, 1.0]);
    let ta = a.color("tarsus", [0.71, 0.51, 0.24, 1.0]);
    let rgb = |c: [f64; 4]| [c[0], c[1], c[2]];
    let _ = (wg, ab);
    // the eye texture is filled in by `eye_texture` once the eye extent is known
    out.app(
        "EYE",
        [1.0, 1.0, 1.0],
        Some("eye.png"),
        Some("eye_normal.png"),
        0.3,
    );
    let _ = eye;
    out.textures.push((
        "thorax.png".into(),
        texture::thorax(512, lift(ht, 1.12), 11),
        false,
    ));
    out.app("THORAX", [1.0, 1.0, 1.0], Some("thorax.png"), None, 0.45);
    out.textures.push((
        "head.png".into(),
        texture::head(512, lift(ht, 1.12), 12),
        false,
    ));
    out.app("HEAD", [1.0, 1.0, 1.0], Some("head.png"), None, 0.45);
    out.app("ANTENNA", rgb(lift(ap, 1.1)), None, None, 0.5);
    out.app("ARISTA", rgb(ar), None, None, 0.5);
    out.app("OCELLUS", [0.35, 0.12, 0.05], None, None, 0.12);
    out.app("BRISTLE", [0.07, 0.05, 0.035], None, None, 0.4);
    out.app("HALTERE", rgb(lift(hl, 1.1)), None, None, 0.4);
    // abdomen: tan tergites with black posterior bands (visuals.yaml gradient end as tan)
    let tan = [0.82, 0.67, 0.47, 1.0];
    let band = [0.11, 0.075, 0.05, 1.0];
    out.textures.push((
        "abdomen.png".into(),
        texture::abdomen(512, tan, band, 0.42, 21),
        false,
    ));
    out.textures.push((
        "abdomen_tip.png".into(),
        texture::abdomen(512, lift(ab6, 1.6), band, 0.75, 22),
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
    for (key, c, seed) in [
        ("COXA", cx, 31u64),
        ("FEMUR", fe, 32),
        ("TIBIA", ti, 33),
        ("TARSUS", ta, 34),
    ] {
        let file = format!("leg_{}.png", key.to_lowercase());
        let distal = [c[0] * 0.72, c[1] * 0.66, c[2] * 0.6, 1.0];
        out.textures.push((
            file.clone(),
            texture::leg(256, 128, lift(c, 1.1), distal, seed),
            false,
        ));
        out.app(key, [1.0, 1.0, 1.0], Some(&file), None, 0.5);
    }
    out.app("CLAW", [0.06, 0.04, 0.03], None, None, 0.3);
    out.app("PULVILLUS", [0.86, 0.80, 0.64], None, None, 0.6);
    out.app("WING", [1.0, 1.0, 1.0], Some("wing.png"), None, 0.2);
}

fn lift(c: [f64; 4], f: f64) -> [f64; 4] {
    [
        (c[0] * f).min(1.0),
        (c[1] * f).min(1.0),
        (c[2] * f).min(1.0),
        c[3],
    ]
}

/// Point on the top surface of `m` at bbox fractions (fx from the anterior end, fy of the
/// half-width, signed), with its upward normal.
fn top_point(m: &Mesh, lo: V3, hi: V3, fx: f64, fy: f64) -> Option<(V3, V3)> {
    let x = hi[0] - fx * (hi[0] - lo[0]);
    let cy = 0.5 * (lo[1] + hi[1]);
    let y = cy + fy * 0.5 * (hi[1] - lo[1]);
    m.ray_down(x, y)
}

/// Thoracic macrochaetae (dorsocentral, scutellar, supra-alar, post-alar, notopleural,
/// humeral, presutural), mirrored left/right, curving back over the notum.
fn thorax_bristles(th: &Mesh, lo: V3, hi: V3) -> Mesh {
    let sites: [(f64, f64, f64); 12] = [
        (0.42, 0.26, 0.30), // anterior dorsocentral
        (0.60, 0.27, 0.34), // posterior dorsocentral
        (0.84, 0.30, 0.42), // basal scutellar
        (0.93, 0.12, 0.45), // apical scutellar
        (0.40, 0.62, 0.26), // anterior supra-alar
        (0.52, 0.70, 0.26), // posterior supra-alar
        (0.68, 0.62, 0.28), // post-alar
        (0.74, 0.52, 0.24), // inner post-alar
        (0.24, 0.80, 0.24), // anterior notopleural
        (0.32, 0.84, 0.22), // posterior notopleural
        (0.12, 0.76, 0.20), // humeral
        (0.30, 0.60, 0.22), // presutural
    ];
    let mut m = Mesh::default();
    for &(fx, fy, len) in &sites {
        for s in [1.0, -1.0] {
            if let Some((p, n)) = top_point(th, lo, hi, fx, fy * s) {
                let lat = [0.0, s * 0.25, 0.0];
                let d0 = normalize(add(add(scale(n, 0.7), [-0.65, 0.0, 0.0]), lat));
                let d1 = normalize(add(add(scale(n, 0.1), [-1.0, 0.0, -0.1]), lat));
                m.append(&curved_hair(sub(p, scale(n, 0.005)), d0, d1, len, 0.009, 4));
            }
        }
    }
    m
}

fn neck_and_head(a: &Assets, out: &mut Out, prov: &str, own: &str) -> io::Result<Part> {
    let hb = a.body("c_head")?;
    // --- head capsule, proboscis
    let mut cut = a.mesh("c_head")?;
    let mut inert = Inertial::from_mesh(&cut, hb.mass);
    let (hlo, hhi) = cut.bbox();
    let rostrum = a.body("c_rostrum")?;
    let haust = a.body("c_haustellum")?;
    let rp = rostrum.pose();
    let hp = rp.mul(&haust.pose());
    let rm = a.mesh("c_rostrum")?;
    let hm = a.mesh("c_haustellum")?;
    inert = inert.add(&Inertial::from_mesh(&rm, rostrum.mass).transformed(&rp));
    inert = inert.add(&Inertial::from_mesh(&hm, haust.mass).transformed(&hp));
    let mut collide = cut.clone();
    cut.set_uv_planar([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    let mut prob = rm.transformed(&rp);
    prob.append(&hm.transformed(&hp));
    prob.set_uv_planar([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    cut.append(&prob);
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
    // --- antennae: pedicel, funiculus (a3), arista with procedural side branches
    let mut ant = Mesh::default();
    let mut aristae = Mesh::default();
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
        ant.append(&pm.decimated(0.010).transformed(&pp));
        ant.append(&fm.decimated(0.010).transformed(&fp));
        let aw = am.transformed(&ap);
        aristae.append(&arista_branches(&aw));
        aristae.append(&am.decimated(0.006).transformed(&ap));
    }
    // --- ocelli and head bristles on the vertex
    let (ocelli, hbr) = head_vertex(&collide, hlo, hhi);
    // --- parts
    let mut head = Part::new("head", Pose::ident());
    // the cervical sclerite link takes 2 % of the head mass
    let link_m = 0.02 * inert.m;
    head.inertial = inert.scaled(0.98);
    head.geoms.push(Geom::Capsule(collide.fit_capsule(0.8)));
    head.visuals.push(out.vis("head", cut, prov, "HEAD"));
    head.visuals.push(out.vis("eyes", eyes, prov, "EYE"));
    head.visuals.push(out.vis("antennae", ant, prov, "ANTENNA"));
    head.visuals
        .push(out.vis("aristae", aristae, prov, "ARISTA"));
    head.visuals.push(out.vis("ocelli", ocelli, own, "OCELLUS"));
    head.visuals
        .push(out.vis("head_bristles", hbr, own, "BRISTLE"));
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
    link.children.push(head);
    Ok(link)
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
        let l = len * (0.30 - 0.025 * (k as f64 - 2.0).abs());
        let b = add(base, scale(ax, len * t));
        let d0 = normalize(add(scale(up, 0.9), scale(ax, 0.45)));
        let d1 = normalize(add(scale(up, 0.45), scale(ax, 0.9)));
        m.append(&curved_hair(b, d0, d1, l, 0.0018, 3));
    }
    for k in 0..4 {
        let t = 0.42 + 0.12 * k as f64;
        let l = len * 0.18;
        let b = add(base, scale(ax, len * t));
        let d0 = normalize(add(scale(up, -0.9), scale(ax, 0.45)));
        let d1 = normalize(add(scale(up, -0.4), scale(ax, 0.9)));
        m.append(&curved_hair(b, d0, d1, l, 0.0016, 3));
    }
    m
}

/// Ocelli (three on the vertex) and the main head bristles.
fn head_vertex(head: &Mesh, lo: V3, hi: V3) -> (Mesh, Mesh) {
    // the vertex: highest midline point
    let mut top: Option<(V3, V3)> = None;
    for i in 0..40 {
        let x = lo[0] + (hi[0] - lo[0]) * i as f64 / 39.0;
        if let Some((p, n)) = head.ray_down(x, 0.0) {
            if top.map_or(true, |(q, _)| p[2] > q[2]) {
                top = Some((p, n));
            }
        }
    }
    let mut oc = Mesh::default();
    let mut br = Mesh::default();
    let Some((tp, _)) = top else {
        return (oc, br);
    };
    for (dx, dy) in [(0.035, 0.0), (-0.015, 0.035), (-0.015, -0.035)] {
        if let Some((p, n)) = head.ray_down(tp[0] + dx, dy) {
            oc.append(&ellipsoid(
                sub(p, scale(n, 0.004)),
                [0.017, 0.017, 0.011],
                6,
                10,
            ));
        }
    }
    // (dx from the vertex, |y| mm, length mm, direction)
    let sites: [(f64, f64, f64, V3); 6] = [
        (0.0, 0.05, 0.16, [0.6, 0.6, 0.6]),    // ocellar
        (-0.06, 0.09, 0.14, [-0.8, 0.2, 0.4]), // postvertical
        (-0.05, 0.20, 0.20, [-0.7, 0.4, 0.5]), // inner vertical
        (-0.06, 0.28, 0.18, [-0.4, 0.8, 0.4]), // outer vertical
        (0.08, 0.17, 0.12, [0.7, 0.2, 0.6]),   // posterior orbital
        (0.14, 0.16, 0.11, [0.8, 0.2, 0.5]),   // anterior orbital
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
                    0.007,
                    4,
                ));
            }
        }
    }
    (oc, br)
}

fn abdomen(a: &Assets, out: &mut Out, prov: &str) -> io::Result<Part> {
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
        let mut m = a.mesh(n)?;
        inert = inert.add(&Inertial::from_mesh(&m, b.mass).transformed(&pose));
        m.set_uv_cylindrical([0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
        fix_uv_seam(&mut m);
        let mw = m.transformed(&pose);
        all.append(&mw);
        let app = if i == names.len() - 1 {
            "ABDOMEN_TIP"
        } else {
            "ABDOMEN"
        };
        part.visuals
            .push(out.vis(&n.replace("c_", ""), mw, prov, app));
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
    let (k, c) = param(a, "c_thorax-c_abdomen1-pitch");
    let (m, s) = motor("abdomen_pitch");
    part.joint = Some(Joint::Hinge {
        anchor: b12.pos,
        d: dof(
            m,
            s,
            our,
            0.0,
            fit_range(lo, hi, 0.0, &src),
            (k / 7.0, c / 7.0),
            "abdomen",
        ),
    });
    Ok(part)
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

fn wing(a: &Assets, right: bool, out: &mut Out, prov: &str) -> io::Result<(Part, Inertial)> {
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
    let [p1, p2, p3] = decompose_xyz(&m);
    let rec = mmul(&mmul(&mmul(&rot(a1, p1), &rot(a2, p2)), &rot(a3, p3)), &r0w);
    let err = (0..3)
        .flat_map(|i| (0..3).map(move |j| (i, j)))
        .map(|(i, j)| (rec[i][j] - rest[i][j]).abs())
        .fold(0.0, f64::max);
    out.notes.push(format!(
        "{side} rest: stroke {:.3} deviation {:.3} pitch {:.3} rad (reconstruction error {err:.1e})",
        p1, p2, p3
    ));
    // UV in (span, chord) and the venation texture from the wing outline
    mesh.set_uv_planar(e1, e2);
    if !right {
        let n = 64;
        let ss: Vec<f64> = mesh.v.iter().map(|&p| dot(p, e1)).collect();
        let cs: Vec<f64> = mesh.v.iter().map(|&p| dot(p, e2)).collect();
        let (s0, s1) = minmax(&ss);
        let (c0, c1) = minmax(&cs);
        let mut lead = vec![f64::NAN; n];
        let mut trail = vec![f64::NAN; n];
        for (s, c) in ss.iter().zip(cs.iter()) {
            let i = (((s - s0) / (s1 - s0)) * (n - 1) as f64).round() as usize;
            let i = i.min(n - 1);
            if lead[i].is_nan() || *c > lead[i] {
                lead[i] = *c;
            }
            if trail[i].is_nan() || *c < trail[i] {
                trail[i] = *c;
            }
        }
        fill_nan(&mut lead);
        fill_nan(&mut trail);
        out.textures.push((
            "wing.png".into(),
            texture::wing(&lead, &trail, c0, c1, 1024),
            true,
        ));
        out.notes.push(format!(
            "wing: span {:.3} mm, max chord {:.3} mm",
            s1 - s0,
            c1 - c0
        ));
    }
    let wv = out.vis(&format!("wing_{code}"), mesh, prov, "WING");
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

fn fill_nan(x: &mut [f64]) {
    let n = x.len();
    for i in 0..n {
        if x[i].is_nan() {
            let prev = (0..i).rev().find(|&j| !x[j].is_nan());
            let next = (i + 1..n).find(|&j| !x[j].is_nan());
            x[i] = match (prev, next) {
                (Some(p), Some(q)) => {
                    let t = (i - p) as f64 / (q - p) as f64;
                    x[p] * (1.0 - t) + x[q] * t
                }
                (Some(p), None) => x[p],
                (None, Some(q)) => x[q],
                (None, None) => 0.0,
            };
        }
    }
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

fn leg_chain(a: &Assets, leg: &str, out: &mut Out, prov: &str, own: &str) -> io::Result<Part> {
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
        .push(out.vis(&seg("femur_hairs"), hairs_f, own, "BRISTLE"));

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
        .push(out.vis(&seg("tibia_hairs"), hairs_t, own, "BRISTLE"));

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
        .push(out.vis(&seg("tarsus1_hairs"), hairs_1, own, "BRISTLE"));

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
        claws.append(&curved_hair(b, dir, d1, 0.04, 0.0055, 4));
        let pc = add(
            add(sub(tip, scale(dir, 0.006)), scale(ventral, 0.008)),
            scale(lateral, 0.007 * sd),
        );
        pulv.append(&ellipsoid(pc, [0.011, 0.011, 0.011], 5, 8));
    }
    let hairs_d = leg_hairs(&cap, 12, 0.025, hash(leg, 4), dir);
    distal
        .visuals
        .push(out.vis(&seg("tarsus_distal"), dm, prov, "TARSUS"));
    distal
        .visuals
        .push(out.vis(&seg("tarsus_distal_hairs"), hairs_d, own, "BRISTLE"));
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
pub fn count_rows(p: &Part, contacts: usize) -> (usize, usize, usize) {
    fn walk(p: &Part, acc: &mut (usize, usize)) {
        if let (Some(j), true) = (&p.joint, p.physics) {
            let ds = j.dofs();
            let base = match j {
                Joint::Hinge { .. } => 5,
                Joint::Hinge2 { .. } => 4,
            };
            let springs = ds.iter().filter(|d| d.k > 0.0 || d.c > 0.0).count();
            let motors = ds.iter().filter(|d| d.motor.is_some()).count();
            acc.0 += base + springs + motors;
            acc.1 += base + springs;
        }
        for c in &p.children {
            walk(c, acc);
        }
    }
    let mut acc = (0, 0);
    walk(p, &mut acc);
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
