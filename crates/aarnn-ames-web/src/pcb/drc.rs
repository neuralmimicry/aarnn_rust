// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Exact design-rule check on the finished layout: copper of different nets
//! must not touch (short) and must keep the clearance; copper keeps the edge
//! clearance; every net the router reports as routed must actually join all
//! of its pads (connectivity through touching copper, vias and plated
//! holes).

use super::geom::{Pt, Rect, Shape, dist_shapes};
use super::{Layout, Violation};

struct Item {
    /// Physical object (a via or plated pad is one object on both layers).
    object: usize,
    net: String,
    layer: usize,
    shape: Shape,
    pad: Option<String>,
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[ra.max(rb)] = ra.min(rb);
    }
}

fn layer_name(l: usize) -> String {
    if l == 0 { "top" } else { "bottom" }.into()
}

fn centre(s: &Shape) -> Pt {
    let (x0, y0, x1, y1) = s.bbox();
    Pt::new((x0 + x1) / 2.0, (y0 + y1) / 2.0)
}

fn round(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub fn check(layout: &Layout) -> super::Drc {
    let rules = layout.rules;
    let mut items: Vec<Item> = Vec::new();
    let mut objects = 0usize;
    for comp in &layout.components {
        for pad in &comp.pads {
            let net = pad
                .net
                .clone()
                .unwrap_or_else(|| format!("NC-{}.{}", comp.reference, pad.name));
            let shape = Shape::Rect(Rect {
                cx: pad.x,
                cy: pad.y,
                w: pad.w,
                h: pad.h,
            });
            let layers: &[usize] = if pad.layer == "both" { &[0, 1] } else { &[0] };
            for &l in layers {
                items.push(Item {
                    object: objects,
                    net: net.clone(),
                    layer: l,
                    shape,
                    pad: Some(format!("{}.{}", comp.reference, pad.name)),
                });
            }
            objects += 1;
        }
    }
    for t in &layout.tracks {
        let l = usize::from(t.layer == "bottom");
        for w in t.points.windows(2) {
            items.push(Item {
                object: objects,
                net: t.net.clone(),
                layer: l,
                shape: Shape::Capsule {
                    a: Pt::new(w[0][0], w[0][1]),
                    b: Pt::new(w[1][0], w[1][1]),
                    r: t.width / 2.0,
                },
                pad: None,
            });
            objects += 1;
        }
    }
    for v in &layout.vias {
        for l in 0..2 {
            items.push(Item {
                object: objects,
                net: v.net.clone(),
                layer: l,
                shape: Shape::Disk {
                    c: Pt::new(v.x, v.y),
                    r: v.d / 2.0,
                },
                pad: None,
            });
        }
        objects += 1;
    }

    let mut violations = Vec::new();
    let mut parent: Vec<usize> = (0..objects).collect();
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            let (a, b) = (&items[i], &items[j]);
            if a.layer != b.layer || a.object == b.object {
                continue;
            }
            // Cheap reject on bounding boxes.
            let (ax0, ay0, ax1, ay1) = a.shape.bbox();
            let (bx0, by0, bx1, by1) = b.shape.bbox();
            let reach = rules.clearance_mm + 1e-6;
            if ax0 > bx1 + reach || bx0 > ax1 + reach || ay0 > by1 + reach || by0 > ay1 + reach {
                continue;
            }
            let d = dist_shapes(&a.shape, &b.shape);
            if a.net == b.net {
                if d <= 1e-6 {
                    union(&mut parent, a.object, b.object);
                }
                continue;
            }
            if d < rules.clearance_mm - 1e-6 {
                let at = centre(&a.shape);
                let bt = centre(&b.shape);
                let mut nets = vec![a.net.clone(), b.net.clone()];
                nets.sort();
                violations.push(Violation {
                    kind: if d <= 1e-9 { "short" } else { "clearance" }.into(),
                    nets,
                    layer: Some(layer_name(a.layer)),
                    x: round((at.x + bt.x) / 2.0),
                    y: round((at.y + bt.y) / 2.0),
                    distance_mm: round(d),
                    required_mm: rules.clearance_mm,
                });
            }
        }
    }
    for it in &items {
        let (x0, y0, x1, y1) = it.shape.bbox();
        let d = x0
            .min(y0)
            .min(layout.board.w_mm - x1)
            .min(layout.board.h_mm - y1);
        if d < rules.edge_clearance_mm - 1e-6 {
            let c = centre(&it.shape);
            violations.push(Violation {
                kind: "edge".into(),
                nets: vec![it.net.clone()],
                layer: Some(layer_name(it.layer)),
                x: round(c.x),
                y: round(c.y),
                distance_mm: round(d.max(0.0)),
                required_mm: rules.edge_clearance_mm,
            });
        }
    }
    // Connectivity of nets the router reports as complete.
    let unrouted: std::collections::BTreeSet<&str> =
        layout.unrouted.iter().map(|u| u.net.as_str()).collect();
    let mut groups: std::collections::BTreeMap<&str, std::collections::BTreeSet<usize>> =
        std::collections::BTreeMap::new();
    let mut pad_pos: std::collections::BTreeMap<&str, Pt> = std::collections::BTreeMap::new();
    for it in &items {
        if it.pad.is_some() && !it.net.starts_with("NC-") {
            let root = find(&mut parent, it.object);
            groups.entry(it.net.as_str()).or_default().insert(root);
            pad_pos
                .entry(it.net.as_str())
                .or_insert_with(|| centre(&it.shape));
        }
    }
    for (net, roots) in groups {
        if roots.len() > 1 && !unrouted.contains(net) {
            let at = pad_pos[net];
            violations.push(Violation {
                kind: "unconnected".into(),
                nets: vec![net.to_string()],
                layer: None,
                x: round(at.x),
                y: round(at.y),
                distance_mm: 0.0,
                required_mm: 0.0,
            });
        }
    }
    super::Drc {
        ok: violations.is_empty(),
        violations,
    }
}

/// Pads of `net` that are not joined to the rest of their net, per the
/// copper actually on the board (used by the tests).
pub fn disconnected_nets(layout: &Layout) -> Vec<String> {
    let mut copy = layout.clone();
    copy.unrouted.clear();
    check(&copy)
        .violations
        .into_iter()
        .filter(|v| v.kind == "unconnected")
        .flat_map(|v| v.nets)
        .collect()
}
