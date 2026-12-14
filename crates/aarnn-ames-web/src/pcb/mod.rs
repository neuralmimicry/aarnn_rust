// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A dedicated PCB for a circuit record's continuous-time equivalent:
//! footprints, connectivity-grouped placement and a deterministic two-layer
//! maze (A*) autorouter on a 0.25 mm grid with vias, then an exact design
//! rule check. Everything here is pure and deterministic: the same record
//! always gives the same board.

pub mod drc;
pub mod footprint;
pub mod geom;
pub mod kicad;
pub mod place;
pub mod route;
pub mod svg;

use std::sync::atomic::AtomicBool;

use aarnn_fpaa_orchestrator::circuit::SpiceCircuit;
use serde::{Deserialize, Serialize};

pub use footprint::{GND, Package, packages};

/// Grid, track, clearance and via rules (millimetres).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub grid_mm: f64,
    pub track_mm: f64,
    pub clearance_mm: f64,
    pub via_d_mm: f64,
    pub via_drill_mm: f64,
    pub edge_clearance_mm: f64,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            grid_mm: 0.25,
            track_mm: 0.25,
            clearance_mm: 0.2,
            via_d_mm: 0.6,
            via_drill_mm: 0.3,
            edge_clearance_mm: 0.3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardInfo {
    pub w_mm: f64,
    pub h_mm: f64,
    pub layers: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedPad {
    pub name: String,
    pub net: Option<String>,
    pub function: Option<String>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// `top` (SMD) or `both` (through-hole).
    pub layer: String,
    /// `rect` or `circle`.
    pub shape: String,
    pub drill: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedComponent {
    #[serde(rename = "ref")]
    pub reference: String,
    pub footprint: String,
    pub kicad_footprint: String,
    pub value: String,
    pub part: String,
    pub x: f64,
    pub y: f64,
    /// Degrees counter-clockwise (0 or 90).
    pub rot: u32,
    /// Body outline, rotated (w, h).
    pub body: [f64; 2],
    /// Courtyard, rotated (w, h).
    pub courtyard: [f64; 2],
    /// The record's components this part implements (op-amp sections).
    pub implements: Vec<String>,
    pub pads: Vec<PlacedPad>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub net: String,
    /// `top` or `bottom`.
    pub layer: String,
    pub width: f64,
    pub points: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Via {
    pub net: String,
    pub x: f64,
    pub y: f64,
    pub d: f64,
    pub drill: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unrouted {
    pub net: String,
    /// `REF.pad` of the pads not joined to the rest of the net.
    pub pads: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Violation {
    /// `short`, `clearance`, `edge` or `unconnected`.
    pub kind: String,
    pub nets: Vec<String>,
    pub layer: Option<String>,
    pub x: f64,
    pub y: f64,
    pub distance_mm: f64,
    pub required_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drc {
    pub ok: bool,
    pub violations: Vec<Violation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Routed connections (pad joins) as a percentage of all needed.
    pub routed_pct: f64,
    pub length_mm: f64,
    pub vias: usize,
    pub nets_total: usize,
    pub nets_routed: usize,
    pub connections_total: usize,
    pub connections_routed: usize,
    /// Routing passes (rip-up and reorder) on the final board.
    pub passes: usize,
    /// Board sizes tried before this one routed (or the last was kept).
    pub boards_tried: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub circuit: String,
    pub content_hash: String,
    pub board: BoardInfo,
    pub rules: Rules,
    pub components: Vec<PlacedComponent>,
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub unrouted: Vec<Unrouted>,
    pub drc: Drc,
    pub stats: Stats,
    pub notes: Vec<String>,
}

/// Board size factors tried in order (board area over summed courtyard
/// area); the first that routes completely is kept.
const AREA_FACTORS: [f64; 5] = [2.6, 3.4, 4.4, 5.8, 7.6];

/// Place and route the record's PCB equivalent. `combined` marks an AMES
/// combined board (the record has an `interwoven` section): see
/// [`packages`].
pub fn build_layout(
    circuit: &str,
    content_hash: &str,
    spice: &SpiceCircuit,
    combined: bool,
    cancel: &AtomicBool,
) -> Result<Layout, String> {
    let rules = Rules::default();
    let (pkgs, mut notes) = packages(spice, combined)?;
    let mut best: Option<(place::Placement, route::RouteResult)> = None;
    let mut tried = 0;
    'sizes: for factor in AREA_FACTORS {
        let Some(full) = place::place(&pkgs, factor, &rules) else {
            continue;
        };
        // Try the placement on a compact board first (less copper, smaller
        // board), then on the full outline.
        let mut variants = Vec::new();
        for margin in [1.5, 3.0] {
            let c = place::compact(&pkgs, &full, margin, rules.grid_mm);
            if (c.w < full.w - 1e-9 || c.h < full.h - 1e-9) && !variants.contains(&c) {
                variants.push(c);
            }
        }
        variants.push(full);
        for placement in variants {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            tried += 1;
            let routed = route::route(&pkgs, &placement, &rules, cancel)?;
            let complete = routed.unrouted.is_empty();
            let better = match &best {
                None => true,
                Some((_, b)) => routed.connections_routed > b.connections_routed,
            };
            if better {
                best = Some((placement, routed));
            }
            if complete {
                break 'sizes;
            }
        }
    }
    let (placement, routed) = best.ok_or("no board size fits the components")?;
    let components = place::placed_components(&pkgs, &placement);
    let mut layout = Layout {
        circuit: circuit.to_string(),
        content_hash: content_hash.to_string(),
        board: BoardInfo {
            w_mm: placement.w,
            h_mm: placement.h,
            layers: 2,
        },
        rules,
        components,
        tracks: routed.tracks,
        vias: routed.vias,
        unrouted: routed.unrouted,
        drc: Drc {
            ok: true,
            violations: Vec::new(),
        },
        stats: Stats {
            routed_pct: 0.0,
            length_mm: 0.0,
            vias: 0,
            nets_total: routed.nets_total,
            nets_routed: routed.nets_routed,
            connections_total: routed.connections_total,
            connections_routed: routed.connections_routed,
            passes: routed.passes,
            boards_tried: tried,
        },
        notes: Vec::new(),
    };
    layout.drc = drc::check(&layout);
    layout.stats.routed_pct = if layout.stats.connections_total == 0 {
        100.0
    } else {
        (1000.0 * layout.stats.connections_routed as f64 / layout.stats.connections_total as f64)
            .round()
            / 10.0
    };
    layout.stats.length_mm = (layout
        .tracks
        .iter()
        .map(|t| {
            t.points
                .windows(2)
                .map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt())
                .sum::<f64>()
        })
        .sum::<f64>()
        * 100.0)
        .round()
        / 100.0;
    layout.stats.vias = layout.vias.len();
    notes.insert(
        0,
        "Placed by net connectivity and autorouted on two layers (top prefers horizontal, \
         bottom vertical) on a 0.25 mm grid: 0.25 mm tracks, 0.2 mm clearance, 0.6/0.3 mm vias. \
         Deterministic: the same record always gives the same board."
            .into(),
    );
    let single = pkgs.iter().any(|p| p.footprint.name == "SOIC-8");
    let quad = pkgs.iter().any(|p| p.footprint.name == "SOIC-14");
    let input = pkgs.iter().any(|p| {
        p.reference == "J1" && p.functions.values().any(|f| f.ends_with("(filter input)"))
    });
    notes.push(if combined && !single {
        "Footprints: 0805 for R and C, SOD-123 for the diodes (pad 1 cathode), SOIC-14 for the \
         quad op-amps (TL074/OPA4171 pinout, V+ pin 4, V- pin 11), a 2xN header for VCC, VEE, \
         GND, the shared input IN and every member's outputs."
            .into()
    } else if !combined && !single && !input {
        "Footprints: 0805 for R and C, SOD-123 for the diodes (pad 1 cathode), SOIC-14 for the \
         quad op-amp (TL074/OPA4171 pinout, V+ pin 4, V- pin 11), 2x3 header for VCC, VEE, GND \
         and the outputs."
            .into()
    } else {
        let mut t =
            String::from("Footprints: 0805 for R and C, SOD-123 for the diodes (pad 1 cathode), ");
        if quad {
            t.push_str(if combined {
                "SOIC-14 for the quad op-amps (TL074/OPA4171 pinout, V+ pin 4, V- pin 11), "
            } else {
                "SOIC-14 for the quad op-amp (TL074/OPA4171 pinout, V+ pin 4, V- pin 11), "
            });
        }
        if single {
            t.push_str(
                "SOIC-8 for the single op-amp (TL071/OPA171 pinout: IN- pin 2, IN+ pin 3, V- pin \
                 4, OUT pin 6, V+ pin 7), ",
            );
        }
        t.push_str(if combined {
            "a 2xN header for VCC, VEE, GND, the shared input IN and every member's outputs."
        } else if input {
            "2x3 header for VCC, VEE, GND, the filter input and the outputs."
        } else {
            "2x3 header for VCC, VEE, GND and the outputs."
        });
        t
    });
    if !layout.unrouted.is_empty() {
        notes.push(format!(
            "{} net(s) not fully routed; the board needs manual completion or a larger outline",
            layout.unrouted.len()
        ));
    }
    layout.notes = notes;
    Ok(layout)
}

#[cfg(test)]
mod tests;
