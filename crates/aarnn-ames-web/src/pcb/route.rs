// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Two-layer grid maze router (A*, Manhattan moves, vias), deterministic.
//!
//! Each layer keeps a keep-out map: a grid point is usable as a track
//! centreline for net `n` only when every copper shape of another net is at
//! least `track/2 + clearance` away, computed exactly from the shapes (pads,
//! committed tracks as capsules, vias as disks). A via needs
//! `via/2 + clearance` from other copper and stays off every pad. Moves are
//! Manhattan, so a segment between two usable grid points keeps the
//! clearance too; the design rule check verifies the result exactly.
//!
//! Multi-pin nets grow a tree: each search starts from all copper already
//! on the net and stops at the first unconnected pad it reaches. Nets that
//! fail are moved to the front and the board is routed again (rip-up and
//! reorder), a bounded number of times; the best pass is kept.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::atomic::{AtomicBool, Ordering};

use super::footprint::Package;
use super::geom::{Pt, Rect, Shape, dist_point_shape};
use super::place::{Placement, pad_at, round4};
use super::{Rules, Track, Unrouted, Via};

const FREE: i32 = -1;
const MULTI: i32 = -2;
const NONE: u32 = u32::MAX;
const MAX_PASSES: usize = 10;
const MAX_POPS: usize = 3_000_000;

// Move costs (integers keep the search deterministic).
const STEP_PREFERRED: u32 = 10;
const STEP_OTHER: u32 = 14;
const BEND: u32 = 6;
const VIA: u32 = 60;

#[derive(Debug, Clone, PartialEq)]
pub struct RouteResult {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub unrouted: Vec<Unrouted>,
    pub nets_total: usize,
    pub nets_routed: usize,
    pub connections_total: usize,
    pub connections_routed: usize,
    pub passes: usize,
}

struct PadCu {
    net: usize,
    label: String,
    rect: Rect,
    through: bool,
}

struct Board {
    nx: usize,
    ny: usize,
    pitch: f64,
    rules: Rules,
    pads: Vec<PadCu>,
    net_names: Vec<String>,
    /// pads per net (index = net id)
    net_pads: Vec<Vec<usize>>,
    edge_track: Vec<bool>,
    edge_via: Vec<bool>,
    via_forbid: Vec<bool>,
}

#[derive(Clone)]
struct Zones {
    track: [Vec<i32>; 2],
    via: Vec<i32>,
}

fn mark(zone: &mut i32, net: i32) {
    if *zone == FREE {
        *zone = net;
    } else if *zone != net {
        *zone = MULTI;
    }
}

impl Board {
    fn n(&self) -> usize {
        self.nx * self.ny
    }

    fn centre(&self, c: usize) -> Pt {
        Pt::new(
            (c % self.nx) as f64 * self.pitch,
            (c / self.nx) as f64 * self.pitch,
        )
    }

    /// Cells whose centre lies within `radius` of the shape (strictly).
    fn cells_near(&self, shape: &Shape, radius: f64, mut f: impl FnMut(usize)) {
        let (x0, y0, x1, y1) = shape.bbox();
        let i0 = (((x0 - radius) / self.pitch).floor().max(0.0)) as usize;
        let j0 = (((y0 - radius) / self.pitch).floor().max(0.0)) as usize;
        let i1 = ((((x1 + radius) / self.pitch).ceil()) as usize).min(self.nx - 1);
        let j1 = ((((y1 + radius) / self.pitch).ceil()) as usize).min(self.ny - 1);
        for j in j0..=j1 {
            for i in i0..=i1 {
                let c = j * self.nx + i;
                if dist_point_shape(self.centre(c), shape) < radius - 1e-9 {
                    f(c);
                }
            }
        }
    }

    fn track_radius(&self) -> f64 {
        self.rules.track_mm / 2.0 + self.rules.clearance_mm
    }

    fn via_radius(&self) -> f64 {
        self.rules.via_d_mm / 2.0 + self.rules.clearance_mm
    }

    /// Stamp a shape of `net` on `layers` into the keep-out maps.
    fn stamp(&self, zones: &mut Zones, shape: &Shape, layers: [bool; 2], net: usize) {
        let net = net as i32;
        let rt = self.track_radius();
        for (l, on) in layers.iter().enumerate() {
            if *on {
                self.cells_near(shape, rt, |c| mark(&mut zones.track[l][c], net));
            }
        }
        self.cells_near(shape, self.via_radius(), |c| mark(&mut zones.via[c], net));
    }

    fn pad_zones(&self) -> Zones {
        let mut z = Zones {
            track: [vec![FREE; self.n()], vec![FREE; self.n()]],
            via: vec![FREE; self.n()],
        };
        for p in &self.pads {
            self.stamp(&mut z, &Shape::Rect(p.rect), [true, p.through], p.net);
        }
        z
    }

    fn track_ok(&self, z: &Zones, l: usize, c: usize, net: i32) -> bool {
        self.edge_track[c] && (z.track[l][c] == FREE || z.track[l][c] == net)
    }

    fn via_ok(&self, z: &Zones, c: usize, net: i32) -> bool {
        self.edge_via[c]
            && !self.via_forbid[c]
            && (z.via[c] == FREE || z.via[c] == net)
            && self.track_ok(z, 0, c, net)
            && self.track_ok(z, 1, c, net)
    }

    /// Grid points inside a pad usable by its net, as (layer, cell).
    fn pad_cells(&self, z: &Zones, pad: usize) -> Vec<(usize, usize)> {
        let p = &self.pads[pad];
        let mut out = Vec::new();
        let i0 = (p.rect.x0() / self.pitch).ceil().max(0.0) as usize;
        let j0 = (p.rect.y0() / self.pitch).ceil().max(0.0) as usize;
        let i1 = ((p.rect.x1() / self.pitch).floor() as usize).min(self.nx - 1);
        let j1 = ((p.rect.y1() / self.pitch).floor() as usize).min(self.ny - 1);
        for l in 0..2 {
            if l == 1 && !p.through {
                continue;
            }
            for j in j0..=j1 {
                for i in i0..=i1 {
                    let c = j * self.nx + i;
                    if p.rect.contains(self.centre(c)) && self.track_ok(z, l, c, p.net as i32) {
                        out.push((l, c));
                    }
                }
            }
        }
        out
    }

    /// A* from `sources` to any cell of `targets` (pad ids); returns the
    /// path as (layer, cell) from a source to a target.
    fn search(
        &self,
        z: &Zones,
        net: usize,
        sources: &[(usize, usize)],
        target_of: &[u32],
        target_boxes: &[(usize, usize, usize, usize)],
        cancel: &AtomicBool,
    ) -> Option<Vec<(usize, usize)>> {
        let n = self.n();
        let net_i = net as i32;
        let states = 2 * n * 5;
        let mut g = vec![u32::MAX; states];
        let mut parent = vec![NONE; states];
        let mut heap: BinaryHeap<Reverse<(u32, u32, u32, u32)>> = BinaryHeap::new();
        let h = |c: usize| -> u32 {
            let (i, j) = (c % self.nx, c / self.nx);
            target_boxes
                .iter()
                .map(|&(i0, j0, i1, j1)| {
                    let dx = if i < i0 { i0 - i } else { i.saturating_sub(i1) };
                    let dy = if j < j0 { j0 - j } else { j.saturating_sub(j1) };
                    (dx + dy) as u32 * STEP_PREFERRED
                })
                .min()
                .unwrap_or(0)
        };
        let mut seq = 0u32;
        for &(l, c) in sources {
            let s = (l * n + c) * 5 + 4;
            if g[s] != 0 {
                g[s] = 0;
                let hc = h(c);
                heap.push(Reverse((hc, hc, seq, s as u32)));
                seq += 1;
            }
        }
        let mut pops = 0usize;
        while let Some(Reverse((_, _, _, s))) = heap.pop() {
            pops += 1;
            if pops > MAX_POPS || (pops.is_multiple_of(65_536) && cancel.load(Ordering::Relaxed)) {
                return None;
            }
            let s = s as usize;
            let dir = s % 5;
            let lc = s / 5;
            let (l, c) = (lc / n, lc % n);
            let gs = g[s];
            if target_of[lc] != NONE {
                let mut path = vec![(l, c)];
                let mut cur = s;
                while parent[cur] != NONE {
                    cur = parent[cur] as usize;
                    let lc = cur / 5;
                    path.push((lc / n, lc % n));
                }
                path.reverse();
                return Some(path);
            }
            let (i, j) = (c % self.nx, c / self.nx);
            let mut relax = |ns: usize, cost: u32, nc: usize, heap: &mut BinaryHeap<_>| {
                let ng = gs + cost;
                if ng < g[ns] {
                    g[ns] = ng;
                    parent[ns] = s as u32;
                    let hc = h(nc);
                    heap.push(Reverse((ng + hc, hc, seq, ns as u32)));
                    seq += 1;
                }
            };
            // dir: 0 +x, 1 -x, 2 +y, 3 -y
            let moves: [(usize, bool); 4] = [
                (c + 1, i + 1 < self.nx),
                (c.wrapping_sub(1), i > 0),
                (c + self.nx, j + 1 < self.ny),
                (c.wrapping_sub(self.nx), j > 0),
            ];
            for (d, (nc, ok)) in moves.into_iter().enumerate() {
                if !ok || !self.track_ok(z, l, nc, net_i) {
                    continue;
                }
                let horizontal = d < 2;
                let preferred = (l == 0) == horizontal;
                let mut cost = if preferred {
                    STEP_PREFERRED
                } else {
                    STEP_OTHER
                };
                if dir != 4 && dir != d {
                    cost += BEND;
                }
                relax(((l * n) + nc) * 5 + d, cost, nc, &mut heap);
            }
            if self.via_ok(z, c, net_i) {
                let ol = 1 - l;
                relax(((ol * n) + c) * 5 + 4, VIA, c, &mut heap);
            }
        }
        None
    }
}

/// Simplify a run of grid points to its corners.
fn corners(cells: &[(f64, f64)]) -> Vec<[f64; 2]> {
    let mut out: Vec<[f64; 2]> = Vec::new();
    for (k, &(x, y)) in cells.iter().enumerate() {
        if k > 0 && k + 1 < cells.len() {
            let (px, py) = cells[k - 1];
            let (nx, ny) = cells[k + 1];
            let straight = ((px - x).abs() < 1e-9 && (nx - x).abs() < 1e-9)
                || ((py - y).abs() < 1e-9 && (ny - y).abs() < 1e-9);
            if straight {
                continue;
            }
        }
        out.push([round4(x), round4(y)]);
    }
    out
}

struct Pass {
    tracks: Vec<Track>,
    vias: Vec<Via>,
    unrouted: Vec<Unrouted>,
    failed: Vec<usize>,
    connections_routed: usize,
    nets_routed: usize,
    length: f64,
}

fn route_pass(b: &Board, order: &[usize], cancel: &AtomicBool) -> Pass {
    let n = b.n();
    let mut z = b.pad_zones();
    let mut pass = Pass {
        tracks: Vec::new(),
        vias: Vec::new(),
        unrouted: Vec::new(),
        failed: Vec::new(),
        connections_routed: 0,
        nets_routed: 0,
        length: 0.0,
    };
    let half = b.rules.track_mm / 2.0;
    for &net in order {
        let pads = &b.net_pads[net];
        // Start from the pad nearest the net's centroid.
        let (sx, sy) = pads.iter().fold((0.0, 0.0), |(x, y), &p| {
            (x + b.pads[p].rect.cx, y + b.pads[p].rect.cy)
        });
        let (cx, cy) = (sx / pads.len() as f64, sy / pads.len() as f64);
        let first = *pads
            .iter()
            .min_by(|&&a, &&c| {
                let da = (b.pads[a].rect.cx - cx).abs() + (b.pads[a].rect.cy - cy).abs();
                let dc = (b.pads[c].rect.cx - cx).abs() + (b.pads[c].rect.cy - cy).abs();
                da.total_cmp(&dc).then(a.cmp(&c))
            })
            .expect("routable nets have pads");
        let mut tree: Vec<(usize, usize)> = b.pad_cells(&z, first);
        let mut pending: Vec<usize> = pads.iter().copied().filter(|&p| p != first).collect();
        let mut failure: Option<String> = None;
        if tree.is_empty() {
            failure = Some(format!(
                "no usable grid point in pad {}",
                b.pads[first].label
            ));
        }
        while failure.is_none() && !pending.is_empty() {
            let mut target_of = vec![NONE; 2 * n];
            let mut boxes = Vec::new();
            for &p in &pending {
                let cells = b.pad_cells(&z, p);
                if cells.is_empty() {
                    continue;
                }
                let (mut i0, mut j0, mut i1, mut j1) = (usize::MAX, usize::MAX, 0, 0);
                for &(l, c) in &cells {
                    target_of[l * n + c] = p as u32;
                    let (i, j) = (c % b.nx, c / b.nx);
                    i0 = i0.min(i);
                    j0 = j0.min(j);
                    i1 = i1.max(i);
                    j1 = j1.max(j);
                }
                boxes.push((i0, j0, i1, j1));
            }
            if boxes.is_empty() {
                failure = Some("no usable grid point in the remaining pads".into());
                break;
            }
            let Some(path) = b.search(&z, net, &tree, &target_of, &boxes, cancel) else {
                failure = Some("no path within the clearance rules".into());
                break;
            };
            let &(ll, lc) = path.last().expect("non-empty path");
            let reached = target_of[ll * n + lc] as usize;
            // Commit the path as tracks and vias.
            let mut run: Vec<(f64, f64)> = Vec::new();
            let mut run_layer = path[0].0;
            let flush =
                |run: &mut Vec<(f64, f64)>, layer: usize, pass: &mut Pass, z: &mut Zones| {
                    if run.len() >= 2 {
                        let points = corners(run);
                        for w in points.windows(2) {
                            let shape = Shape::Capsule {
                                a: Pt::new(w[0][0], w[0][1]),
                                b: Pt::new(w[1][0], w[1][1]),
                                r: half,
                            };
                            let mut layers = [false; 2];
                            layers[layer] = true;
                            b.stamp(z, &shape, layers, net);
                            pass.length +=
                                ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt();
                        }
                        pass.tracks.push(Track {
                            net: b.net_names[net].clone(),
                            layer: if layer == 0 { "top" } else { "bottom" }.into(),
                            width: b.rules.track_mm,
                            points,
                        });
                    }
                    run.clear();
                };
            for (k, &(l, c)) in path.iter().enumerate() {
                let p = b.centre(c);
                if k > 0 && l != run_layer {
                    flush(&mut run, run_layer, &mut pass, &mut z);
                    let via = Shape::Disk {
                        c: p,
                        r: b.rules.via_d_mm / 2.0,
                    };
                    b.stamp(&mut z, &via, [true, true], net);
                    pass.vias.push(Via {
                        net: b.net_names[net].clone(),
                        x: round4(p.x),
                        y: round4(p.y),
                        d: b.rules.via_d_mm,
                        drill: b.rules.via_drill_mm,
                    });
                    run_layer = l;
                }
                run.push((p.x, p.y));
            }
            flush(&mut run, run_layer, &mut pass, &mut z);
            tree.extend(path.iter().copied());
            tree.extend(b.pad_cells(&z, reached));
            tree.sort_unstable();
            tree.dedup();
            pending.retain(|&p| p != reached);
            pass.connections_routed += 1;
        }
        if let Some(reason) = failure {
            pass.failed.push(net);
            pass.unrouted.push(Unrouted {
                net: b.net_names[net].clone(),
                pads: pending.iter().map(|&p| b.pads[p].label.clone()).collect(),
                reason,
            });
        } else {
            pass.nets_routed += 1;
        }
    }
    pass
}

/// Route every net with two or more pads.
pub fn route(
    pkgs: &[Package],
    placement: &Placement,
    rules: &Rules,
    cancel: &AtomicBool,
) -> Result<RouteResult, String> {
    let pitch = rules.grid_mm;
    let nx = (placement.w / pitch).floor() as usize + 1;
    let ny = (placement.h / pitch).floor() as usize + 1;
    let mut net_ids: BTreeMap<String, usize> = BTreeMap::new();
    let mut net_names: Vec<String> = Vec::new();
    let mut pads = Vec::new();
    for (pkg, spot) in pkgs.iter().zip(&placement.spots) {
        for pad in &pkg.footprint.pads {
            let name = pkg
                .nets
                .get(&pad.name)
                .cloned()
                .unwrap_or_else(|| format!("NC-{}.{}", pkg.reference, pad.name));
            let id = *net_ids.entry(name.clone()).or_insert_with(|| {
                net_names.push(name.clone());
                net_names.len() - 1
            });
            let (x, y, w, h) = pad_at(pad, *spot);
            pads.push(PadCu {
                net: id,
                label: format!("{}.{}", pkg.reference, pad.name),
                rect: Rect { cx: x, cy: y, w, h },
                through: pad.drill.is_some(),
            });
        }
    }
    let mut net_pads = vec![Vec::new(); net_names.len()];
    for (i, p) in pads.iter().enumerate() {
        net_pads[p.net].push(i);
    }
    let n = nx * ny;
    let mut b = Board {
        nx,
        ny,
        pitch,
        rules: *rules,
        pads,
        net_names,
        net_pads,
        edge_track: vec![false; n],
        edge_via: vec![false; n],
        via_forbid: vec![false; n],
    };
    let et = rules.track_mm / 2.0 + rules.edge_clearance_mm;
    let ev = rules.via_d_mm / 2.0 + rules.edge_clearance_mm;
    for c in 0..n {
        let p = b.centre(c);
        let d = p.x.min(p.y).min(placement.w - p.x).min(placement.h - p.y);
        b.edge_track[c] = d >= et - 1e-9;
        b.edge_via[c] = d >= ev - 1e-9;
    }
    let mut forbid = vec![false; n];
    for p in &b.pads {
        b.cells_near(&Shape::Rect(p.rect), b.via_radius(), |c| forbid[c] = true);
    }
    b.via_forbid = forbid;

    let routable: Vec<usize> = (0..b.net_names.len())
        .filter(|&id| b.net_pads[id].len() >= 2)
        .collect();
    let connections_total: usize = routable.iter().map(|&id| b.net_pads[id].len() - 1).sum();
    // Initial order: fewest pads first, then shortest span, then name.
    let mut order = routable.clone();
    let span = |id: usize| {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &p in &b.net_pads[id] {
            let r = b.pads[p].rect;
            x0 = x0.min(r.cx);
            y0 = y0.min(r.cy);
            x1 = x1.max(r.cx);
            y1 = y1.max(r.cy);
        }
        (x1 - x0) + (y1 - y0)
    };
    order.sort_by(|&a, &c| {
        b.net_pads[a]
            .len()
            .cmp(&b.net_pads[c].len())
            .then(span(a).total_cmp(&span(c)))
            .then(b.net_names[a].cmp(&b.net_names[c]))
    });
    let mut best: Option<Pass> = None;
    let mut passes = 0;
    let mut seen: Vec<Vec<usize>> = Vec::new();
    for _ in 0..MAX_PASSES {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        passes += 1;
        seen.push(order.clone());
        let pass = route_pass(&b, &order, cancel);
        let failed = pass.failed.clone();
        let better = best.as_ref().is_none_or(|bp| {
            pass.connections_routed > bp.connections_routed
                || (pass.connections_routed == bp.connections_routed && pass.length < bp.length)
        });
        if better {
            best = Some(pass);
        }
        if failed.is_empty() {
            break;
        }
        let mut next: Vec<usize> = failed.clone();
        next.extend(order.iter().copied().filter(|id| !failed.contains(id)));
        if seen.contains(&next) {
            break;
        }
        order = next;
    }
    let best = best.expect("at least one pass");
    Ok(RouteResult {
        tracks: best.tracks,
        vias: best.vias,
        unrouted: best.unrouted,
        nets_total: routable.len(),
        nets_routed: best.nets_routed,
        connections_total,
        connections_routed: best.connections_routed,
        passes,
    })
}
