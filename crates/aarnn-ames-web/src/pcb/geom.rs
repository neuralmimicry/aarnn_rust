// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Exact 2-D distances between copper shapes (axis-aligned rectangles,
//! capsules for tracks, disks for vias), used by the router's keep-out
//! stamping and by the design-rule check.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle by centre and full size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn x0(&self) -> f64 {
        self.cx - self.w / 2.0
    }
    pub fn x1(&self) -> f64 {
        self.cx + self.w / 2.0
    }
    pub fn y0(&self) -> f64 {
        self.cy - self.h / 2.0
    }
    pub fn y1(&self) -> f64 {
        self.cy + self.h / 2.0
    }
    pub fn contains(&self, p: Pt) -> bool {
        p.x >= self.x0() && p.x <= self.x1() && p.y >= self.y0() && p.y <= self.y1()
    }
    fn corners(&self) -> [Pt; 4] {
        [
            Pt::new(self.x0(), self.y0()),
            Pt::new(self.x1(), self.y0()),
            Pt::new(self.x1(), self.y1()),
            Pt::new(self.x0(), self.y1()),
        ]
    }
}

/// A copper shape on one layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Rect(Rect),
    /// Segment with a round end cap of radius `r` (a track of width 2r).
    Capsule {
        a: Pt,
        b: Pt,
        r: f64,
    },
    Disk {
        c: Pt,
        r: f64,
    },
}

impl Shape {
    /// Bounding box (x0, y0, x1, y1).
    pub fn bbox(&self) -> (f64, f64, f64, f64) {
        match *self {
            Shape::Rect(r) => (r.x0(), r.y0(), r.x1(), r.y1()),
            Shape::Capsule { a, b, r } => (
                a.x.min(b.x) - r,
                a.y.min(b.y) - r,
                a.x.max(b.x) + r,
                a.y.max(b.y) + r,
            ),
            Shape::Disk { c, r } => (c.x - r, c.y - r, c.x + r, c.y + r),
        }
    }
}

pub fn dist_pp(a: Pt, b: Pt) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

pub fn dist_point_seg(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 <= 0.0 {
        return dist_pp(p, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    dist_pp(p, Pt::new(a.x + t * dx, a.y + t * dy))
}

pub fn dist_point_rect(p: Pt, r: &Rect) -> f64 {
    let dx = (r.x0() - p.x).max(0.0).max(p.x - r.x1());
    let dy = (r.y0() - p.y).max(0.0).max(p.y - r.y1());
    (dx * dx + dy * dy).sqrt()
}

fn orient(a: Pt, b: Pt, c: Pt) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn on_segment(a: Pt, b: Pt, p: Pt) -> bool {
    p.x >= a.x.min(b.x) - 1e-12
        && p.x <= a.x.max(b.x) + 1e-12
        && p.y >= a.y.min(b.y) - 1e-12
        && p.y <= a.y.max(b.y) + 1e-12
}

pub fn segments_intersect(a: Pt, b: Pt, c: Pt, d: Pt) -> bool {
    let (o1, o2, o3, o4) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    (o1 == 0.0 && on_segment(a, b, c))
        || (o2 == 0.0 && on_segment(a, b, d))
        || (o3 == 0.0 && on_segment(c, d, a))
        || (o4 == 0.0 && on_segment(c, d, b))
}

pub fn dist_seg_seg(a: Pt, b: Pt, c: Pt, d: Pt) -> f64 {
    if segments_intersect(a, b, c, d) {
        return 0.0;
    }
    dist_point_seg(a, c, d)
        .min(dist_point_seg(b, c, d))
        .min(dist_point_seg(c, a, b))
        .min(dist_point_seg(d, a, b))
}

pub fn dist_seg_rect(a: Pt, b: Pt, r: &Rect) -> f64 {
    if r.contains(a) || r.contains(b) {
        return 0.0;
    }
    let k = r.corners();
    for i in 0..4 {
        if segments_intersect(a, b, k[i], k[(i + 1) % 4]) {
            return 0.0;
        }
    }
    let mut d = dist_point_rect(a, r).min(dist_point_rect(b, r));
    for c in k {
        d = d.min(dist_point_seg(c, a, b));
    }
    d
}

pub fn dist_rect_rect(a: &Rect, b: &Rect) -> f64 {
    let dx = ((a.cx - b.cx).abs() - (a.w + b.w) / 2.0).max(0.0);
    let dy = ((a.cy - b.cy).abs() - (a.h + b.h) / 2.0).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// Distance from a point to a shape's copper (0 inside).
pub fn dist_point_shape(p: Pt, s: &Shape) -> f64 {
    match *s {
        Shape::Rect(r) => dist_point_rect(p, &r),
        Shape::Capsule { a, b, r } => (dist_point_seg(p, a, b) - r).max(0.0),
        Shape::Disk { c, r } => (dist_pp(p, c) - r).max(0.0),
    }
}

/// Edge-to-edge distance between two copper shapes (0 when they touch or
/// overlap).
pub fn dist_shapes(s: &Shape, t: &Shape) -> f64 {
    use Shape::*;
    let d = match (*s, *t) {
        (Rect(a), Rect(b)) => dist_rect_rect(&a, &b),
        (Rect(r), Capsule { a, b, r: w }) | (Capsule { a, b, r: w }, Rect(r)) => {
            dist_seg_rect(a, b, &r) - w
        }
        (Rect(r), Disk { c, r: rad }) | (Disk { c, r: rad }, Rect(r)) => {
            dist_point_rect(c, &r) - rad
        }
        (Capsule { a, b, r: w1 }, Capsule { a: c, b: d, r: w2 }) => {
            dist_seg_seg(a, b, c, d) - w1 - w2
        }
        (Capsule { a, b, r: w }, Disk { c, r: rad })
        | (Disk { c, r: rad }, Capsule { a, b, r: w }) => dist_point_seg(c, a, b) - w - rad,
        (Disk { c: c1, r: r1 }, Disk { c: c2, r: r2 }) => dist_pp(c1, c2) - r1 - r2,
    };
    d.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_and_segment_distances() {
        let r = Rect {
            cx: 0.0,
            cy: 0.0,
            w: 2.0,
            h: 1.0,
        };
        assert!((dist_point_rect(Pt::new(2.0, 0.0), &r) - 1.0).abs() < 1e-12);
        assert_eq!(dist_point_rect(Pt::new(0.5, 0.2), &r), 0.0);
        // Segment crossing the rectangle without an endpoint inside.
        assert_eq!(
            dist_seg_rect(Pt::new(-3.0, 0.0), Pt::new(3.0, 0.0), &r),
            0.0
        );
        assert!((dist_seg_rect(Pt::new(-3.0, 1.5), Pt::new(3.0, 1.5), &r) - 1.0).abs() < 1e-12);
        let s = Rect {
            cx: 4.0,
            cy: 0.0,
            w: 2.0,
            h: 1.0,
        };
        assert!((dist_rect_rect(&r, &s) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn capsules_and_disks() {
        let a = Shape::Capsule {
            a: Pt::new(0.0, 0.0),
            b: Pt::new(5.0, 0.0),
            r: 0.125,
        };
        let b = Shape::Capsule {
            a: Pt::new(0.0, 0.5),
            b: Pt::new(5.0, 0.5),
            r: 0.125,
        };
        assert!((dist_shapes(&a, &b) - 0.25).abs() < 1e-12);
        let v = Shape::Disk {
            c: Pt::new(2.0, 1.0),
            r: 0.3,
        };
        assert!((dist_shapes(&a, &v) - (1.0 - 0.125 - 0.3)).abs() < 1e-12);
        let crossing = Shape::Capsule {
            a: Pt::new(2.0, -1.0),
            b: Pt::new(2.0, 1.0),
            r: 0.125,
        };
        assert_eq!(dist_shapes(&a, &crossing), 0.0);
    }
}
