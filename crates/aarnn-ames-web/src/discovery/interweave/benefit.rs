// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Is one combined board worth it? Parts (the BOM's quantities), board
//! area (the autorouted layout's outline), cost (the BOM's total, one PCB
//! each) and estimated supply power (op-amp quiescent current: every
//! section of every package draws it, spares included) of the combined
//! board against the members' separate boards, each laid out and priced
//! by the same code the hub serves for any record.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aarnn_fpaa_orchestrator::circuit::SpiceCircuit;
use serde::{Deserialize, Serialize};

use crate::pcb::Layout;

/// Quiescent current per op-amp section (TL074, typical) and the supply
/// span (+/-5 V) the records' notes give.
pub const OPAMP_IQ_A: f64 = 1.4e-3;
pub const SUPPLY_SPAN_V: f64 = 10.0;
pub const SECTIONS_PER_PACKAGE: usize = 4;

/// One board, as built from a netlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardStats {
    /// A member id, or `combined`.
    pub board: String,
    /// Placed parts (BOM quantities, header and op-amp packages included).
    pub parts: usize,
    pub bom_lines: usize,
    pub op_amp_packages: usize,
    pub w_mm: f64,
    pub h_mm: f64,
    pub area_mm2: f64,
    pub routed_pct: f64,
    /// The design-rule check (clearance, shorts, board edge, broken copper)
    /// passes on what was routed. It does not count unrouted nets: those
    /// are `unrouted_nets`.
    pub drc_ok: bool,
    /// Nets the router left (partly) unconnected.
    #[serde(default)]
    pub unrouted_nets: usize,
    pub vias: usize,
    pub track_mm: f64,
    pub cost_gbp: f64,
    /// Estimated supply power: packages x 4 sections x quiescent current x
    /// supply span.
    pub power_mw: f64,
}

impl BoardStats {
    /// Fully routed and DRC clean: a board that could be made as laid out.
    pub fn routes_cleanly(&self) -> bool {
        self.drc_ok && self.unrouted_nets == 0
    }

    /// Routing and DRC state in words, both parts stated.
    pub fn routing_state(&self) -> String {
        format!(
            "{} % of connections routed, {} net(s) unrouted, DRC {}",
            self.routed_pct,
            self.unrouted_nets,
            if self.drc_ok { "clean" } else { "failing" }
        )
    }
}

/// Why a board could not be laid out or priced.
#[derive(Debug, Clone, PartialEq)]
pub enum BoardError {
    /// The layout ran out of time, or the hub is shutting down: nothing is
    /// wrong with the board, so the evaluation is retried.
    Interrupted(String),
    /// The board cannot be made from this netlist (an unplaceable part, no
    /// outline that fits).
    Failed(String),
}

impl BoardError {
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Interrupted(_))
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Interrupted(m) | Self::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for BoardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub boards: usize,
    pub parts: usize,
    pub op_amp_packages: usize,
    pub area_mm2: f64,
    pub cost_gbp: f64,
    pub power_mw: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Benefit {
    pub separate: Vec<BoardStats>,
    pub separate_total: Totals,
    pub combined: BoardStats,
    /// Saved by the combined board, as a percentage of the separate total
    /// (negative: it costs more).
    pub parts_saved_pct: f64,
    pub area_saved_pct: f64,
    pub cost_saved_pct: f64,
    pub power_saved_pct: f64,
    /// Parts or area must be saved by at least this much.
    pub threshold_pct: f64,
    pub beneficial: bool,
    pub basis: Vec<String>,
    pub reasons: Vec<String>,
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn pct_saved(separate: f64, combined: f64) -> f64 {
    if separate > 0.0 {
        r2(100.0 * (separate - combined) / separate)
    } else {
        0.0
    }
}

/// Place and route with a wall-clock limit (the router polls the flag).
/// Running out of time or being cancelled is [`BoardError::Interrupted`];
/// anything else the layout reports is [`BoardError::Failed`].
pub fn layout_within(
    name: &str,
    spice: &SpiceCircuit,
    combined: bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Layout, BoardError> {
    let stop = AtomicBool::new(cancel.load(Ordering::Relaxed) || timeout.is_zero());
    let done = AtomicBool::new(false);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let started = Instant::now();
            while !done.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) || started.elapsed() >= timeout {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let r = crate::pcb::build_layout(name, "", spice, combined, &stop);
        done.store(true, Ordering::Relaxed);
        r.map_err(|e| {
            if cancel.load(Ordering::Relaxed) {
                BoardError::Interrupted("cancelled (shutting down)".to_string())
            } else if stop.load(Ordering::Relaxed) {
                BoardError::Interrupted(format!("the layout did not finish within {timeout:?}"))
            } else {
                BoardError::Failed(e)
            }
        })
    })
}

/// Lay out and price one board. `combined` is set for the combined board
/// (its header brings out `IN`), clear for a member's own board.
pub fn board_stats(
    name: &str,
    spice: &SpiceCircuit,
    combined: bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<BoardStats, BoardError> {
    let bom = crate::bom::bom(name, spice, combined).map_err(BoardError::Failed)?;
    let layout = layout_within(name, spice, combined, timeout, cancel)?;
    let packages = layout
        .components
        .iter()
        .filter(|c| c.footprint.starts_with("SOIC"))
        .count();
    Ok(BoardStats {
        board: name.to_string(),
        parts: bom.lines.iter().map(|l| l.qty).sum(),
        bom_lines: bom.lines.len(),
        op_amp_packages: packages,
        w_mm: layout.board.w_mm,
        h_mm: layout.board.h_mm,
        area_mm2: r2(layout.board.w_mm * layout.board.h_mm),
        routed_pct: layout.stats.routed_pct,
        drc_ok: layout.drc.ok,
        unrouted_nets: layout.unrouted.len(),
        vias: layout.stats.vias,
        track_mm: layout.stats.length_mm,
        cost_gbp: bom.total_gbp,
        power_mw: r2(power_mw(packages)),
    })
}

pub fn power_mw(packages: usize) -> f64 {
    1e3 * packages as f64 * SECTIONS_PER_PACKAGE as f64 * OPAMP_IQ_A * SUPPLY_SPAN_V
}

/// The comparison and the acceptance rule: the combined board must route
/// cleanly, save at least `threshold_pct` of the parts or of the board
/// area, and cost no more and draw no more power than the separate boards.
pub fn assess(separate: Vec<BoardStats>, combined: BoardStats, threshold_pct: f64) -> Benefit {
    let total = Totals {
        boards: separate.len(),
        parts: separate.iter().map(|b| b.parts).sum(),
        op_amp_packages: separate.iter().map(|b| b.op_amp_packages).sum(),
        area_mm2: r2(separate.iter().map(|b| b.area_mm2).sum()),
        cost_gbp: r2(separate.iter().map(|b| b.cost_gbp).sum()),
        power_mw: r2(separate.iter().map(|b| b.power_mw).sum()),
    };
    let parts = pct_saved(total.parts as f64, combined.parts as f64);
    let area = pct_saved(total.area_mm2, combined.area_mm2);
    let cost = pct_saved(total.cost_gbp, combined.cost_gbp);
    let power = pct_saved(total.power_mw, combined.power_mw);
    let mut reasons = Vec::new();
    if !combined.routes_cleanly() {
        reasons.push(format!(
            "the combined board does not route cleanly: {}",
            combined.routing_state()
        ));
    }
    for b in separate.iter().filter(|b| !b.routes_cleanly()) {
        reasons.push(format!(
            "note: member {}'s own board does not route cleanly ({}): its area is the outline \
             the router reached",
            b.board,
            b.routing_state()
        ));
    }
    let best = parts.max(area);
    if best < threshold_pct {
        reasons.push(format!(
            "saves {area:.1} % of the board area and {parts:.1} % of the parts: below the \
             {threshold_pct:.0} % threshold"
        ));
    }
    if cost < 0.0 {
        reasons.push(format!(
            "costs {:.1} % more (GBP {:.2} against {:.2})",
            -cost, combined.cost_gbp, total.cost_gbp
        ));
    }
    if power < 0.0 {
        reasons.push(format!(
            "draws {:.1} % more supply power ({:.0} mW against {:.0} mW)",
            -power, combined.power_mw, total.power_mw
        ));
    }
    let beneficial =
        combined.routes_cleanly() && best >= threshold_pct && cost >= 0.0 && power >= 0.0;
    if beneficial {
        reasons.insert(
            0,
            format!(
                "one board instead of {}: saves {area:.1} % of the board area, {parts:.1} % of \
                 the parts, {cost:.1} % of the cost and {power:.1} % of the supply power",
                total.boards
            ),
        );
    }
    Benefit {
        separate,
        separate_total: total,
        combined,
        parts_saved_pct: parts,
        area_saved_pct: area,
        cost_saved_pct: cost,
        power_saved_pct: power,
        threshold_pct,
        beneficial,
        basis: vec![
            "parts: BOM quantities of each board (op-amp packages, header and passives)".into(),
            "area: the autorouted two-layer outline of each board (the hub's own place and \
             route; the same record always gives the same board)"
                .into(),
            "cost: each board's BOM total, one two-layer PCB each".into(),
            format!(
                "power: op-amp quiescent current only, {:.1} mA per section x {} sections per \
                 package (spares draw it too) at {:.0} V; signal currents are microwatts",
                OPAMP_IQ_A * 1e3,
                SECTIONS_PER_PACKAGE,
                SUPPLY_SPAN_V
            ),
        ],
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(name: &str, parts: usize, pk: usize, area: f64, cost: f64) -> BoardStats {
        BoardStats {
            board: name.into(),
            parts,
            bom_lines: 8,
            op_amp_packages: pk,
            w_mm: area.sqrt(),
            h_mm: area.sqrt(),
            area_mm2: area,
            routed_pct: 100.0,
            drc_ok: true,
            unrouted_nets: 0,
            vias: 0,
            track_mm: 0.0,
            cost_gbp: cost,
            power_mw: power_mw(pk),
        }
    }

    #[test]
    fn a_smaller_cheaper_board_is_beneficial() {
        let b = assess(
            vec![board("a", 14, 1, 600.0, 3.0), board("b", 14, 1, 600.0, 3.0)],
            board("combined", 30, 2, 950.0, 4.6),
            15.0,
        );
        assert!(b.beneficial, "{:?}", b.reasons);
        assert!((b.area_saved_pct - 20.83).abs() < 0.01);
        assert!(b.parts_saved_pct < 0.0, "two more parts for two members");
        assert_eq!(b.power_saved_pct, 0.0);
        assert!(b.cost_saved_pct > 0.0);
    }

    #[test]
    fn too_small_a_saving_is_not_beneficial() {
        let b = assess(
            vec![board("a", 14, 1, 600.0, 3.0), board("b", 14, 1, 600.0, 3.0)],
            board("combined", 30, 2, 1100.0, 4.6),
            15.0,
        );
        assert!(!b.beneficial);
        assert!(
            b.reasons
                .iter()
                .any(|r| r.contains("below the 15 % threshold"))
        );
    }

    #[test]
    fn costing_more_is_not_beneficial_even_when_smaller() {
        let b = assess(
            vec![board("a", 14, 1, 600.0, 3.0), board("b", 14, 1, 600.0, 3.0)],
            board("combined", 30, 2, 700.0, 6.5),
            15.0,
        );
        assert!(!b.beneficial);
        assert!(b.reasons.iter().any(|r| r.contains("more")));
    }

    #[test]
    fn four_members_save_a_package_and_its_power() {
        let sep: Vec<_> = (0..4)
            .map(|i| board(&format!("m{i}"), 14, 1, 600.0, 3.0))
            .collect();
        let b = assess(sep, board("combined", 55, 3, 1700.0, 8.0), 15.0);
        assert!(b.beneficial);
        assert!((b.power_saved_pct - 25.0).abs() < 1e-9);
    }

    #[test]
    fn a_board_that_does_not_route_is_never_beneficial() {
        let mut c = board("combined", 20, 1, 100.0, 1.0);
        c.drc_ok = false;
        c.routed_pct = 92.0;
        let b = assess(vec![board("a", 14, 1, 600.0, 3.0)], c, 15.0);
        assert!(!b.beneficial);
    }

    #[test]
    fn unrouted_nets_and_drc_are_reported_separately() {
        // Incomplete routing with a clean DRC on what was routed.
        let mut c = board("combined", 20, 1, 100.0, 1.0);
        c.unrouted_nets = 2;
        c.routed_pct = 92.0;
        assert!(c.drc_ok && !c.routes_cleanly());
        let b = assess(vec![board("a", 14, 1, 600.0, 3.0)], c, 15.0);
        assert!(!b.beneficial);
        let why = b.reasons.join(" | ");
        assert!(
            why.contains("92 % of connections routed, 2 net(s) unrouted, DRC clean"),
            "{why}"
        );
        // Fully routed but a DRC violation.
        let mut c = board("combined", 20, 1, 100.0, 1.0);
        c.drc_ok = false;
        let b = assess(vec![board("a", 14, 1, 600.0, 3.0)], c, 15.0);
        let why = b.reasons.join(" | ");
        assert!(
            why.contains("100 % of connections routed, 0 net(s) unrouted, DRC failing"),
            "{why}"
        );
        // A member's own board is described the same way.
        let mut a = board("a", 14, 1, 600.0, 3.0);
        a.unrouted_nets = 1;
        a.routed_pct = 97.5;
        let b = assess(vec![a], board("combined", 20, 1, 100.0, 1.0), 15.0);
        assert!(b.beneficial, "{:?}", b.reasons);
        assert!(
            b.reasons.iter().any(|r| r.contains("member a's own board")
                && r.contains("1 net(s) unrouted, DRC clean"))
        );
    }

    #[test]
    fn old_board_stats_without_the_unrouted_count_still_load() {
        let mut v = serde_json::to_value(board("a", 14, 1, 600.0, 3.0)).unwrap();
        v.as_object_mut().unwrap().remove("unrouted_nets");
        let b: BoardStats = serde_json::from_value(v).unwrap();
        assert_eq!(b.unrouted_nets, 0);
        assert!(b.routes_cleanly());
    }

    #[test]
    fn an_unplaceable_part_fails_and_an_interrupted_layout_is_retryable() {
        use aarnn_fpaa_orchestrator::circuit::Component;
        let part = |reference: &str, kind: &str, a: &str, b: &str| Component {
            reference: reference.into(),
            kind: kind.into(),
            value: "1k".into(),
            value_si: Some(1e3),
            pins: vec![("1".into(), a.into()), ("2".into(), b.into())],
            part: String::new(),
        };
        let mut spice = SpiceCircuit {
            title: "t".into(),
            netlist: String::new(),
            components: vec![part("L1", "inductor", "A", "0")],
            nets: Default::default(),
            ideal_hz: 1.0,
            predicted_hz: 1.0,
            notes: Vec::new(),
        };
        let never = AtomicBool::new(false);
        let e = board_stats("x", &spice, false, Duration::from_secs(5), &never).unwrap_err();
        assert!(!e.retryable(), "{e}");
        // A placeable board, interrupted: shutting down, or out of time.
        spice.components = vec![part("R1", "resistor", "A", "0")];
        let stopping = AtomicBool::new(true);
        let e = board_stats("x", &spice, false, Duration::from_secs(5), &stopping).unwrap_err();
        assert!(e.retryable() && e.message().contains("cancelled"), "{e}");
        let e = board_stats("x", &spice, false, Duration::ZERO, &never).unwrap_err();
        assert!(
            e.retryable() && e.message().contains("did not finish"),
            "{e}"
        );
    }
}
