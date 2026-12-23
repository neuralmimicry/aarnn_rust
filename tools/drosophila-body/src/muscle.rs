// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Muscle geometry for the M2 muscle layer, from the NeuroMechFly musculoskeletal front-leg
//! model (Ozdil et al. 2026, in flygym `musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml`).
//!
//! The model is read as data. For every muscle-tendon unit it gives the Hill parameters and,
//! by forward kinematics of the tendon via points, the tendon length and the moment arm about
//! each body DOF the tendon spans: r_j = -dL/dq_j (mm), so a tension F (uN) gives a joint
//! torque F * r_j (uN mm) in the body's own joint coordinate. The model shares the
//! NeuroMechFly rig and joint convention (the generator takes the front-leg ranges from it).
//! Its trochanter yaw has no body DOF and is held at zero. Only the left front leg carries
//! muscles in this model; other legs reuse these values (an estimate, see the ExecPlan).

use crate::math::*;
use crate::mjcf::{floats, scan, Tag};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::collections::HashMap;

/// Musculoskeletal joint -> body motor. Joints not listed are held at zero.
const DOF_MAP: [(&str, &str); 6] = [
    ("joint_LFCoxa_yaw", "lf_thc_yaw"),
    ("joint_LFCoxa_pitch", "lf_thc_pitch"),
    ("joint_LFCoxa_roll", "lf_thc_roll"),
    ("joint_LFTrochanter_pitch", "lf_ctr_pitch"),
    ("joint_LFTrochanter_roll", "lf_ctr_roll"),
    ("joint_LFTibia_pitch", "lf_fti"),
];
const SAMPLES: usize = 13;

struct Body {
    parent: Option<usize>,
    name: String,
    pos: V3,
    rot: M3,
    joints: Vec<(String, V3)>,
}

struct Actuator {
    name: String,
    tendon: String,
    lengthrange: (f64, f64),
    gain: Vec<f64>,
    dynprm: Vec<f64>,
}

struct Model {
    bodies: Vec<Body>,
    sites: HashMap<String, (usize, V3)>,
    tendons: HashMap<String, Vec<String>>,
    actuators: Vec<Actuator>,
}

fn v3(a: &HashMap<String, String>, k: &str, d: V3) -> V3 {
    a.get(k)
        .map(|s| floats(s))
        .filter(|v| v.len() == 3)
        .map_or(d, |v| [v[0], v[1], v[2]])
}

fn parse(xml: &str) -> Model {
    let mut m = Model {
        bodies: Vec::new(),
        sites: HashMap::new(),
        tendons: HashMap::new(),
        actuators: Vec::new(),
    };
    let (mut in_world, mut in_actuator) = (false, false);
    let mut stack: Vec<usize> = Vec::new();
    let mut spatial: Option<String> = None;
    for t in scan(xml) {
        match &t {
            Tag::Start(n, _) if n == "worldbody" => in_world = true,
            Tag::End(n) if n == "worldbody" => in_world = false,
            Tag::Start(n, _) if n == "actuator" => in_actuator = true,
            Tag::End(n) if n == "actuator" => in_actuator = false,
            Tag::Start(n, a) | Tag::Empty(n, a) if n == "body" && in_world => {
                let q = a
                    .get("quat")
                    .map(|s| floats(s))
                    .filter(|v| v.len() == 4)
                    .map_or([1.0, 0.0, 0.0, 0.0], |v| [v[0], v[1], v[2], v[3]]);
                m.bodies.push(Body {
                    parent: stack.last().copied(),
                    name: a.get("name").cloned().unwrap_or_default(),
                    pos: v3(a, "pos", [0.0; 3]),
                    rot: quat_m3(q),
                    joints: Vec::new(),
                });
                if matches!(t, Tag::Start(..)) {
                    stack.push(m.bodies.len() - 1);
                }
            }
            Tag::End(n) if n == "body" && in_world => {
                stack.pop();
            }
            Tag::Empty(n, a) if n == "joint" && in_world => {
                if let Some(&b) = stack.last() {
                    let name = a.get("name").cloned().unwrap_or_default();
                    m.bodies[b]
                        .joints
                        .push((name, normalize(v3(a, "axis", [0.0, 0.0, 1.0]))));
                }
            }
            Tag::Empty(n, a) if n == "site" && in_world => {
                if let (Some(&b), Some(name)) = (stack.last(), a.get("name")) {
                    m.sites.insert(name.clone(), (b, v3(a, "pos", [0.0; 3])));
                }
            }
            Tag::Start(n, a) if n == "spatial" => {
                let name = a.get("name").cloned().unwrap_or_default();
                m.tendons.insert(name.clone(), Vec::new());
                spatial = Some(name);
            }
            Tag::End(n) if n == "spatial" => spatial = None,
            Tag::Empty(n, a) if n == "site" && spatial.is_some() => {
                if let (Some(s), Some(site)) = (&spatial, a.get("site")) {
                    m.tendons.get_mut(s).unwrap().push(site.clone());
                }
            }
            Tag::Empty(n, a) if n == "general" && in_actuator => {
                let lr = a.get("lengthrange").map(|s| floats(s)).unwrap_or_default();
                if lr.len() == 2 && a.contains_key("tendon") {
                    m.actuators.push(Actuator {
                        name: a.get("name").cloned().unwrap_or_default(),
                        tendon: a["tendon"].clone(),
                        lengthrange: (lr[0], lr[1]),
                        gain: a.get("gainprm").map(|s| floats(s)).unwrap_or_default(),
                        dynprm: a.get("dynprm").map(|s| floats(s)).unwrap_or_default(),
                    });
                }
            }
            _ => {}
        }
    }
    m
}

impl Model {
    /// World pose of every body for the joint angles `q` (missing joints at zero). MuJoCo
    /// order: parent * (pos, quat), then each hinge in declaration order about its local axis.
    fn fk(&self, q: &HashMap<String, f64>) -> Vec<Pose> {
        let mut out: Vec<Pose> = Vec::with_capacity(self.bodies.len());
        for b in &self.bodies {
            let parent = b.parent.map_or(Pose::ident(), |p| out[p]);
            let mut pose = parent.mul(&Pose::new(b.rot, b.pos));
            for (name, axis) in &b.joints {
                let a = q.get(name).copied().unwrap_or(0.0);
                pose.r = mmul(&pose.r, &rot(*axis, a));
            }
            out.push(pose);
        }
        out
    }

    fn tendon_length(&self, poses: &[Pose], tendon: &str) -> f64 {
        let pts: Vec<V3> = self.tendons[tendon]
            .iter()
            .map(|s| {
                let (b, p) = self.sites[s];
                poses[b].apply(p)
            })
            .collect();
        pts.windows(2).map(|w| norm(sub(w[1], w[0]))).sum()
    }

    fn body(&self, name: &str) -> usize {
        self.bodies.iter().position(|b| b.name == name).unwrap()
    }
}

fn interior(poses: &[Pose], prox: usize, joint: usize, dist: usize) -> f64 {
    let j = poses[joint].t;
    let a = normalize(sub(poses[prox].t, j));
    let b = normalize(sub(poses[dist].t, j));
    dot(a, b).clamp(-1.0, 1.0).acos()
}

/// One body DOF: motor name, neutral angle and range (rad).
pub struct DofRange {
    pub motor: String,
    pub neutral: f64,
    pub lo: f64,
    pub hi: f64,
}

/// The `muscles` block of body_spec.json.
pub fn muscles(xml: &str, source: &str, dofs: &[DofRange]) -> Value {
    let model = parse(xml);
    let range = |motor: &str| dofs.iter().find(|d| d.motor == motor);
    let mut q0: HashMap<String, f64> = HashMap::new();
    for (j, motor) in DOF_MAP {
        if let Some(d) = range(motor) {
            q0.insert(j.to_string(), d.neutral);
        }
    }
    let length_at =
        |q: &HashMap<String, f64>, tendon: &str| model.tendon_length(&model.fk(q), tendon);
    let arm = |q: &HashMap<String, f64>, j: &str, tendon: &str| {
        let h = 1e-5;
        let mut a = q.clone();
        let base = a.get(j).copied().unwrap_or(0.0);
        a.insert(j.to_string(), base + h);
        let lp = length_at(&a, tendon);
        a.insert(j.to_string(), base - h);
        let lm = length_at(&a, tendon);
        -(lp - lm) / (2.0 * h)
    };
    let (coxa, troch, tibia, tarsus) = (
        model.body("LFCoxa"),
        model.body("LFTrochanter"),
        model.body("LFTibia"),
        model.body("LFTarsus1"),
    );
    let mut items = Vec::new();
    for act in &model.actuators {
        let l0 = length_at(&q0, &act.tendon);
        let mut r_neutral = BTreeMap::new();
        let mut samples = BTreeMap::new();
        let arms: Vec<(&str, &str, f64)> = DOF_MAP
            .iter()
            .filter(|(_, m)| range(m).is_some())
            .map(|&(j, m)| (j, m, arm(&q0, j, &act.tendon)))
            .collect();
        let rmax = arms.iter().map(|a| a.2.abs()).fold(0.0, f64::max);
        let spanned: Vec<&(&str, &str, f64)> =
            arms.iter().filter(|a| a.2.abs() > 1e-3 * rmax).collect();
        for &&(j, motor, r) in &spanned {
            let d = range(motor).unwrap();
            r_neutral.insert(motor.to_string(), r);
            let (mut qs, mut ls, mut rs) = (Vec::new(), Vec::new(), Vec::new());
            for k in 0..SAMPLES {
                let qk = d.lo + (d.hi - d.lo) * k as f64 / (SAMPLES - 1) as f64;
                let mut q = q0.clone();
                q.insert(j.to_string(), qk);
                qs.push(qk);
                ls.push(length_at(&q, &act.tendon));
                rs.push(arm(&q, j, &act.tendon));
            }
            samples.insert(
                motor.to_string(),
                json!({"q_rad": qs, "length_mm": ls, "r_mm": rs}),
            );
        }
        // anatomical action at the neutral pose: joint displacement along the moment-arm
        // vector (the response of equally stiff DOFs to this muscle alone)
        let mut q1 = q0.clone();
        for &&(j, _, r) in &spanned {
            *q1.get_mut(j).unwrap() += 0.01 * r / rmax.max(1e-12);
        }
        let (p0, p1) = (model.fk(&q0), model.fk(&q1));
        let tip = sub(p1[troch].t, p0[troch].t);
        let ctr = interior(&p1, coxa, troch, tibia) - interior(&p0, coxa, troch, tibia);
        let fti = interior(&p1, troch, tibia, tarsus) - interior(&p0, troch, tibia, tarsus);
        let g = |i: usize| act.gain.get(i).copied().unwrap_or(f64::NAN);
        let (lr0, lr1) = act.lengthrange;
        let opt = (lr1 - lr0) / (g(1) - g(0));
        items.push(json!({
            "name": act.name,
            "tendon": act.tendon,
            "dofs": spanned.iter().map(|a| a.1).collect::<Vec<_>>(),
            "length_neutral_mm": l0,
            "length_norm_neutral": g(0) + (l0 - lr0) / opt,
            "optimal_length_mm": opt,
            "lengthrange_mm": [lr0, lr1],
            "range": [g(0), g(1)],
            "peak_force_uN": g(2),
            "lmin": g(4),
            "lmax": g(5),
            "vmax_L0_per_s": g(6),
            "fpmax": g(7),
            "fvmax": g(8),
            "model_dynprm_s": act.dynprm.iter().take(2).collect::<Vec<_>>(),
            "r_neutral_mm": r_neutral,
            "samples": samples,
            "action_at_neutral": {
                "coxa_tip_delta_mm": tip,
                "ctr_interior_delta_rad": ctr,
                "fti_interior_delta_rad": fti,
            },
        }));
    }
    json!({
        "source": source,
        "model": "NeuroMechFly musculoskeletal front leg (Ozdil et al. 2026, arXiv 2509.06426), Apache-2.0",
        "units": "length mm, force uN (model g mm s^-2), torque = force x r in uN mm (1e-9 N m), real fly",
        "convention": "r = -dL/dq in the body's own joint coordinate (same rig as the PROTO); \
                       samples vary one DOF over its body range with the others at neutral",
        "dof_map": DOF_MAP.iter().map(|(j, m)| (j.to_string(), m.to_string())).collect::<BTreeMap<_, _>>(),
        "held_at_zero": ["joint_LFTrochanter_yaw"],
        "items": items,
    })
}
