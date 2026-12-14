// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! PCB tests on the real oscillator records (hardware and simulated) and on
//! oscillator netlists generated across the CAB code range: every net is
//! routed, no shorts, clearance and edge clearance respected, every pad
//! connected, and the result is deterministic.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use aarnn_fpaa_orchestrator::board::CabConfig;
use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, oscillator_circuit};

use super::geom::{Pt, Rect, Shape, dist_shapes};
use super::*;

fn fixtures() -> Vec<CircuitRecord> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut out = Vec::new();
    for dir in ["circuits-hw", "circuits-sim"] {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(root.join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        paths.sort();
        for p in paths {
            out.push(serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap());
        }
    }
    assert!(out.len() >= 6);
    out
}

/// Independent geometric audit (not the DRC module): different-net copper
/// on the same layer keeps the clearance and never overlaps.
fn audit_clearance(layout: &Layout) {
    let mut shapes: Vec<(String, usize, Shape, String)> = Vec::new();
    for c in &layout.components {
        for p in &c.pads {
            let r = Shape::Rect(Rect {
                cx: p.x,
                cy: p.y,
                w: p.w,
                h: p.h,
            });
            let net = p.net.clone().unwrap_or_default();
            shapes.push((net.clone(), 0, r, format!("{}.{}", c.reference, p.name)));
            if p.layer == "both" {
                shapes.push((net, 1, r, format!("{}.{}", c.reference, p.name)));
            }
        }
    }
    for t in &layout.tracks {
        let l = usize::from(t.layer == "bottom");
        for w in t.points.windows(2) {
            shapes.push((
                t.net.clone(),
                l,
                Shape::Capsule {
                    a: Pt::new(w[0][0], w[0][1]),
                    b: Pt::new(w[1][0], w[1][1]),
                    r: t.width / 2.0,
                },
                "track".into(),
            ));
        }
    }
    for v in &layout.vias {
        for l in 0..2 {
            shapes.push((
                v.net.clone(),
                l,
                Shape::Disk {
                    c: Pt::new(v.x, v.y),
                    r: v.d / 2.0,
                },
                "via".into(),
            ));
        }
    }
    for i in 0..shapes.len() {
        for j in (i + 1)..shapes.len() {
            let (a, b) = (&shapes[i], &shapes[j]);
            if a.1 != b.1 || a.0 == b.0 {
                continue;
            }
            let d = dist_shapes(&a.2, &b.2);
            assert!(
                d > 0.0,
                "short between {} ({}) and {} ({})",
                a.0,
                a.3,
                b.0,
                b.3
            );
            assert!(
                d >= layout.rules.clearance_mm - 1e-6,
                "clearance {d:.4} mm between {} ({}) and {} ({})",
                a.0,
                a.3,
                b.0,
                b.3
            );
        }
    }
}

fn assert_complete(layout: &Layout) {
    assert!(
        layout.unrouted.is_empty(),
        "{}: unrouted {:?}",
        layout.circuit,
        layout.unrouted
    );
    assert_eq!(layout.stats.routed_pct, 100.0);
    assert!(
        layout.drc.ok,
        "{}: DRC {:?}",
        layout.circuit, layout.drc.violations
    );
    assert!(drc::disconnected_nets(layout).is_empty());
    audit_clearance(layout);
    // Every pad with a net is on a routed net (no orphan pads).
    for c in &layout.components {
        for p in &c.pads {
            assert!(p.net.is_some(), "{}.{} has no net", c.reference, p.name);
        }
    }
}

#[test]
fn real_oscillator_records_route_completely_and_pass_drc() {
    let cancel = AtomicBool::new(false);
    for record in fixtures() {
        let spice = record.spice.as_ref().unwrap();
        let layout = build_layout(&record.id, "h", spice, false, &cancel).unwrap();
        assert_complete(&layout);
        // Every net of the oscillator netlist is on the board.
        for net in spice.nets.keys() {
            let name = footprint::board_net(net);
            assert!(
                layout
                    .components
                    .iter()
                    .any(|c| c.pads.iter().any(|p| p.net.as_deref() == Some(&name))),
                "{net} missing"
            );
        }
        assert_eq!(layout.board.layers, 2);
        assert!(layout.board.w_mm < 60.0 && layout.board.h_mm < 50.0);
    }
}

#[test]
fn layout_is_deterministic() {
    let cancel = AtomicBool::new(false);
    let record = &fixtures()[0];
    let a = build_layout(
        &record.id,
        "h",
        record.spice.as_ref().unwrap(),
        false,
        &cancel,
    )
    .unwrap();
    let b = build_layout(
        &record.id,
        "h",
        record.spice.as_ref().unwrap(),
        false,
        &cancel,
    )
    .unwrap();
    assert_eq!(a, b);
    assert_eq!(svg::render(&a), svg::render(&b));
}

#[test]
fn generated_oscillators_across_the_code_range_route() {
    let cancel = AtomicBool::new(false);
    let configs = [
        ([128, 127, 1, 10, 128, 127, 10, 1], Some(8), Some(195)),
        ([255, 255, 1, 32, 252, 252, 32, 1], Some(23), Some(207)),
        ([40, 40, 2, 90, 60, 61, 70, 3], Some(1), Some(10)),
        ([10, 12, 1, 200, 9, 9, 180, 1], None, Some(50)),
    ];
    for (caps, sys, clk) in configs {
        let f_cab = 16e6 / (f64::from(sys.unwrap_or(0).max(1)) * 2.0 * f64::from(clk.unwrap()));
        let cfg = CabConfig {
            caps,
            sys_code: sys,
            clock0_code: clk,
            f_cab_hz: Some(f_cab),
        };
        let spice = oscillator_circuit(&cfg, f_cab, "generated").unwrap();
        let layout = build_layout("generated", "h", &spice, false, &cancel).unwrap();
        assert_complete(&layout);
    }
}

#[test]
fn drc_detects_a_short_and_a_clearance_violation() {
    let cancel = AtomicBool::new(false);
    let record = &fixtures()[0];
    let mut layout = build_layout(
        &record.id,
        "h",
        record.spice.as_ref().unwrap(),
        false,
        &cancel,
    )
    .unwrap();
    assert!(layout.drc.ok);
    // A track of one net laid across a pad of another: a short.
    let u1 = layout
        .components
        .iter()
        .find(|c| c.reference == "U1")
        .unwrap();
    let pad = u1.pads.iter().find(|p| p.name == "4").unwrap().clone();
    let mut bad = layout.clone();
    bad.tracks.push(Track {
        net: "V1".into(),
        layer: "top".into(),
        width: 0.25,
        points: vec![[pad.x - 1.0, pad.y], [pad.x + 1.0, pad.y]],
    });
    let drc = drc::check(&bad);
    assert!(!drc.ok);
    assert!(drc.violations.iter().any(|v| v.kind == "short"));
    // A parallel track 0.1 mm from a pad edge: clearance.
    let mut near = layout.clone();
    near.tracks.push(Track {
        net: "V1".into(),
        layer: "top".into(),
        width: 0.25,
        points: vec![
            [pad.x - 0.5, pad.y - pad.h / 2.0 - 0.225],
            [pad.x + 0.5, pad.y - pad.h / 2.0 - 0.225],
        ],
    });
    let drc = drc::check(&near);
    assert!(drc.violations.iter().any(|v| v.kind == "clearance"));
    // Removing a track breaks connectivity unless the net is reported.
    layout.tracks.remove(0);
    assert!(!drc::disconnected_nets(&layout).is_empty());
}

#[test]
fn packages_map_sections_to_one_quad_and_add_the_header() {
    let record = &fixtures()[0];
    let (pkgs, notes) = packages(record.spice.as_ref().unwrap(), false).unwrap();
    let u1 = pkgs.iter().find(|p| p.reference == "U1").unwrap();
    assert_eq!(u1.implements, vec!["U1A", "U1B", "U1C"]);
    assert_eq!(u1.nets["4"], "VCC");
    assert_eq!(u1.nets["11"], "VEE");
    assert_eq!(u1.nets["3"], GND);
    assert!(notes.iter().any(|n| n.contains("unused")));
    let j1 = pkgs.iter().find(|p| p.reference == "J1").unwrap();
    let nets: Vec<&str> = j1.nets.values().map(String::as_str).collect();
    assert_eq!(nets, vec!["VCC", "VEE", GND, "V1", "V2", "V3"]);
    let net = kicad::netlist(&record.id, &record.title, "2026-12-05T00:00:00Z", &pkgs);
    assert!(net.starts_with("(export (version \"E\")"));
    assert!(net.contains("(comp (ref \"U1\")"));
    assert!(net.contains("(name \"GND\")"));
    assert_eq!(net.matches('(').count(), net.matches(')').count());
}
