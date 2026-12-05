// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Deterministic placement grouped by net connectivity: the part with the
//! most pins goes in the middle, the header on the left edge, and every
//! other part, in order of how strongly it connects to what is already
//! placed, at the legal position and rotation that minimises the distance
//! from its pads to the nearest placed pads of the same nets.

use std::collections::{BTreeMap, BTreeSet};

use super::footprint::{GND, Package, PadDef};
use super::{PlacedComponent, PlacedPad, Rules};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f64,
    pub y: f64,
    /// 0 or 90 degrees.
    pub rot: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub w: f64,
    pub h: f64,
    /// One spot per package, same order as the packages.
    pub spots: Vec<Spot>,
}

/// Spacing kept between courtyards, and between courtyards and the edge.
const SPACING: f64 = 0.5;
const EDGE: f64 = 0.75;
const STEP: f64 = 0.5;

fn rotate(x: f64, y: f64, rot: u32) -> (f64, f64) {
    if rot == 90 { (-y, x) } else { (x, y) }
}

fn snap(v: f64, grid: f64) -> f64 {
    (v / grid).round() * grid
}

/// A pad's absolute centre and size for a package at a spot.
pub fn pad_at(pad: &PadDef, spot: Spot) -> (f64, f64, f64, f64) {
    let (dx, dy) = rotate(pad.x, pad.y, spot.rot);
    let (w, h) = if spot.rot == 90 {
        (pad.h, pad.w)
    } else {
        (pad.w, pad.h)
    };
    (spot.x + dx, spot.y + dy, w, h)
}

fn courtyard(pkg: &Package, spot: Spot) -> Box4 {
    let (w, h) = pkg.footprint.courtyard;
    let (w, h) = if spot.rot == 90 { (h, w) } else { (w, h) };
    (
        spot.x - w / 2.0,
        spot.y - h / 2.0,
        spot.x + w / 2.0,
        spot.y + h / 2.0,
    )
}

fn overlaps(a: Box4, b: Box4) -> bool {
    a.0 < b.2 + SPACING && b.0 < a.2 + SPACING && a.1 < b.3 + SPACING && b.1 < a.3 + SPACING
}

fn is_power(net: &str) -> bool {
    net == GND || net == "VCC" || net == "VEE"
}

type Box4 = (f64, f64, f64, f64);

fn commit<'a>(
    pkgs: &'a [Package],
    i: usize,
    spot: Spot,
    spots: &mut [Option<Spot>],
    boxes: &mut Vec<Box4>,
    placed_pads: &mut BTreeMap<&'a str, Vec<(f64, f64)>>,
) {
    spots[i] = Some(spot);
    boxes.push(courtyard(&pkgs[i], spot));
    for pad in &pkgs[i].footprint.pads {
        if let Some(net) = pkgs[i].nets.get(&pad.name) {
            let (x, y, _, _) = pad_at(pad, spot);
            placed_pads.entry(net.as_str()).or_default().push((x, y));
        }
    }
}

/// Place the packages on a board whose area is `factor` times the summed
/// courtyard area. `None` when they do not fit.
pub fn place(pkgs: &[Package], factor: f64, rules: &Rules) -> Option<Placement> {
    let area: f64 = pkgs
        .iter()
        .map(|p| (p.footprint.courtyard.0 + SPACING) * (p.footprint.courtyard.1 + SPACING))
        .sum();
    let h = ((area * factor / 1.3).sqrt() / STEP).ceil() * STEP;
    let h = h.max(12.0);
    let w = ((1.3 * h) / STEP).ceil() * STEP;
    let grid = rules.grid_mm;
    let mut spots: Vec<Option<Spot>> = vec![None; pkgs.len()];
    let mut boxes: Vec<Box4> = Vec::new();
    // net -> placed pad centres
    let mut placed_pads: BTreeMap<&str, Vec<(f64, f64)>> = BTreeMap::new();
    let fits = |b: Box4, boxes: &[Box4]| {
        b.0 >= EDGE
            && b.1 >= EDGE
            && b.2 <= w - EDGE
            && b.3 <= h - EDGE
            && !boxes.iter().any(|o| overlaps(b, *o))
    };
    // 1. The part with the most connected pads in the middle.
    let centre = (0..pkgs.len())
        .filter(|&i| pkgs[i].reference != "J1")
        .max_by(|&a, &b| {
            pkgs[a]
                .nets
                .len()
                .cmp(&pkgs[b].nets.len())
                .then_with(|| pkgs[b].reference.cmp(&pkgs[a].reference))
        })?;
    let spot = Spot {
        x: snap(w / 2.0, grid),
        y: snap(h / 2.0, grid),
        rot: 0,
    };
    if !fits(courtyard(&pkgs[centre], spot), &boxes) {
        return None;
    }
    commit(pkgs, centre, spot, &mut spots, &mut boxes, &mut placed_pads);
    // 2. The header on the left edge, centred.
    if let Some(j) = pkgs.iter().position(|p| p.reference == "J1")
        && j != centre
    {
        let (cw, _) = pkgs[j].footprint.courtyard;
        let spot = Spot {
            x: snap(EDGE + cw / 2.0 + 0.25, grid),
            y: snap(h / 2.0, grid),
            rot: 0,
        };
        if !fits(courtyard(&pkgs[j], spot), &boxes) {
            return None;
        }
        commit(pkgs, j, spot, &mut spots, &mut boxes, &mut placed_pads);
    }
    // 3. The rest, strongest connection to the placed parts first.
    loop {
        let next = (0..pkgs.len())
            .filter(|&i| spots[i].is_none())
            .max_by(|&a, &b| {
                let score = |i: usize| {
                    let mut signal = 0usize;
                    let mut power = 0usize;
                    for net in pkgs[i].nets.values() {
                        if placed_pads.contains_key(net.as_str()) {
                            if is_power(net) {
                                power += 1;
                            } else {
                                signal += 1;
                            }
                        }
                    }
                    (signal, power)
                };
                score(a)
                    .cmp(&score(b))
                    .then_with(|| pkgs[b].reference.cmp(&pkgs[a].reference))
            });
        let Some(i) = next else { break };
        let mut best: Option<(f64, Spot)> = None;
        let nx = ((w - 2.0 * EDGE) / STEP).floor() as i64;
        let ny = ((h - 2.0 * EDGE) / STEP).floor() as i64;
        for rot in [0, 90] {
            for iy in 0..=ny {
                for ix in 0..=nx {
                    let spot = Spot {
                        x: snap(EDGE + ix as f64 * STEP, grid),
                        y: snap(EDGE + iy as f64 * STEP, grid),
                        rot,
                    };
                    if !fits(courtyard(&pkgs[i], spot), &boxes) {
                        continue;
                    }
                    let mut cost = 0.0;
                    for pad in &pkgs[i].footprint.pads {
                        let Some(net) = pkgs[i].nets.get(&pad.name) else {
                            continue;
                        };
                        let (x, y, _, _) = pad_at(pad, spot);
                        if let Some(others) = placed_pads.get(net.as_str()) {
                            let d = others
                                .iter()
                                .map(|(ox, oy)| (x - ox).abs() + (y - oy).abs())
                                .fold(f64::INFINITY, f64::min);
                            cost += if is_power(net) { 0.5 * d } else { d };
                        }
                    }
                    cost += 0.05 * ((spot.x - w / 2.0).abs() + (spot.y - h / 2.0).abs());
                    if best.is_none_or(|(c, _)| cost < c - 1e-9) {
                        best = Some((cost, spot));
                    }
                }
            }
        }
        let (_, spot) = best?;
        commit(pkgs, i, spot, &mut spots, &mut boxes, &mut placed_pads);
    }
    Some(Placement {
        w,
        h,
        spots: spots.into_iter().collect::<Option<Vec<_>>>()?,
    })
}

/// The same placement on the smallest board that holds every courtyard
/// with `margin` mm of routing room beyond the edge keep-out.
pub fn compact(pkgs: &[Package], placement: &Placement, margin: f64, grid: f64) -> Placement {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (pkg, spot) in pkgs.iter().zip(&placement.spots) {
        let b = courtyard(pkg, *spot);
        x0 = x0.min(b.0);
        y0 = y0.min(b.1);
        x1 = x1.max(b.2);
        y1 = y1.max(b.3);
    }
    let pad = EDGE + margin;
    let dx = snap(pad - x0, grid);
    let dy = snap(pad - y0, grid);
    let w = ((x1 + dx + pad) / STEP).ceil() * STEP;
    let h = ((y1 + dy + pad) / STEP).ceil() * STEP;
    Placement {
        w: w.min(placement.w),
        h: h.min(placement.h),
        spots: placement
            .spots
            .iter()
            .map(|s| Spot {
                x: s.x + dx,
                y: s.y + dy,
                rot: s.rot,
            })
            .collect(),
    }
}

/// The placed components with absolute pads, for the layout JSON.
pub fn placed_components(pkgs: &[Package], placement: &Placement) -> Vec<PlacedComponent> {
    let mut out: Vec<PlacedComponent> = pkgs
        .iter()
        .zip(&placement.spots)
        .map(|(pkg, spot)| {
            let pads = pkg
                .footprint
                .pads
                .iter()
                .map(|pad| {
                    let (x, y, w, h) = pad_at(pad, *spot);
                    PlacedPad {
                        name: pad.name.clone(),
                        net: pkg.nets.get(&pad.name).cloned(),
                        function: pkg.functions.get(&pad.name).cloned(),
                        x: round4(x),
                        y: round4(y),
                        w: round4(w),
                        h: round4(h),
                        layer: if pad.drill.is_some() { "both" } else { "top" }.into(),
                        shape: if pad.round { "circle" } else { "rect" }.into(),
                        drill: pad.drill,
                    }
                })
                .collect();
            let (bw, bh) = pkg.footprint.body;
            let body = if spot.rot == 90 { [bh, bw] } else { [bw, bh] };
            let (cw, ch) = pkg.footprint.courtyard;
            let courtyard = if spot.rot == 90 { [ch, cw] } else { [cw, ch] };
            PlacedComponent {
                reference: pkg.reference.clone(),
                footprint: pkg.footprint.name.into(),
                kicad_footprint: pkg.footprint.kicad.into(),
                value: pkg.value.clone(),
                part: pkg.part.clone(),
                x: round4(spot.x),
                y: round4(spot.y),
                rot: spot.rot,
                body,
                courtyard,
                implements: pkg.implements.clone(),
                pads,
            }
        })
        .collect();
    out.sort_by(|a, b| a.reference.cmp(&b.reference));
    out
}

pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Nets with at least two pads (the ones that need routing).
pub fn routable_nets(pkgs: &[Package]) -> BTreeSet<String> {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for p in pkgs {
        for net in p.nets.values() {
            *count.entry(net.as_str()).or_default() += 1;
        }
    }
    count
        .into_iter()
        .filter(|(_, n)| *n >= 2)
        .map(|(k, _)| k.to_string())
        .collect()
}
