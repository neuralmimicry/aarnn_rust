// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Grid and solid geometry.
//!
//! The chemistry grid is a uniform Cartesian grid in real (SI) units. The
//! world's colliders become solid primitives; a cell whose centre lies inside
//! one is solid, and a face between two fluid cells is closed when the
//! straight path between their centres crosses a solid. Closing faces keeps
//! walls thinner than a cell sealed.

use serde::{Deserialize, Serialize};

pub type Vec3 = [f64; 3];

/// A uniform grid: `dims` cells of edge `h` (m) from `origin` (the corner of
/// cell 0, m).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridSpec {
    pub origin: Vec3,
    pub h: f64,
    pub dims: [usize; 3],
}

impl GridSpec {
    pub fn cells(&self) -> usize {
        self.dims[0] * self.dims[1] * self.dims[2]
    }

    #[inline]
    pub fn index(&self, c: [usize; 3]) -> usize {
        c[0] + self.dims[0] * (c[1] + self.dims[1] * c[2])
    }

    #[inline]
    pub fn coords(&self, idx: usize) -> [usize; 3] {
        let nx = self.dims[0];
        let ny = self.dims[1];
        [idx % nx, (idx / nx) % ny, idx / (nx * ny)]
    }

    #[inline]
    pub fn center(&self, c: [usize; 3]) -> Vec3 {
        [
            self.origin[0] + (c[0] as f64 + 0.5) * self.h,
            self.origin[1] + (c[1] as f64 + 0.5) * self.h,
            self.origin[2] + (c[2] as f64 + 0.5) * self.h,
        ]
    }

    /// The cell containing `p`, if inside the grid.
    pub fn cell_of(&self, p: Vec3) -> Option<[usize; 3]> {
        let mut c = [0usize; 3];
        for a in 0..3 {
            let x = (p[a] - self.origin[a]) / self.h;
            if !(x >= 0.0 && x < self.dims[a] as f64) {
                return None;
            }
            c[a] = x as usize;
        }
        Some(c)
    }

    pub fn full_box(&self) -> Box3 {
        Box3 {
            lo: [0, 0, 0],
            hi: self.dims,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(self.h.is_finite() && self.h > 0.0) {
            return Err(format!("grid cell size {} is not positive", self.h));
        }
        if self.dims.contains(&0) {
            return Err("grid has a zero dimension".into());
        }
        if self.cells() > u32::MAX as usize {
            return Err("grid too large".into());
        }
        Ok(())
    }
}

/// A box of cells `[lo, hi)` in grid coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Box3 {
    pub lo: [usize; 3],
    pub hi: [usize; 3],
}

impl Box3 {
    pub fn dims(&self) -> [usize; 3] {
        [
            self.hi[0].saturating_sub(self.lo[0]),
            self.hi[1].saturating_sub(self.lo[1]),
            self.hi[2].saturating_sub(self.lo[2]),
        ]
    }

    pub fn cells(&self) -> usize {
        let d = self.dims();
        d[0] * d[1] * d[2]
    }

    pub fn is_empty(&self) -> bool {
        self.cells() == 0
    }

    #[inline]
    pub fn contains(&self, c: [usize; 3]) -> bool {
        (0..3).all(|a| c[a] >= self.lo[a] && c[a] < self.hi[a])
    }

    /// Grows the box by `n` cells on every side, clipped to `limit`.
    pub fn grow(&self, n: usize, limit: &Box3) -> Box3 {
        let mut b = *self;
        for a in 0..3 {
            b.lo[a] = self.lo[a].saturating_sub(n).max(limit.lo[a]);
            b.hi[a] = (self.hi[a] + n).min(limit.hi[a]);
        }
        b
    }

    pub fn intersect(&self, o: &Box3) -> Box3 {
        let mut b = *self;
        for a in 0..3 {
            b.lo[a] = self.lo[a].max(o.lo[a]);
            b.hi[a] = self.hi[a].min(o.hi[a]).max(b.lo[a]);
        }
        b
    }

    /// Local index of a grid cell inside this box.
    #[inline]
    pub fn local(&self, c: [usize; 3]) -> usize {
        let d = self.dims();
        (c[0] - self.lo[0]) + d[0] * ((c[1] - self.lo[1]) + d[1] * (c[2] - self.lo[2]))
    }

    /// Iterates cells in x-fastest order.
    pub fn iter(&self) -> impl Iterator<Item = [usize; 3]> + '_ {
        let b = *self;
        (b.lo[2]..b.hi[2]).flat_map(move |k| {
            (b.lo[1]..b.hi[1]).flat_map(move |j| (b.lo[0]..b.hi[0]).map(move |i| [i, j, k]))
        })
    }
}

/// A solid shape in its local frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum Shape {
    /// Half extents along local x, y, z.
    Box {
        half: Vec3,
    },
    Sphere {
        radius: f64,
    },
    /// Axis along local z.
    Cylinder {
        radius: f64,
        half_height: f64,
    },
    /// Axis along local z; the segment runs from -half_length to
    /// +half_length.
    Capsule {
        radius: f64,
        half_length: f64,
    },
    Ellipsoid {
        radii: Vec3,
    },
    /// Solid below the local xy plane (local z < 0), as MuJoCo's plane.
    Plane,
}

/// A solid primitive placed in the world: `world = pos + R * local`, with `rot`
/// the row-major 3x3 matrix R (MuJoCo's `geom_xmat` layout).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Primitive {
    pub name: String,
    pub pos: Vec3,
    pub rot: [f64; 9],
    #[serde(flatten)]
    pub shape: Shape,
}

pub const IDENTITY: [f64; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

impl Primitive {
    pub fn new(name: &str, pos: Vec3, rot: [f64; 9], shape: Shape) -> Self {
        Primitive {
            name: name.to_string(),
            pos,
            rot,
            shape,
        }
    }

    /// World point to local frame: R^T (p - pos).
    #[inline]
    fn to_local(&self, p: Vec3) -> Vec3 {
        let d = [p[0] - self.pos[0], p[1] - self.pos[1], p[2] - self.pos[2]];
        let r = &self.rot;
        [
            r[0] * d[0] + r[3] * d[1] + r[6] * d[2],
            r[1] * d[0] + r[4] * d[1] + r[7] * d[2],
            r[2] * d[0] + r[5] * d[1] + r[8] * d[2],
        ]
    }

    pub fn contains(&self, p: Vec3) -> bool {
        let l = self.to_local(p);
        match &self.shape {
            Shape::Box { half } => {
                l[0].abs() <= half[0] && l[1].abs() <= half[1] && l[2].abs() <= half[2]
            }
            Shape::Sphere { radius } => l[0] * l[0] + l[1] * l[1] + l[2] * l[2] <= radius * radius,
            Shape::Cylinder {
                radius,
                half_height,
            } => l[2].abs() <= *half_height && l[0] * l[0] + l[1] * l[1] <= radius * radius,
            Shape::Capsule {
                radius,
                half_length,
            } => {
                let z = l[2].clamp(-half_length, *half_length);
                let dz = l[2] - z;
                l[0] * l[0] + l[1] * l[1] + dz * dz <= radius * radius
            }
            Shape::Ellipsoid { radii } => {
                let x = l[0] / radii[0];
                let y = l[1] / radii[1];
                let z = l[2] / radii[2];
                x * x + y * y + z * z <= 1.0
            }
            Shape::Plane => l[2] < 0.0,
        }
    }

    /// The thinnest dimension of the shape (m); infinite for a plane.
    pub fn thinnest(&self) -> f64 {
        match &self.shape {
            Shape::Box { half } => 2.0 * half[0].min(half[1]).min(half[2]),
            Shape::Sphere { radius } => 2.0 * radius,
            Shape::Cylinder {
                radius,
                half_height,
            } => 2.0 * radius.min(*half_height),
            Shape::Capsule { radius, .. } => 2.0 * radius,
            Shape::Ellipsoid { radii } => 2.0 * radii[0].min(radii[1]).min(radii[2]),
            Shape::Plane => f64::INFINITY,
        }
    }

    /// Radius of a sphere about `pos` that encloses the shape; infinite for a
    /// plane.
    pub fn bounding_radius(&self) -> f64 {
        match &self.shape {
            Shape::Box { half } => {
                (half[0] * half[0] + half[1] * half[1] + half[2] * half[2]).sqrt()
            }
            Shape::Sphere { radius } => *radius,
            Shape::Cylinder {
                radius,
                half_height,
            } => (radius * radius + half_height * half_height).sqrt(),
            Shape::Capsule {
                radius,
                half_length,
            } => radius + half_length,
            Shape::Ellipsoid { radii } => radii[0].max(radii[1]).max(radii[2]),
            Shape::Plane => f64::INFINITY,
        }
    }

    /// Whether the segment a-b passes through the solid. For a plane, exact;
    /// otherwise sampled at spacing below half the shape's thinnest dimension,
    /// which cannot miss a crossing of a slab that thick.
    pub fn blocks_segment(&self, a: Vec3, b: Vec3) -> bool {
        if let Shape::Plane = self.shape {
            return self.contains(a) || self.contains(b);
        }
        let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt();
        let thin = self.thinnest();
        let n = ((len / (0.5 * thin)).ceil() as usize).clamp(2, 4096);
        (0..=n).any(|m| {
            let t = m as f64 / n as f64;
            self.contains([
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ])
        })
    }

    /// The cells whose centres might be inside, or whose faces the shape
    /// might cross: the bounding sphere's box grown by one cell.
    pub fn cell_box(&self, g: &GridSpec) -> Box3 {
        let r = self.bounding_radius();
        if !r.is_finite() {
            return g.full_box();
        }
        let mut b = Box3 {
            lo: [0; 3],
            hi: [0; 3],
        };
        for a in 0..3 {
            let lo = ((self.pos[a] - r - g.origin[a]) / g.h).floor() - 1.0;
            let hi = ((self.pos[a] + r - g.origin[a]) / g.h).ceil() + 1.0;
            b.lo[a] = lo.max(0.0).min(g.dims[a] as f64) as usize;
            b.hi[a] = hi.max(0.0).min(g.dims[a] as f64) as usize;
        }
        b
    }
}

/// Rotation about z by `angle` radians, row-major.
pub fn rot_z(angle: f64) -> [f64; 9] {
    let (s, c) = angle.sin_cos();
    [c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_box_contains() {
        let p = Primitive::new(
            "b",
            [1.0, 0.0, 0.0],
            rot_z(std::f64::consts::FRAC_PI_2),
            Shape::Box {
                half: [0.5, 0.1, 0.1],
            },
        );
        // Local x maps to world y after the rotation.
        assert!(p.contains([1.0, 0.4, 0.0]));
        assert!(!p.contains([1.4, 0.0, 0.0]));
    }

    #[test]
    fn thin_wall_blocks_segments() {
        let wall = Primitive::new(
            "w",
            [0.0, 0.0, 0.0],
            IDENTITY,
            Shape::Box {
                half: [1e-4, 1.0, 1.0],
            },
        );
        assert!(wall.blocks_segment([-0.01, 0.0, 0.0], [0.01, 0.0, 0.0]));
        assert!(!wall.blocks_segment([0.01, 0.0, 0.0], [0.03, 0.0, 0.0]));
    }

    #[test]
    fn grid_indexing_roundtrip() {
        let g = GridSpec {
            origin: [0.0; 3],
            h: 0.1,
            dims: [3, 4, 5],
        };
        for idx in 0..g.cells() {
            assert_eq!(g.index(g.coords(idx)), idx);
        }
        assert_eq!(g.cell_of([0.25, 0.05, 0.49]), Some([2, 0, 4]));
        assert_eq!(g.cell_of([0.31, 0.0, 0.0]), None);
    }
}
