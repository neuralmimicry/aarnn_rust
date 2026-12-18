// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The twin's leg geometry and joint conventions, ported from
//! `scripts/embodiment_legacy.py` (`HEX_LINKS`, `HEX_MOUNTS`,
//! `freenove_hexapod_body`) and `scripts/hexapod_kinematics.py`.
//!
//! Body frame: x forward, y left, z up, origin at the chassis centre. Joint
//! angles are the twin's: 0 is the calibration pose (coxa radial, femur
//! horizontal, tibia perpendicular to the femur); coxa is counter-clockwise
//! seen from above on both sides; femur is up on the left, down on the right.
use std::f64::consts::PI;

/// Coxa, femur and tibia lengths (m): Freenove control.py l1, l2, l3.
pub const LINKS: [f64; 3] = [0.033, 0.090, 0.110];
/// Sides and rows in the twin's output order (lf, lm, lr, rf, rm, rr).
pub const LEGS: [(char, char); 6] = [
    ('l', 'f'),
    ('l', 'm'),
    ('l', 'r'),
    ('r', 'f'),
    ('r', 'm'),
    ('r', 'r'),
];
/// Foot sphere radius of the twin (m).
pub const FOOT_RADIUS: f64 = 0.008;

/// Coxa mount `(x, |y|, yaw from the body axis)` of a row.
pub fn mount(row: char) -> (f64, f64, f64) {
    match row {
        'f' => (0.076, 0.055, 36f64.to_radians()),
        'm' => (0.0, 0.085, 90f64.to_radians()),
        _ => (-0.076, 0.055, 144f64.to_radians()),
    }
}
fn sign(side: char) -> f64 {
    if side == 'l' { 1. } else { -1. }
}
fn rz(t: f64, v: [f64; 3]) -> [f64; 3] {
    let (s, c) = t.sin_cos();
    [v[0] * c - v[1] * s, v[0] * s + v[1] * c, v[2]]
}
fn rx(t: f64, v: [f64; 3]) -> [f64; 3] {
    let (s, c) = t.sin_cos();
    [v[0], v[1] * c - v[2] * s, v[1] * s + v[2] * c]
}

/// Joint angles (coxa, femur, tibia) for a foot target in the leg frame:
/// `x_f` forward, `y_o` outward from the coxa joint, `z` up.
pub fn leg_ik(side: char, x_f: f64, y_o: f64, z: f64) -> [f64; 3] {
    let s = sign(side);
    let [l1, l2, l3] = LINKS;
    let coxa = -s * x_f.atan2(y_o);
    let h = x_f.hypot(y_o) - l1;
    let c = ((h * h + z * z - l2 * l2 - l3 * l3) / (2. * l2 * l3)).clamp(-1., 1.);
    let psi = -c.acos();
    let phi = z.atan2(h) - (l3 * psi.sin()).atan2(l2 + l3 * psi.cos());
    [coxa, s * phi, s * (psi + PI / 2.)]
}

/// Gait parameters of `hexapod_kinematics.joint_targets`.
#[derive(Debug, Clone, Copy)]
pub struct Stance {
    pub sx: f64,
    pub lift: f64,
    pub stride: f64,
    pub turn: f64,
    pub height: f64,
    pub step_height: f64,
    pub reach: f64,
}
impl Default for Stance {
    fn default() -> Self {
        Self {
            sx: 0.,
            lift: 0.,
            stride: 0.05,
            turn: 0.,
            height: 0.095,
            step_height: 0.04,
            reach: 0.09,
        }
    }
}

/// Body-frame foot target of a leg for a stance (the IK's input).
pub fn foot_target(side: char, row: char, p: &Stance) -> [f64; 3] {
    let (mx, my, yaw) = mount(row);
    let s = sign(side);
    let ang = s * yaw;
    let rad = mx.hypot(my) + LINKS[0] + p.reach;
    let (bx, by) = (rad * ang.cos(), rad * ang.sin());
    let (dx, rot) = (p.stride * p.sx, p.turn * p.sx);
    [
        bx * rot.cos() - by * rot.sin() + dx,
        bx * rot.sin() + by * rot.cos(),
        -p.height + p.step_height * p.lift,
    ]
}

/// `(coxa, femur, tibia)` of one leg for a stance, as the CPG builder uses.
pub fn joint_targets(side: char, row: char, p: &Stance) -> [f64; 3] {
    let (mx, my, yaw) = mount(row);
    let s = sign(side);
    let [fx, fy, fz] = foot_target(side, row, p);
    let (lx, ly) = (fx - mx, fy - s * my);
    let fr = s * yaw - s * PI / 2.;
    let x_f = lx * (-fr).cos() - ly * (-fr).sin();
    let y_l = lx * (-fr).sin() + ly * (-fr).cos();
    leg_ik(side, x_f, s * y_l, fz)
}

/// Body-frame foot centre for joint angles `q` (forward kinematics of the
/// twin's body tree).
pub fn foot_position(side: char, row: char, q: [f64; 3]) -> [f64; 3] {
    let (mx, my, yaw) = mount(row);
    let s = sign(side);
    let [l1, l2, l3] = LINKS;
    let tibia = rx(q[2], [0., 0., -l3]);
    let femur = rx(q[1], [0., s * l2 + tibia[1], tibia[2]]);
    let coxa = rz(q[0], [0., s * l1 + femur[1], femur[2]]);
    let local = rz(s * yaw - s * PI / 2., coxa);
    [mx + local[0], s * my + local[1], local[2]]
}

/// All 18 joint angles (twin output order) of a whole-body stance.
pub fn pose(p: &Stance) -> [f64; 18] {
    let mut out = [0.; 18];
    for (i, (side, row)) in LEGS.iter().enumerate() {
        out[3 * i..3 * i + 3].copy_from_slice(&joint_targets(*side, *row, p));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forward_kinematics_inverts_the_twin_ik() {
        for (side, row) in LEGS {
            for sx in [-0.5, -0.2, 0., 0.3, 0.5] {
                for lift in [0., 1.] {
                    for turn in [-0.3, 0., 0.3] {
                        let p = Stance {
                            sx,
                            lift,
                            turn,
                            height: 0.10,
                            ..Stance::default()
                        };
                        let target = foot_target(side, row, &p);
                        let foot = foot_position(side, row, joint_targets(side, row, &p));
                        for k in 0..3 {
                            assert!(
                                (foot[k] - target[k]).abs() < 1e-9,
                                "{side}{row} {k}: {foot:?} vs {target:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn the_calibration_pose_points_each_leg_out_with_the_tibia_down() {
        let foot = foot_position('l', 'm', [0.; 3]);
        assert!((foot[0]).abs() < 1e-12);
        assert!((foot[1] - (0.085 + 0.033 + 0.090)).abs() < 1e-12);
        assert!((foot[2] + 0.110).abs() < 1e-12);
        let right = foot_position('r', 'm', [0.; 3]);
        assert!((right[1] + (0.085 + 0.033 + 0.090)).abs() < 1e-12);
        // Femur up on the left is positive, on the right negative.
        assert!(foot_position('l', 'm', [0., 0.3, 0.])[2] > foot[2]);
        assert!(foot_position('r', 'm', [0., -0.3, 0.])[2] > right[2]);
        // Coxa is counter-clockwise from above on both sides.
        assert!(foot_position('l', 'm', [0.3, 0., 0.])[0] < 0.);
        assert!(foot_position('r', 'm', [0.3, 0., 0.])[0] > 0.);
    }
    #[test]
    fn stance_numbers_match_the_python_kinematics() {
        // python3 scripts/hexapod_kinematics.py: joint_targets('l','f',height=0.04)
        // = (0.1, 47.3, -32.0) deg; the gait stance (height 0.10) femur 6.4 deg.
        let q = joint_targets(
            'l',
            'f',
            &Stance {
                height: 0.04,
                ..Stance::default()
            },
        );
        assert!((q[1].to_degrees() - 47.3).abs() < 0.05, "{q:?}");
        assert!((q[2].to_degrees() + 32.0).abs() < 0.05, "{q:?}");
        let q = joint_targets(
            'r',
            'm',
            &Stance {
                height: 0.10,
                ..Stance::default()
            },
        );
        assert!((q[1].to_degrees() + 6.4).abs() < 0.05, "{q:?}");
        assert!((q[2].to_degrees() - 6.1).abs() < 0.05, "{q:?}");
    }
}
