// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Writes the Webots R2027a PROTO from the body description, applying the geometric scale
//! and the mass-scaling rule.

use crate::fly::{App, Dof, Geom, Inertial, Joint, Part, BOUND_INERTIA, BOUND_MASS};
use crate::math::*;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// Scaling: lengths x `s`; masses x s^p (p = 2 or 3); dynamic similarity under fixed
/// gravity (Froude): torques and stiffness x s^(p+1), damping x s^(p+1.5), speeds / sqrt(s).
#[derive(Clone, Copy, Debug)]
pub struct Cfg {
    pub s: f64,
    pub p: f64,
}

impl Cfg {
    pub fn len(&self, mm: f64) -> f64 {
        mm * self.s * 1e-3
    }
    pub fn mass(&self, g: f64) -> f64 {
        g * 1e-3 * self.s.powf(self.p)
    }
    pub fn inertia(&self, gmm2: f64) -> f64 {
        gmm2 * 1e-9 * self.s.powf(self.p + 2.0)
    }
    pub fn k(&self, k: f64) -> f64 {
        k * 1e-9 * self.s.powf(self.p + 1.0)
    }
    pub fn c(&self, c: f64) -> f64 {
        c * 1e-9 * self.s.powf(self.p + 1.5)
    }
    pub fn tau(&self, t: f64) -> f64 {
        t * self.s.powf(self.p + 1.0)
    }
    pub fn vel(&self, v: f64) -> f64 {
        v / self.s.sqrt()
    }
}

/// Compact number formatting for VRML.
pub fn g(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return "0".into();
    }
    let a = x.abs();
    let s = if (1e-3..1e5).contains(&a) {
        let s = format!("{x:.7}");
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        if s == "-0" {
            "0".to_string()
        } else {
            s
        }
    } else {
        format!("{x:.6e}")
    };
    s
}

fn v3(v: V3) -> String {
    format!("{} {} {}", g(v[0]), g(v[1]), g(v[2]))
}

fn rotation(m: &M3) -> String {
    let (ax, ang) = m3_axis_angle(m);
    if ang.abs() < 1e-12 {
        "0 0 1 0".into()
    } else {
        format!("{} {} {} {}", g(ax[0]), g(ax[1]), g(ax[2]), g(ang))
    }
}

/// Rotation taking +z onto `axis` (Webots capsules are aligned with z).
fn z_to(axis: V3) -> M3 {
    let a = normalize(axis);
    let z = [0.0, 0.0, 1.0];
    let c = cross(z, a);
    let s = norm(c);
    let d = dot(z, a);
    if s < 1e-12 {
        return if d > 0.0 {
            ident()
        } else {
            rot([1.0, 0.0, 0.0], std::f64::consts::PI)
        };
    }
    rot(c, s.atan2(d))
}

struct W<'a> {
    s: String,
    cfg: Cfg,
    apps: HashMap<&'a str, &'a App>,
    defined: HashSet<String>,
    mesh_dir: String,
    physical_hinge2: bool,
    /// Extra scale of the shared visual meshes (the male's length ratio, 1 for the female).
    vis_scale: f64,
}

impl<'a> W<'a> {
    fn ln(&mut self, d: usize, t: &str) {
        for _ in 0..d {
            self.s.push_str("  ");
        }
        self.s.push_str(t);
        self.s.push('\n');
    }

    fn appearance(&mut self, d: usize, key: &str) {
        let def = format!("{key}_APP");
        if self.defined.contains(&def) {
            self.ln(d, &format!("appearance USE {def}"));
            return;
        }
        self.defined.insert(def.clone());
        let app = self.apps.get(key).copied().cloned().unwrap_or(App {
            key: key.into(),
            color: [0.6, 0.45, 0.25],
            tex: None,
            normal: None,
            roughness: 0.5,
        });
        self.ln(d, &format!("appearance DEF {def} PBRAppearance {{"));
        self.ln(d + 1, &format!("baseColor {}", v3(app.color)));
        if let Some(t) = &app.tex {
            let url = format!("{}/textures/{t}", self.mesh_dir);
            self.ln(
                d + 1,
                &format!("baseColorMap ImageTexture {{ url [ \"{url}\" ] }}"),
            );
        }
        if let Some(t) = &app.normal {
            let url = format!("{}/textures/{t}", self.mesh_dir);
            self.ln(
                d + 1,
                &format!("normalMap ImageTexture {{ url [ \"{url}\" ] }}"),
            );
            self.ln(d + 1, "normalMapFactor 0.8");
        }
        self.ln(d + 1, &format!("roughness {}", g(app.roughness)));
        self.ln(d + 1, "metalness 0");
        self.ln(d, "}");
    }

    fn visuals(&mut self, d: usize, p: &Part) {
        if p.visuals.is_empty() {
            return;
        }
        let k = g(self.cfg.len(self.vis_scale));
        // DEF <PART>_VIS: the eye cameras' controller hides the head, proboscis, thorax and
        // front coxae from the eyes (NeuroMechFly v2 vision.yaml hidden_segments)
        self.ln(
            d,
            &format!(
                "DEF {}_VIS Transform {{ scale {k} {k} {k} children [",
                p.name.to_uppercase()
            ),
        );
        for v in &p.visuals {
            self.ln(d + 1, "Shape {");
            self.appearance(d + 2, &v.app);
            let url = format!("{}/{}", self.mesh_dir, v.file);
            self.ln(d + 2, &format!("geometry Mesh {{ url [ \"{url}\" ] }}"));
            self.ln(d + 1, "}");
        }
        self.ln(d, "] }");
    }

    fn bounding(&mut self, d: usize, p: &Part) {
        if p.geoms.is_empty() {
            return;
        }
        self.ln(d, "boundingObject Group { children [");
        for gm in &p.geoms {
            match gm {
                Geom::Capsule(c) => {
                    let r = z_to(c.axis);
                    self.ln(
                        d + 1,
                        &format!(
                            "Pose {{ translation {} rotation {} children [ Capsule {{ height {} radius {} subdivision 10 }} ] }}",
                            v3(c.center.map(|x| self.cfg.len(x))),
                            rotation(&r),
                            g(self.cfg.len(c.height.max(1e-6))),
                            g(self.cfg.len(c.radius))
                        ),
                    );
                }
                Geom::Sphere { c, r } => {
                    self.ln(
                        d + 1,
                        &format!(
                            "Pose {{ translation {} children [ Sphere {{ radius {} subdivision 2 }} ] }}",
                            v3(c.map(|x| self.cfg.len(x))),
                            g(self.cfg.len(*r))
                        ),
                    );
                }
            }
        }
        self.ln(d, "] }");
    }

    fn physics(&mut self, d: usize, i: &Inertial) {
        let (m, inertia) = bounded(i);
        let im = inertia.map(|r| r.map(|x| self.cfg.inertia(x)));
        self.ln(d, "physics Physics {");
        self.ln(d + 1, "density -1");
        self.ln(d + 1, &format!("mass {}", g(self.cfg.mass(m))));
        self.ln(
            d + 1,
            &format!("centerOfMass [ {} ]", v3(i.c.map(|x| self.cfg.len(x)))),
        );
        self.ln(
            d + 1,
            &format!(
                "inertiaMatrix [ {} {} {}, {} {} {} ]",
                g(im[0][0]),
                g(im[1][1]),
                g(im[2][2]),
                g(im[0][1]),
                g(im[0][2]),
                g(im[1][2])
            ),
        );
        self.ln(d, "}");
    }

    /// Joint parameters. Webots joint springs pull toward position 0, so the joint zero is
    /// the neutral pose: `position` stays at its default 0, the endPoint is already posed at
    /// neutral, and the stops are written relative to the neutral angle (D17). `axis` is the
    /// axis in the parent frame at the neutral pose.
    fn params(
        &mut self,
        d: usize,
        kind: &str,
        dof: &Dof,
        axis: V3,
        anchor: Option<V3>,
        physical: bool,
    ) {
        self.ln(d, &format!("{kind} {{"));
        self.ln(d + 1, &format!("axis {}", v3(axis)));
        if let Some(a) = anchor {
            self.ln(d + 1, &format!("anchor {}", v3(a.map(|x| self.cfg.len(x)))));
        }
        if physical {
            self.ln(d + 1, &format!("minStop {}", g(dof.lo - dof.pos)));
            self.ln(d + 1, &format!("maxStop {}", g(dof.hi - dof.pos)));
            if dof.k > 0.0 {
                self.ln(d + 1, &format!("springConstant {}", g(self.cfg.k(dof.k))));
            }
            if dof.c > 0.0 {
                self.ln(d + 1, &format!("dampingConstant {}", g(self.cfg.c(dof.c))));
            }
        }
        self.ln(d, "}");
    }

    fn devices(&mut self, d: usize, field: &str, dof: &Dof) {
        self.ln(d, &format!("{field} ["));
        if let Some(m) = &dof.motor {
            self.ln(d + 1, "RotationalMotor {");
            self.ln(d + 2, &format!("name \"{m}\""));
            self.ln(d + 2, &format!("maxTorque {}", g(self.cfg.tau(dof.tau))));
            self.ln(d + 2, &format!("maxVelocity {}", g(self.cfg.vel(dof.vmax))));
            self.ln(d + 2, &format!("minPosition {}", g(dof.lo - dof.pos)));
            self.ln(d + 2, &format!("maxPosition {}", g(dof.hi - dof.pos)));
            self.ln(d + 1, "}");
        }
        self.ln(
            d + 1,
            &format!("PositionSensor {{ name \"{}\" }}", dof.sensor),
        );
        self.ln(d, "]");
    }

    /// Gustatory sensillum sites as named empty Pose nodes (a segment site at its midpoint;
    /// both ends are in body_spec.json).
    /// Eye cameras (NeuroMechFly v2): Webots Camera devices, DEF <NAME> for the controller.
    fn cameras(&mut self, d: usize, p: &Part) {
        for cam in &p.cameras {
            self.ln(d, &format!("DEF {} Camera {{", cam.name.to_uppercase()));
            self.ln(
                d + 1,
                &format!("translation {}", v3(cam.pose.t.map(|x| self.cfg.len(x)))),
            );
            self.ln(d + 1, &format!("rotation {}", rotation(&cam.pose.r)));
            self.ln(d + 1, &format!("name \"{}\"", cam.name));
            self.ln(d + 1, &format!("fieldOfView {}", g(cam.fov_h)));
            self.ln(d + 1, &format!("width {}", cam.width));
            self.ln(d + 1, &format!("height {}", cam.height));
            // near plane well inside the head: the eye surface is hidden from the camera
            self.ln(d + 1, &format!("near {}", g(self.cfg.len(0.02))));
            self.ln(d, "}");
        }
    }

    fn sites(&mut self, d: usize, p: &Part) {
        for st in &p.sites {
            let at = match st.end {
                Some(e) => scale(add(st.pos, e), 0.5),
                None => st.pos,
            };
            self.ln(
                d,
                &format!(
                    "DEF GUST_{} Pose {{ translation {} }}",
                    st.name.to_uppercase(),
                    v3(at.map(|x| self.cfg.len(x)))
                ),
            );
        }
    }

    /// Solid fields; `mass_frac` is the share of the part's inertial written on it (the rest
    /// sits on a split-joint link, see `joint`). A TouchSensor solid takes its device name.
    fn solid_fields(&mut self, d: usize, p: &Part, mass_frac: f64) {
        self.ln(
            d,
            &format!("name \"{}\"", p.touch.as_deref().unwrap_or(&p.name)),
        );
        self.ln(d, "children [");
        self.visuals(d + 1, p);
        self.cameras(d + 1, p);
        self.sites(d + 1, p);
        for c in &p.children {
            self.joint(d + 1, c);
        }
        self.ln(d, "]");
        self.bounding(d, p);
        if p.physics {
            self.physics(d, &p.inertial.scaled(mass_frac));
        }
    }

    fn end_point(&mut self, d: usize, c: &Part, mass_frac: f64) {
        let node = if c.touch.is_some() {
            "TouchSensor"
        } else {
            "Solid"
        };
        self.ln(
            d,
            &format!("endPoint DEF {} {node} {{", c.name.to_uppercase()),
        );
        self.ln(
            d + 1,
            &format!("translation {}", v3(c.pose.t.map(|x| self.cfg.len(x)))),
        );
        self.ln(d + 1, &format!("rotation {}", rotation(&c.pose.r)));
        if c.touch.is_some() {
            // binary contact: Webots measures "force"/"force-3d" on the fixed joint between a
            // TouchSensor and its parent solid, so a joint endPoint never reports a force
            self.ln(d + 1, "type \"bumper\"");
        }
        self.solid_fields(d + 1, c, mass_frac);
        self.ln(d, "}");
    }

    fn joint(&mut self, d: usize, c: &Part) {
        let Some(j) = &c.joint else {
            return;
        };
        match j {
            Joint::Hinge { anchor, d: dof } => {
                self.ln(d, "HingeJoint {");
                self.params(
                    d + 1,
                    "jointParameters HingeJointParameters",
                    dof,
                    dof.axis,
                    Some(*anchor),
                    c.physics,
                );
                self.devices(d + 1, "device", dof);
                self.end_point(d + 1, c, 1.0);
                self.ln(d, "}");
            }
            Joint::Hinge2 { anchor, d1, d2 } if c.physics && !self.physical_hinge2 => {
                // Webots up to nm-r2027a-acoustics-1 (and upstream R2027a) applies Hinge2Joint
                // axis-2 stops with the opposite sign to the axis-2 constraint row, so a joint
                // pushed past a stop runs away (D18; fixed by cyberbotics/webots#7191). Unless
                // `physical_hinge2` says the engine has the fix, a physical 2-DOF joint is two
                // HingeJoints through a light link that carries HINGE2_LINK_SHARE of the part's
                // inertial (total mass and inertia kept).
                let a2 = mvec(&rot(d1.axis, d1.pos), d2.axis);
                self.ln(d, "HingeJoint {");
                self.params(
                    d + 1,
                    "jointParameters HingeJointParameters",
                    d1,
                    d1.axis,
                    Some(*anchor),
                    true,
                );
                self.devices(d + 1, "device", d1);
                self.ln(d + 1, "endPoint Solid {");
                self.ln(d + 2, &format!("name \"{}_axis1\"", c.name));
                self.ln(d + 2, "children [");
                self.ln(d + 3, "HingeJoint {");
                self.params(
                    d + 4,
                    "jointParameters HingeJointParameters",
                    d2,
                    a2,
                    Some(*anchor),
                    true,
                );
                self.devices(d + 4, "device", d2);
                self.end_point(d + 4, c, 1.0 - HINGE2_LINK_SHARE);
                self.ln(d + 3, "}");
                self.ln(d + 2, "]");
                self.physics(
                    d + 2,
                    &c.inertial.scaled(HINGE2_LINK_SHARE).transformed(&c.pose),
                );
                self.ln(d + 1, "}");
                self.ln(d, "}");
            }
            Joint::Hinge2 { anchor, d1, d2 } => {
                // a kinematic 2-DOF joint, or a physical one on a Webots with the axis-2 stop
                // fix (`physical_hinge2`): stops, springs and dampers on both axes
                self.ln(d, "Hinge2Joint {");
                self.params(
                    d + 1,
                    "jointParameters HingeJointParameters",
                    d1,
                    d1.axis,
                    Some(*anchor),
                    c.physics,
                );
                // axis 2 at the neutral pose: the zero-configuration axis turned by axis 1
                self.params(
                    d + 1,
                    "jointParameters2 JointParameters",
                    d2,
                    mvec(&rot(d1.axis, d1.pos), d2.axis),
                    None,
                    c.physics,
                );
                self.devices(d + 1, "device", d1);
                self.devices(d + 1, "device2", d2);
                self.end_point(d + 1, c, 1.0);
                self.ln(d, "}");
            }
        }
    }
}

/// Share of a split 2-DOF joint's child inertial carried by the link between its hinges
/// (the ThC link already splits the coxa 50/50 in the same way).
pub const HINGE2_LINK_SHARE: f64 = 0.5;

/// Largest allowed ratio of principal moments (Webots warns above 15 for light solids).
pub const MAX_INERTIA_RATIO: f64 = 12.0;

/// Mass and inertia with the NeuroMechFly bounds applied (principal moments >= bound,
/// triangle inequality kept).
pub fn bounded(i: &Inertial) -> (f64, M3) {
    let m = i.m.max(BOUND_MASS);
    let f = if i.m > 0.0 { m / i.m } else { 1.0 };
    let (vals, vecs) = eig_sym(&mscale(&i.i, f));
    let mut l = vals.map(|x| x.max(BOUND_INERTIA));
    // axial-inertia regularisation (like MuJoCo armature): Webots flags solids whose
    // inertia diagonal is below 1e-5 with a max/min ratio above 15 as unstable edge cases
    let lmax = l.iter().copied().fold(0.0, f64::max);
    for x in l.iter_mut() {
        *x = x.max(lmax / MAX_INERTIA_RATIO);
    }
    // principal moments of a real body satisfy l_a <= l_b + l_c
    for k in 0..3 {
        let o = l[(k + 1) % 3] + l[(k + 2) % 3];
        if l[k] > o {
            l[k] = o;
        }
    }
    let d = [[l[0], 0.0, 0.0], [0.0, l[1], 0.0], [0.0, 0.0, l[2]]];
    (m, mmul(&mmul(&vecs, &d), &transpose(&vecs)))
}

pub struct ProtoText<'a> {
    pub name: &'a str,
    pub header: &'a str,
    pub stand_z: f64,
    pub mesh_dir: &'a str,
    /// Tethered preparation: the thorax is fixed in the world through a locked hinge from a
    /// static Robot, while the head, abdomen and legs stay dynamic (single-MN probes).
    pub tethered: bool,
    /// Physical 2-DOF joints as Hinge2Joint (needs a Webots with the axis-2 stop fix,
    /// cyberbotics/webots#7191, nm-r2027a-acoustics-2 or later) instead of hinge pairs.
    pub physical_hinge2: bool,
    /// Scale of the shared visual meshes relative to the body (1, or the male length ratio).
    pub vis_scale: f64,
    /// Default Robot description: the cuticle's substance table (D45) and the volatiles.
    pub description: &'a str,
}

pub fn write(root: &Part, apps: &[App], cfg: Cfg, t: &ProtoText) -> String {
    let mut w = W {
        s: String::new(),
        cfg,
        apps: apps.iter().map(|a| (a.key.as_str(), a)).collect(),
        defined: HashSet::new(),
        mesh_dir: t.mesh_dir.to_string(),
        physical_hinge2: t.physical_hinge2,
        vis_scale: t.vis_scale,
    };
    w.s.push_str("#VRML_SIM R2027a utf8\n");
    for l in t.header.lines() {
        if l.is_empty() {
            w.s.push_str("#\n");
        } else {
            let _ = writeln!(w.s, "# {l}");
        }
    }
    w.s.push('\n');
    let _ = writeln!(w.s, "PROTO {} [", t.name);
    let z = g(cfg.len(t.stand_z));
    for f in [
        format!("field SFVec3f    translation     0 0 {z}"),
        "field SFRotation rotation        0 0 1 0".into(),
        "field SFString   name            \"drosophila\"".into(),
        "field SFString   controller      \"<none>\"".into(),
        "field MFString   controllerArgs  [ ]".into(),
        "field SFString   customData      \"\"".into(),
        format!("field SFString   description     \"{}\"", t.description),
        "field SFBool     supervisor      TRUE".into(),
        "field SFBool     synchronization TRUE".into(),
        "field MFNode     extensionSlot   [ ]".into(),
    ] {
        w.ln(1, &f);
    }
    w.s.push_str("]\n{\n");
    w.ln(1, "Robot {");
    for f in [
        "translation IS translation",
        "rotation IS rotation",
        "controller IS controller",
        "controllerArgs IS controllerArgs",
        "customData IS customData",
        "description IS description",
        "supervisor IS supervisor",
        "synchronization IS synchronization",
        "selfCollision FALSE",
    ] {
        w.ln(2, f);
    }
    w.ln(2, "name IS name");
    w.ln(2, "children [");
    // Tethered probe variant: the Robot is static and holds the thorax through a hinge
    // locked by stops, like a tether glued to the notum. Webots needs a Physics node on
    // the parent of every multi-axis joint, so the thorax keeps its own physics.
    let d = if t.tethered {
        w.ln(3, "HingeJoint {");
        w.ln(
            4,
            "jointParameters HingeJointParameters { axis 0 1 0 minStop -1e-4 maxStop 1e-4 }",
        );
        w.ln(4, "endPoint Solid {");
        w.ln(5, "name \"thorax\"");
        w.ln(5, "children [");
        6
    } else {
        3
    };
    w.visuals(d, root);
    w.sites(d, root);
    for c in &root.children {
        w.joint(d, c);
    }
    if t.tethered {
        w.ln(5, "]");
        w.bounding(5, root);
        w.physics(5, &root.inertial);
        w.ln(4, "}");
        w.ln(3, "}");
    }
    w.ln(3, "Group { children IS extensionSlot }");
    w.ln(2, "]");
    if !t.tethered {
        w.bounding(2, root);
        w.physics(2, &root.inertial);
    }
    w.ln(1, "}");
    w.s.push_str("}\n");
    w.s
}
