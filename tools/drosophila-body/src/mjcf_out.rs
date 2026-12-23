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
//! Feet: the claw/pulvillus contact sphere of each distal tarsus sits on its own body
//! `<leg>_pretarsus` with an `<adhesion>` actuator `<leg>_adhesion`, so that attachment pulls
//! on the pad's contacts alone. The actuator's gain is one foot's pull-off force at full claw
//! flexion, [`FOOT_PULL_OFF_BW`] body weights of the model (Froude scaling keeps adhesion
//! over body weight at the real fly's value; tools/fly-pair-mujoco/fly_feet.hpp has the
//! derivation, the literature and the control). Without a controller its control is 0: no
//! adhesion.
//!
//! Claw flexor tendon (a body change of the MuJoCo model only; the Webots PROTO follows
//! later): the pretarsus slides on its distal tarsus towards the TaTa joint (`<leg>_utr`,
//! [`UTR_TRAVEL_MM`]), pulled by `<leg>_ltm_pull`, a motor whose control is the long tendon
//! muscle's TiTa torque and whose gear is one over that tendon's moment arm at TiTa, so the
//! one muscle pulls the pretarsus with its own tension (torque / moment arm) and has no
//! second strength. The claw flexor's tendon retracts the unguitractor plate, flexes the
//! claws and moves the pads (Federle et al. 2001 PNAS 98:6215, doi:10.1073/pnas.111139298;
//! on pull to the tendon the tarsal chain bends, Frantsevich and Gorb 2004 Arthropod Struct
//! Dev 33:77, doi:10.1016/j.asd.2003.10.003; flies: Niederegger and Gorb 2003 J Insect
//! Physiol 49:611, doi:10.1016/s0022-1910(03)00048-9, who pulled the claw flexor tendon of
//! fly legs and found resilin springs returning the chain). With the pad held on a surface,
//! the pull is the pad's shear towards the body.

/// One foot's pull-off force over body weight at full claw flexion: Bactrocera oleae females
/// pull off glass at 39.7 body weights with six feet (Rebora et al. 2020 Insects 11:189).
pub const FOOT_PULL_OFF_BW: f64 = 39.7 / 6.0;
/// Reach of the adhesion beyond contact (real mm): the pad's fluid film and hair compliance
/// (flybody's claws use the same 5 um; an estimate).
const PAD_REACH_MM: f64 = 0.005;
/// Pretarsus (claws, pulvilli, unguitractor plate) share of the distal tarsus's mass (an
/// estimate); the distal tarsus keeps the rest. Its written mass is raised to the mass floor
/// (`bounded`) anyway, so in the XML the leg gains the pretarsus's mass (about 5 % of the
/// distal tarsus's written mass).
const PRETARSUS_MASS_SHARE: f64 = 0.1;
/// Travel of the pretarsus towards the TaTa joint under the claw flexor's pull (real mm; an
/// estimate, about a third of the pad's radius).
pub const UTR_TRAVEL_MM: f64 = 0.010;
/// The resilin return spring's force at full travel over one foot's pull-off force (an
/// estimate: weak against the claw flexor, whose full tension is over a third of it).
const UTR_RETURN_SHARE: f64 = 0.005;
/// Time constant of the pretarsus's travel limits (model s): a numerical-stability setting,
/// not a biological parameter. Four steps of the arena's 0.0625 ms: at two steps (MuJoCo's
/// stability edge) the limit rang and the body chattered at over 50 Hz for the first 0.7 s
/// on the floor (foot tests, round 10, 4d); at four the chatter is gone. The softer limit
/// lets the pretarsus run past its 10 um travel (itself an estimate) under the tendon's pull:
/// median 0.5-0.6 um real, peak about 2 um (at two steps: about 0.1 and 0.3-1.2 um).
const UTR_LIMIT_TIMECONST: f64 = 0.00025;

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
    /// Per leg ("lf" ...): the tibia collider's radius (model m), the long tendon's moment
    /// arm at TiTa (the tendon runs along the tibia's wall), and the TiTa motor's limit.
    tibia_radius: HashMap<String, f64>,
    tita_limit: HashMap<String, f64>,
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

/// A distal tarsus with a claw/pulvillus contact sphere carries a pretarsus.
fn has_pretarsus(p: &Part) -> bool {
    p.name.ends_with("_tarsus_distal") && p.geoms.iter().any(|g| matches!(g, Geom::Sphere { .. }))
}

/// Tarsal colliders rest on the substrate: they use the stiff `foot` contact class.
fn is_foot(p: &Part) -> bool {
    p.name.ends_with("_tarsus1") || p.name.ends_with("_tarsus_distal")
}

/// The trunk's cuticle visuals (head capsule, compound eyes, thorax, abdominal segments)
/// collide through their own meshes, which MuJoCo takes as convex hulls, in place of the
/// part's fitted capsule (a MuJoCo-only body change, 23 Dec 2026; the Webots PROTO keeps its
/// capsules). The fitted capsules (radius the 75th-80th percentile of the radial distances)
/// left up to 196 um (real; thorax), 105 um (head) and 81 um (abdomen) of the cuticle outside
/// the collider, so another fly could sit inside the visible body. Bristles, halteres,
/// antennae, aristae, ocelli and genitalia stay visual only (thin or compliant). The masses
/// and inertias are the parts' own `<inertial>`s and do not change (density 0).
fn is_hull_cuticle(p: &Part, app: &str) -> bool {
    matches!(p.name.as_str(), "thorax" | "head" | "abdomen")
        && matches!(
            app,
            "THORAX" | "HEAD" | "EYE" | "ABDOMEN" | "ABDOMEN_DARK" | "ABDOMEN_TIP"
        )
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
        if let Some(leg) = p.name.strip_suffix("_tibia") {
            if let Some(Geom::Capsule(c)) = p.geoms.first() {
                let r = self.cfg.len(c.radius);
                self.tibia_radius.insert(leg.to_string(), r);
            }
        }
        let class = format!(
            "{}{}",
            self.t.prefix,
            if is_foot(p) { "foot" } else { "collider" }
        );
        let hulls: Vec<_> = p
            .visuals
            .iter()
            .filter(|v| is_hull_cuticle(p, &v.app))
            .collect();
        if !hulls.is_empty() {
            // the trunk collides through its own cuticle (see `is_hull_cuticle`)
            for (k, v) in hulls.iter().enumerate() {
                let stem = v.file.trim_end_matches(".obj");
                let asset = self.p(&format!("mesh_{stem}"));
                let name = self.p(&format!("{}_col{k}", p.name));
                self.ln(
                    d,
                    &format!(
                        "<geom name=\"{name}\" class=\"{class}\" type=\"mesh\" mesh=\"{asset}\" density=\"0\"/>"
                    ),
                );
            }
            return;
        }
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

    /// The pretarsus of a distal tarsus: its claw/pulvillus contact sphere and adhesion, its
    /// travel towards the TaTa joint and the claw flexor's pull on it.
    fn pretarsus(&mut self, d: usize, p: &Part) {
        let Some(leg) = p.name.strip_suffix("_tarsus_distal") else {
            return;
        };
        for gm in &p.geoms {
            let Geom::Sphere { c, r } = gm else { continue };
            let body = self.p(&format!("{leg}_pretarsus"));
            let pad = self.p(&format!("{leg}_pad"));
            let at = self.len3(*c);
            // towards the TaTa joint (the distal tarsus's origin), along the tarsus
            let axis = normalize(scale(at, -1.0));
            let travel = self.cfg.len(UTR_TRAVEL_MM);
            let mass = PRETARSUS_MASS_SHARE * self.cfg.mass(p.inertial.m);
            // a sphere of the pad's radius, at least MuJoCo's bound for a moving body (it
            // only slides on the distal tarsus, so its turning inertia barely matters)
            let inertia = (0.4 * mass * self.cfg.len(*r).powi(2)).max(1e-14);
            let k = UTR_RETURN_SHARE * self.foot_force / travel;
            let damping = 2.0 * (k * mass).sqrt();
            self.ln(d, &format!("<body name=\"{body}\">"));
            self.ln(
                d + 1,
                &format!(
                    "<joint name=\"{}\" type=\"slide\" pos=\"{}\" axis=\"{}\" range=\"0 {}\" stiffness=\"{}\" damping=\"{}\" solreflimit=\"{} 1\" solimplimit=\"0.99 0.999 1e-06\"/>",
                    self.p(&format!("{leg}_utr")),
                    v3(at),
                    v3(axis),
                    g(travel),
                    g(k),
                    g(damping),
                    g(UTR_LIMIT_TIMECONST)
                ),
            );
            self.ln(
                d + 1,
                &format!(
                    "<inertial pos=\"{}\" mass=\"{}\" diaginertia=\"{} {} {}\"/>",
                    v3(at),
                    g(mass),
                    g(inertia),
                    g(inertia),
                    g(inertia)
                ),
            );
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
            // the control is the long tendon muscle's TiTa torque (model N m); the gear makes
            // it the tendon's tension
            let arm = self.tibia_radius.get(leg).copied().unwrap_or(0.0);
            let limit = self.tita_limit.get(leg).copied().unwrap_or(0.0);
            if arm > 0.0 && limit > 0.0 {
                self.actuators.push(format!(
                    "<motor name=\"{}\" joint=\"{}\" gear=\"{}\" ctrlrange=\"0 {}\"/>",
                    self.p(&format!("{leg}_ltm_pull")),
                    self.p(&format!("{leg}_utr")),
                    g(1.0 / arm),
                    g(limit)
                ));
            }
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
            // No armature on TiTa and TaTa: they carry the lightest links of the model (TaTa
            // inertia about 2e-12 kg m^2 at 4.1e-5 N m/rad, TiTa 1.2e-11), so the arena runs a
            // 0.0625 ms step instead (TaTa omega*dt 0.29; at 0.25 ms it was 1.15 and the
            // adhesive stance shook at 13-82 mm/s). Armature (1e-11 or 1e-10 kg m^2) was tried
            // and rejected: with the feet attached it made the tarsi ring (peak TaTa speed 8-10
            // rad/s against 1.1 in the converged run, FTi 8.5 against 1.2; tools/fly-pair-mujoco
            // foot tests, walk), and it held a limp fly on a wall that slides in the converged run.
        } else {
            // posed by the controller every step: no limit fight with the pose it sets, and a
            // small armature so the negligible link inertia does not swing between poses
            s = s.replace(" range=", " limited=\"false\" armature=\"1e-12\" range=");
        }
        s.push_str("/>");
        self.ln(d, &s);
        if let (Some(m), true) = (&dof.motor, c.physics) {
            if let Some(leg) = m.strip_suffix("_tita") {
                self.tita_limit
                    .insert(leg.to_string(), self.cfg.tau(dof.tau));
            }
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
        if p.physics && has_pretarsus(p) {
            // the pretarsus takes its share of the distal tarsus's mass (see `pretarsus`)
            let f = 1.0 - PRETARSUS_MASS_SHARE;
            let rest = Inertial {
                m: p.inertial.m * f,
                c: p.inertial.c,
                i: mscale(&p.inertial.i, f),
            };
            self.inertial(d, &rest, p.physics);
        } else {
            self.inertial(d, &p.inertial, p.physics);
        }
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
        tibia_radius: HashMap::new(),
        tita_limit: HashMap::new(),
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
    // body changes of the MuJoCo model that the PROTO does not have yet
    for l in [
        "MuJoCo body change (not yet in the Webots PROTO): each pretarsus slides on its distal",
        "tarsus towards the TaTa joint (<leg>_utr, 10 um real), pulled by the claw flexor's",
        "tendon (<leg>_ltm_pull: control = the long tendon muscle's TiTa torque, gear = 1 / its",
        "moment arm, the tibia's radius), and carries a tenth of the distal tarsus's mass.",
    ] {
        let _ = writeln!(s, "  <!-- {l} -->");
    }
    s.push_str("  <default>\n");
    let _ = writeln!(s, "    <default class=\"{}fly\">", t.prefix);
    let _ = writeln!(
        s,
        "      <default class=\"{}visual\"><geom type=\"mesh\" contype=\"0\" conaffinity=\"0\" group=\"1\" density=\"0\"/></default>",
        t.prefix
    );
    // the tarsi and pads meet the substrate through stiff contacts (time constant two steps
    // of 0.25 ms): with MuJoCo's default 20 ms a leg's small mass sinks 2 mm into the table
    // under the stance load, and adhesion would draw the feet in further
    let foot = format!(
        "contype=\"{}\" conaffinity=\"{}\" group=\"3\" condim=\"3\" priority=\"1\" solref=\"0.0005 1\" solimp=\"0.95 0.99 0.0001\"",
        t.contype, t.conaffinity
    );
    // the rest of the cuticle meets the world and the other fly through the same stiff
    // contact (23 Dec 2026): with MuJoCo's default 20 ms the female's abdomen and the male's
    // thorax sat 70-84 um (real) inside each other in the fly-pair preview, where the male
    // lay on her (tools/fly-pair-mujoco/tests foot_adhesion_tests fly_contact)
    let _ = writeln!(
        s,
        "      <default class=\"{}collider\"><geom {foot} rgba=\"0.9 0.2 0.2 0.4\"/></default>",
        t.prefix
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
