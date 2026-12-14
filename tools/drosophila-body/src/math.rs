// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Small 3D math kit: vectors, rotation matrices, rigid poses, symmetric eigen solver.

pub type V3 = [f64; 3];
pub type M3 = [[f64; 3]; 3];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}
pub fn normalize(a: V3) -> V3 {
    let n = norm(a);
    if n < 1e-300 {
        [0.0, 0.0, 1.0]
    } else {
        scale(a, 1.0 / n)
    }
}
pub fn lerp(a: V3, b: V3, t: f64) -> V3 {
    add(scale(a, 1.0 - t), scale(b, t))
}

pub fn ident() -> M3 {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}
pub fn mmul(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    r
}
pub fn mvec(a: &M3, v: V3) -> V3 {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}
pub fn transpose(a: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[j][i];
        }
    }
    r
}
pub fn madd(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[i][j] + b[i][j];
        }
    }
    r
}
pub fn mscale(a: &M3, s: f64) -> M3 {
    let mut r = *a;
    for row in r.iter_mut() {
        for x in row.iter_mut() {
            *x *= s;
        }
    }
    r
}
/// Matrix whose columns are a, b, c.
pub fn from_cols(a: V3, b: V3, c: V3) -> M3 {
    [[a[0], b[0], c[0]], [a[1], b[1], c[1]], [a[2], b[2], c[2]]]
}
pub fn det(m: &M3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

pub fn col(m: &M3, j: usize) -> V3 {
    [m[0][j], m[1][j], m[2][j]]
}

/// Rotation by `ang` radians about `axis` (Rodrigues).
pub fn rot(axis: V3, ang: f64) -> M3 {
    let [x, y, z] = normalize(axis);
    let (s, c) = ang.sin_cos();
    let t = 1.0 - c;
    [
        [c + x * x * t, x * y * t - z * s, x * z * t + y * s],
        [y * x * t + z * s, c + y * y * t, y * z * t - x * s],
        [z * x * t - y * s, z * y * t + x * s, c + z * z * t],
    ]
}

/// MuJoCo quaternion (w, x, y, z) to rotation matrix.
pub fn quat_m3(q: [f64; 4]) -> M3 {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let (w, x, y, z) = (q[0] / n, q[1] / n, q[2] / n, q[3] / n);
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

pub fn m3_quat(m: &M3) -> [f64; 4] {
    let tr = m[0][0] + m[1][1] + m[2][2];
    let (w, x, y, z);
    if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        w = 0.25 * s;
        x = (m[2][1] - m[1][2]) / s;
        y = (m[0][2] - m[2][0]) / s;
        z = (m[1][0] - m[0][1]) / s;
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        w = (m[2][1] - m[1][2]) / s;
        x = 0.25 * s;
        y = (m[0][1] + m[1][0]) / s;
        z = (m[0][2] + m[2][0]) / s;
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        w = (m[0][2] - m[2][0]) / s;
        x = (m[0][1] + m[1][0]) / s;
        y = 0.25 * s;
        z = (m[1][2] + m[2][1]) / s;
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        w = (m[1][0] - m[0][1]) / s;
        x = (m[0][2] + m[2][0]) / s;
        y = (m[1][2] + m[2][1]) / s;
        z = 0.25 * s;
    }
    let n = (w * w + x * x + y * y + z * z).sqrt();
    let s = if w < 0.0 { -1.0 / n } else { 1.0 / n };
    [w * s, x * s, y * s, z * s]
}

/// Axis-angle (unit axis, angle in [0, pi]) of a rotation matrix, for Webots `rotation` fields.
pub fn m3_axis_angle(m: &M3) -> (V3, f64) {
    let q = m3_quat(m);
    let w = q[0].clamp(-1.0, 1.0);
    let ang = 2.0 * w.acos();
    let s = (1.0 - w * w).sqrt();
    if s < 1e-12 {
        ([0.0, 0.0, 1.0], 0.0)
    } else {
        ([q[1] / s, q[2] / s, q[3] / s], ang)
    }
}

/// Rigid pose: x_parent = r * x_child + t.
#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub r: M3,
    pub t: V3,
}

impl Pose {
    pub fn ident() -> Pose {
        Pose {
            r: ident(),
            t: [0.0; 3],
        }
    }
    pub fn new(r: M3, t: V3) -> Pose {
        Pose { r, t }
    }
    pub fn mul(&self, o: &Pose) -> Pose {
        Pose {
            r: mmul(&self.r, &o.r),
            t: add(mvec(&self.r, o.t), self.t),
        }
    }
    pub fn apply(&self, p: V3) -> V3 {
        add(mvec(&self.r, p), self.t)
    }
    pub fn dir(&self, d: V3) -> V3 {
        mvec(&self.r, d)
    }
}

/// Eigen-decomposition of a symmetric 3x3 matrix (cyclic Jacobi).
/// Returns eigenvalues sorted descending and the eigenvectors as matrix columns.
pub fn eig_sym(a: &M3) -> ([f64; 3], M3) {
    let mut m = *a;
    let mut v = ident();
    for _ in 0..64 {
        let off = m[0][1].abs() + m[0][2].abs() + m[1][2].abs();
        if off < 1e-30 {
            break;
        }
        for (p, q) in [(0usize, 1usize), (0, 2), (1, 2)] {
            if m[p][q].abs() < 1e-300 {
                continue;
            }
            let theta = (m[q][q] - m[p][p]) / (2.0 * m[p][q]);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let t = if theta == 0.0 { 1.0 } else { t };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            let mut j = ident();
            j[p][p] = c;
            j[q][q] = c;
            j[p][q] = s;
            j[q][p] = -s;
            m = mmul(&transpose(&j), &mmul(&m, &j));
            v = mmul(&v, &j);
        }
    }
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&i, &k| m[k][k].partial_cmp(&m[i][i]).unwrap());
    let vals = [m[idx[0]][idx[0]], m[idx[1]][idx[1]], m[idx[2]][idx[2]]];
    let mut c0 = col(&v, idx[0]);
    let c1 = col(&v, idx[1]);
    // keep a right-handed basis
    if dot(cross(c0, c1), col(&v, idx[2])) < 0.0 {
        c0 = scale(c0, -1.0);
    }
    let c2 = cross(c0, c1);
    (vals, from_cols(c0, c1, c2))
}

/// Webots BallJoint-style decomposition: m = Rx(p1) Ry(p2) Rz(p3) (in the given basis).
pub fn decompose_xyz(m: &M3) -> [f64; 3] {
    let p2 = m[0][2].clamp(-1.0, 1.0).asin();
    let p1 = (-m[1][2]).atan2(m[2][2]);
    let p3 = (-m[0][1]).atan2(m[0][0]);
    [p1, p2, p3]
}
