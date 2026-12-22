// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Writes a MuJoCo (3.17) MJCF model of the body from the same description as the Webots
//! PROTO (proto.rs): the same parts and frames, joints, ranges, springs, dampers, motors,
//! colliders, inertials, gustatory sites, eye cameras and appearances, with the same
//! geometric scale and mass rule.
//!
//! Joint mapping (D17 kept: joint zero is the neutral pose, so qpos = Webots position):
//! - HingeJoint -> one hinge joint in the child body;
//! - Hinge2Joint -> two hinge joints in the child body, in order. MuJoCo applies a body's
//!   joints in order and carries each later axis with the earlier rotations, which is the
//!   Hinge2Joint kinematics (axis 2 turns with axis 1);
//! - kinematic (physics-less) parts such as the wing hinge chain -> bodies with a negligible
//!   inertial whose joints the controller poses directly (qpos), as Webots poses them with
//!   position control.
//!
//! Every name carries `prefix`, so a female and a male body can share one world. Collision
//! filtering by `contype`/`conaffinity` replaces Webots' `selfCollision FALSE`: a body's
//! colliders do not touch each other, but touch the world and the other fly.
//!
//! Feet: the claw/pulvillus contact sphere of each distal tarsus sits on its own jointless,
//! massless body `<leg>_pretarsus` with an `<adhesion>` actuator `<leg>_adhesion`, so that
//! attachment pulls on the pad's contacts alone. The actuator's gain is one foot's pull-off
//! force at full claw flexion, [`FOOT_PULL_OFF_BW`] body weights of the model (Froude
//! scaling keeps adhesion over body weight at the real fly's value; tools/fly-pair-mujoco/
//! fly_feet.hpp has the derivation, the literature and the control). Without a controller
//! its control is 0: no adhesion.

/// One foot's pull-off force over body weight at full claw flexion: Bactrocera oleae females
/// pull off glass at 39.7 body weights with six feet (Rebora et al. 2020 Insects 11:189).
pub const FOOT_PULL_OFF_BW: f64 = 39.7 / 6.0;
/// Reach of the adhesion beyond contact (real mm): the pad's fluid film and hair compliance
/// (flybody's claws use the same 5 um; an estimate).
const PAD_REACH_MM: f64 = 0.005;

use crate::fly::{App, Dof, Geom, Inertial, Joint, Part};
use crate::math::*;
use crate::proto::{bounded, g, Cfg};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

pub struct MjcfText<'a> {
    pub model: &'a str,
    pub header: &'a str,
    /// Name prefix of every element (e.g. "f_" for the female, "m_" for the male).
    pub prefix: &'a str,
    /// Stand height of the thorax origin (real mm), as the PROTO's default translation.
    pub stand_z: f64,
    /// OBJ mesh directory relative to the directory of the top-level model file.
    pub mesh_dir: &'a str,
    /// Extra scale of the shared visual meshes (the male's length ratio, 1 for the female).
    pub vis_scale: f64,
    /// Collision bits: the body's colliders have `contype`, and collide with whatever has a
    /// bit of `conaffinity` (choose them so that the body never matches itself).
    pub contype: u32,
    pub conaffinity: u32,
    /// The cuticle's substance table (D45), kept as model text for the controller.
    pub description: &'a str,
}

/// Rotation as a MuJoCo quaternion (w x y z).
fn quat(m: &M3) -> String {
    let q = m3_quat(m);
    format!("{} {} {} {}", g(q[0]), g(q[1]), g(q[2]), g(q[3]))
}

fn v3(v: V3) -> String {
    format!("{} {} {}", g(v[0]), g(v[1]), g(v[2]))
}

/// Joint name of a DOF: the motor name, or the passive sensor's name without "_sensor".
pub fn joint_name(d: &Dof) -> String {
    match &d.motor {
        Some(m) => m.clone(),
        None => d.sensor.trim_end_matches("_sensor").to_string(),
    }
}

struct W<'a> {
    s: String,
    cfg: Cfg,
    t: &'a MjcfText<'a>,
    apps: HashMap<&'a str, &'a App>,
    /// Mesh file -> asset name, in first-use order.
    meshes: BTreeMap<String, String>,
    /// Appearance keys used, in first-use order.
    used_apps: Vec<String>,
    actuators: Vec<String>,
    /// One foot's pull-off force (model N).
    foot_force: f64,
}

/// Mass of a part and its descendants (real units, as the inertials are written).
fn total_mass(p: &Part) -> f64 {
    let own = if p.physics {
        bounded(&p.inertial).0
    } else {
        0.0
    };
    own + p.children.iter().map(total_mass).sum::<f64>()
}

/// Tarsal colliders rest on the substrate: they use the stiff `foot` contact class.
fn is_foot(p: &Part) -> bool {
    p.name.ends_with("_tarsus1") || p.name.ends_with("_tarsus_distal")
}

impl<'a> W<'a> {
    fn ln(&mut self, d: usize, t: &str) {
        for _ in 0..d {
            self.s.push_str("  ");
        }
        self.s.push_str(t);
        self.s.push('\n');
    }

    fn p(&self, name: &str) -> String {
        format!("{}{}", self.t.prefix, name)
    }

    fn len3(&self, v: V3) -> V3 {
        v.map(|x| self.cfg.len(x))
    }

    fn inertial(&mut self, d: usize, i: &Inertial, physics: bool) {
        if !physics {
            // kinematic part: posed by the controller, so its dynamics never matter; MuJoCo
            // still needs a positive inertial on a jointed body
            self.ln(
                d,
                &format!(
                    "<inertial pos=\"{}\" mass=\"1e-09\" diaginertia=\"1e-15 1e-15 1e-15\"/>",
                    v3(self.len3(i.c))
                ),
            );
            return;
        }
        let (m, inertia) = bounded(i);
        let im = inertia.map(|r| r.map(|x| self.cfg.inertia(x)));
        // principal axes: MuJoCo rejects a fullinertia whose smallest eigenvalue is below
        // mjEPS (1e-14), which the male's 0.88-scaled tarsi reach in model units
        // (eig_sym returns a right-handed basis, so it is a rotation)
        let (vals, vecs) = eig_sym(&im);
        self.ln(
            d,
            &format!(
                "<inertial pos=\"{}\" quat=\"{}\" mass=\"{}\" diaginertia=\"{} {} {}\"/>",
                v3(self.len3(i.c)),
                quat(&vecs),
                g(self.cfg.mass(m)),
                g(vals[0]),
                g(vals[1]),
                g(vals[2])
            ),
        );
    }

    fn visuals(&mut self, d: usize, p: &Part) {
        for (k, v) in p.visuals.iter().enumerate() {
            let stem = v.file.trim_end_matches(".obj").to_string();
            let asset = self.p(&format!("mesh_{stem}"));
            self.meshes.entry(v.file.clone()).or_insert(asset.clone());
            let key = if v.app.is_empty() {
                "DEFAULT".to_string()
            } else {
                v.app.clone()
            };
            if !self.used_apps.contains(&key) {
                self.used_apps.push(key.clone());
            }
            let mat = self.p(&format!("mat_{}", key.to_lowercase()));
            let name = self.p(&format!("{}_vis{k}", p.name));
            self.ln(
                d,
                &format!(
                    "<geom name=\"{name}\" class=\"{}visual\" mesh=\"{asset}\" material=\"{mat}\"/>",
                    self.t.prefix
                ),
            );
        }
    }

    fn colliders(&mut self, d: usize, p: &Part) {
        let class = format!(
            "{}{}",
            self.t.prefix,
            if is_foot(p) { "foot" } else { "collider" }
        );
        for (k, gm) in p.geoms.iter().enumerate() {
            let name = self.p(&format!("{}_col{k}", p.name));
            match gm {
                // the claw/pulvillus contact sphere: on the pretarsus body (see `pretarsus`)
                Geom::Sphere { .. } if is_foot(p) => {}
                Geom::Capsule(c) if c.height > 1e-4 => {
                    let a = normalize(c.axis);
                    let h = 0.5 * c.height;
                    let p0 = self.len3(sub(c.center, scale(a, h)));
                    let p1 = self.len3(add(c.center, scale(a, h)));
                    self.ln(
                        d,
                        &format!(
                            "<geom name=\"{name}\" class=\"{class}\" type=\"capsule\" fromto=\"{} {}\" size=\"{}\"/>",
                            v3(p0),
                            v3(p1),
                            g(self.cfg.len(c.radius))
                        ),
                    );
                }
                Geom::Capsule(c) => {
                    self.ln(
                        d,
                        &format!(
                            "<geom name=\"{name}\" class=\"{class}\" type=\"sphere\" pos=\"{}\" size=\"{}\"/>",
                            v3(self.len3(c.center)),
                            g(self.cfg.len(c.radius))
                        ),
                    );
                }
                Geom::Sphere { c, r } => {
                    self.ln(
                        d,
                        &format!(
                            "<geom name=\"{name}\" class=\"{class}\" type=\"sphere\" pos=\"{}\" size=\"{}\"/>",
                            v3(self.len3(*c)),
                            g(self.cfg.len(*r))
                        ),
                    );
                }
            }
        }
    }

    /// The pretarsus of a distal tarsus: its claw/pulvillus contact sphere and adhesion.
    fn pretarsus(&mut self, d: usize, p: &Part) {
        let Some(leg) = p.name.strip_suffix("_tarsus_distal") else {
            return;
        };
        for gm in &p.geoms {
            let Geom::Sphere { c, r } = gm else { continue };
            let body = self.p(&format!("{leg}_pretarsus"));
            let pad = self.p(&format!("{leg}_pad"));
            self.ln(d, &format!("<body name=\"{body}\">"));
            self.ln(
                d + 1,
                &format!(
                    "<geom name=\"{pad}\" class=\"{}pad\" type=\"sphere\" pos=\"{}\" size=\"{}\"/>",
                    self.t.prefix,
                    v3(self.len3(*c)),
                    g(self.cfg.len(*r))
                ),
            );
            self.ln(d, "</body>");
            // the control is the attached fraction of the pads plus that of the claws
            self.actuators.push(format!(
                "<adhesion name=\"{}\" body=\"{body}\" ctrlrange=\"0 2\" gain=\"{}\"/>",
                self.p(&format!("{leg}_adhesion")),
                g(self.foot_force)
            ));
        }
    }

    /// Gustatory sensillum sites (a segment site as a capsule site between its ends).
    fn sites(&mut self, d: usize, p: &Part) {
        let r = g(self.cfg.len(0.01));
        for st in &p.sites {
            let name = self.p(&format!("GUST_{}", st.name.to_uppercase()));
            match st.end {
                Some(e) if norm(sub(e, st.pos)) > 1e-4 => {
                    let (a, b) = (self.len3(st.pos), self.len3(e));
                    self.ln(
                        d,
                        &format!(
                            "<site name=\"{name}\" class=\"{}gust\" type=\"capsule\" fromto=\"{} {}\" size=\"{r}\"/>",
                            self.t.prefix,
                            v3(a),
                            v3(b)
                        ),
                    );
                }
                _ => {
                    let at = self.len3(st.pos);
                    self.ln(
                        d,
                        &format!(
                            "<site name=\"{name}\" class=\"{}gust\" pos=\"{}\" size=\"{r}\"/>",
                            self.t.prefix,
                            v3(at)
                        ),
                    );
                }
            }
        }
    }

    /// Eye cameras. Webots cameras look along +x with y left and z up; MuJoCo cameras look
    /// along -z with y up, so the MuJoCo frame's x = -y, y = z (Webots camera axes).
    fn cameras(&mut self, d: usize, p: &Part) {
        for cam in &p.cameras {
            let r = cam.pose.r;
            let xm = scale(col(&r, 1), -1.0);
            let ym = col(&r, 2);
            let aspect = cam.height as f64 / cam.width.max(1) as f64;
            let fovy = 2.0 * ((0.5 * cam.fov_h).tan() * aspect).atan();
            let name = self.p(&cam.name);
            self.ln(
                d,
                &format!(
                    "<camera name=\"{name}\" pos=\"{}\" xyaxes=\"{} {}\" fovy=\"{}\" resolution=\"{} {}\"/>",
                    v3(self.len3(cam.pose.t)),
                    v3(xm),
                    v3(ym),
                    g(fovy.to_degrees()),
                    cam.width,
                    cam.height
                ),
            );
        }
    }

    /// One hinge joint. `axis` and `anchor` are in the parent frame at the neutral pose;
    /// MuJoCo wants them in the child body frame.
    fn hinge(&mut self, d: usize, c: &Part, dof: &Dof, axis_parent: V3, anchor_parent: V3) {
        let rt = transpose(&c.pose.r);
        let axis = normalize(mvec(&rt, axis_parent));
        let pos = mvec(&rt, sub(anchor_parent, c.pose.t));
        let name = self.p(&joint_name(dof));
        let mut s = format!(
            "<joint name=\"{name}\" type=\"hinge\" pos=\"{}\" axis=\"{}\" range=\"{} {}\"",
            v3(self.len3(pos)),
            v3(axis),
            g(dof.lo - dof.pos),
            g(dof.hi - dof.pos)
        );
        if c.physics {
            if dof.k > 0.0 {
                let _ = write!(s, " stiffness=\"{}\"", g(self.cfg.k(dof.k)));
            }
            if dof.c > 0.0 {
                let _ = write!(s, " damping=\"{}\"", g(self.cfg.c(dof.c)));
            }
            // A numerical stabiliser, not anatomy. TiTa and TaTa carry the lightest links of
            // the model (TaTa inertia about 2e-12 kg m^2 at 4.1e-5 N m/rad: omega*dt = 1.15 at
            // the arena's 0.25 ms step; TiTa 1.2e-11) and the feet's adhesion, several body
            // weights at a pad with 1/2000 of the fly's mass, made the whole stance shake
            // (13-82 mm/s under a 10 Hz claw-flexor drive; tools/fly-pair-mujoco foot tests).
            // 1e-10 kg m^2 of armature takes TaTa to omega*dt = 0.16 (TiTa 0.05); with 1e-11
            // (TaTa 0.46) a limp fly still slid head down on the wall (0.1-0.7 mm in 1 s).
            // Both joints stay heavily overdamped (damping ratio 18 at TaTa, 270 at TiTa): their
            // slow time constant, damping over stiffness, is unchanged, and the added fast one,
            // armature over damping, is 16 us (TaTa) and 3 us (TiTa) of fly time, against
            // muscle activation in ms. The muscle-only stepping clip of the foot tests
            // (walk) compares lift-off, swing and peak joint speeds with and without it.
            if name.ends_with("_tita") || name.ends_with("_tata") {
                s.push_str(" armature=\"1e-10\"");
            }
        } else {
            // posed by the controller every step: no limit fight with the pose it sets, and a
            // small armature so the negligible link inertia does not swing between poses
            s = s.replace(" range=", " limited=\"false\" armature=\"1e-12\" range=");
        }
        s.push_str("/>");
        self.ln(d, &s);
        if let (Some(m), true) = (&dof.motor, c.physics) {
            let t = g(self.cfg.tau(dof.tau));
            self.actuators.push(format!(
                "<motor name=\"{}\" joint=\"{name}\" ctrlrange=\"-{t} {t}\"/>",
                self.p(m)
            ));
        }
    }

    fn body(&mut self, d: usize, c: &Part) {
        self.ln(
            d,
            &format!(
                "<body name=\"{}\" pos=\"{}\" quat=\"{}\">",
                self.p(&c.name),
                v3(self.len3(c.pose.t)),
                quat(&c.pose.r)
            ),
        );
        match &c.joint {
            Some(Joint::Hinge { anchor, d: dof }) => {
                self.hinge(d + 1, c, dof, dof.axis, *anchor);
            }
            Some(Joint::Hinge2 { anchor, d1, d2 }) => {
                self.hinge(d + 1, c, d1, d1.axis, *anchor);
                // axis 2 at the neutral pose: the zero-configuration axis turned by axis 1
                let a2 = mvec(&rot(d1.axis, d1.pos), d2.axis);
                self.hinge(d + 1, c, d2, a2, *anchor);
            }
            None => {}
        }
        self.contents(d + 1, c);
        self.ln(d, "</body>");
    }

    fn contents(&mut self, d: usize, p: &Part) {
        self.inertial(d, &p.inertial, p.physics);
        self.visuals(d, p);
        self.colliders(d, p);
        self.sites(d, p);
        self.cameras(d, p);
        self.pretarsus(d, p);
        for c in &p.children {
            self.body(d, c);
        }
    }
}

/// Writes the body as a MuJoCo model file that a world includes (`<include file=...>`), or
/// that loads on its own. Returns the MJCF text.
pub fn write(root: &Part, apps: &[App], cfg: Cfg, t: &MjcfText) -> String {
    let mut w = W {
        s: String::new(),
        cfg,
        t,
        apps: apps.iter().map(|a| (a.key.as_str(), a)).collect(),
        meshes: BTreeMap::new(),
        used_apps: Vec::new(),
        actuators: Vec::new(),
        foot_force: FOOT_PULL_OFF_BW * cfg.mass(total_mass(root)) * 9.81,
    };
    // body first (collects meshes, materials and actuators), then the file around it
    w.ln(
        2,
        &format!(
            "<body name=\"{}\" pos=\"0 0 {}\" childclass=\"{}fly\">",
            w.p(&root.name),
            g(cfg.len(t.stand_z)),
            t.prefix
        ),
    );
    w.ln(3, &format!("<freejoint name=\"{}root\"/>", t.prefix));
    w.contents(3, root);
    w.ln(2, "</body>");
    let body = std::mem::take(&mut w.s);

    let mut s = String::new();
    let _ = writeln!(s, "<mujoco model=\"{}\">", t.model);
    for l in t.header.lines() {
        let l = l.replace("--", "- -");
        let _ = writeln!(s, "  <!-- {l} -->");
    }
    s.push_str("  <default>\n");
    let _ = writeln!(s, "    <default class=\"{}fly\">", t.prefix);
    let _ = writeln!(
        s,
        "      <default class=\"{}visual\"><geom type=\"mesh\" contype=\"0\" conaffinity=\"0\" group=\"1\" density=\"0\"/></default>",
        t.prefix
    );
    let _ = writeln!(
        s,
        "      <default class=\"{}collider\"><geom contype=\"{}\" conaffinity=\"{}\" group=\"3\" condim=\"3\" rgba=\"0.9 0.2 0.2 0.4\"/></default>",
        t.prefix, t.contype, t.conaffinity
    );
    // the tarsi and pads meet the substrate through stiff contacts (time constant two steps
    // of 0.25 ms): with MuJoCo's default 20 ms a leg's small mass sinks 2 mm into the table
    // under the stance load, and adhesion would draw the feet in further
    let foot = format!(
        "contype=\"{}\" conaffinity=\"{}\" group=\"3\" condim=\"3\" priority=\"1\" solref=\"0.0005 1\" solimp=\"0.95 0.99 0.0001\"",
        t.contype, t.conaffinity
    );
    let _ = writeln!(
        s,
        "      <default class=\"{}foot\"><geom {foot} rgba=\"0.9 0.2 0.2 0.4\"/></default>",
        t.prefix
    );
    let reach = g(cfg.len(PAD_REACH_MM));
    let _ = writeln!(
        s,
        "      <default class=\"{}pad\"><geom {foot} mass=\"0\" margin=\"{reach}\" gap=\"{reach}\" rgba=\"0.95 0.6 0.2 0.5\"/></default>",
        t.prefix
    );
    let _ = writeln!(
        s,
        "      <default class=\"{}gust\"><site group=\"5\" rgba=\"0.2 0.6 1 0.6\"/></default>",
        t.prefix
    );
    s.push_str("    </default>\n  </default>\n");

    // assets: meshes (scaled to the model), textures and materials (PBR -> Phong-like)
    s.push_str("  <asset>\n");
    let k = g(cfg.len(t.vis_scale));
    for (file, name) in &w.meshes {
        let _ = writeln!(
            s,
            "    <mesh name=\"{name}\" file=\"{}/{file}\" scale=\"{k} {k} {k}\" inertia=\"shell\"/>",
            t.mesh_dir
        );
    }
    for key in &w.used_apps {
        let app = w.apps.get(key.as_str()).copied().cloned().unwrap_or(App {
            key: key.clone(),
            color: [0.6, 0.45, 0.25],
            tex: None,
            normal: None,
            roughness: 0.5,
        });
        let mat = format!("{}mat_{}", t.prefix, key.to_lowercase());
        // glossy chitin and wing membrane: specular and shininess from the PBR roughness
        let shin = (1.0 - app.roughness).clamp(0.0, 1.0);
        let spec = 0.15 + 0.45 * shin;
        let wing = key.starts_with("WING");
        let alpha = if wing { 0.55 } else { 1.0 };
        match &app.tex {
            Some(tex) => {
                let tname = format!("{}tex_{}", t.prefix, tex.trim_end_matches(".png"));
                let _ = writeln!(
                    s,
                    "    <texture name=\"{tname}\" type=\"2d\" file=\"{}/textures/{tex}\"/>",
                    t.mesh_dir
                );
                let _ = writeln!(
                    s,
                    "    <material name=\"{mat}\" texture=\"{tname}\" rgba=\"{} {} {} {}\" specular=\"{}\" shininess=\"{}\"/>",
                    g(app.color[0]),
                    g(app.color[1]),
                    g(app.color[2]),
                    g(alpha),
                    g(spec),
                    g(shin)
                );
            }
            None => {
                let _ = writeln!(
                    s,
                    "    <material name=\"{mat}\" rgba=\"{} {} {} {}\" specular=\"{}\" shininess=\"{}\"/>",
                    g(app.color[0]),
                    g(app.color[1]),
                    g(app.color[2]),
                    g(alpha),
                    g(spec),
                    g(shin)
                );
            }
        }
    }
    s.push_str("  </asset>\n");
    s.push_str("  <worldbody>\n");
    s.push_str(&body);
    s.push_str("  </worldbody>\n");
    if !w.actuators.is_empty() {
        s.push_str("  <actuator>\n");
        for a in &w.actuators {
            let _ = writeln!(s, "    {a}");
        }
        s.push_str("  </actuator>\n");
    }
    // the PROTO's description field: the cuticle's surface chemistry (D45), keyed by the
    // root body so that a controller finds the table of whatever body a contact touches
    s.push_str("  <custom>\n");
    let _ = writeln!(
        s,
        "    <text name=\"nm:{}\" data=\"{}\"/>",
        w.p(&root.name),
        t.description
    );
    s.push_str("  </custom>\n");
    s.push_str("</mujoco>\n");
    s
}
