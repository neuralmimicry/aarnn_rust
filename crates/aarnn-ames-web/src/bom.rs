// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Bill of materials for a record's PCB, with an indicative cost from a
//! small, clearly labelled price table (an estimate, never a quote).

use std::collections::BTreeMap;

use aarnn_fpaa_orchestrator::circuit::SpiceCircuit;
use serde::Serialize;

use crate::pcb::{Package, packages};

pub const PRICE_BASIS: &str = "Indicative GBP unit prices: single-quantity UK distributor list \
     prices as estimated in December 2026, excluding VAT, shipping and assembly. An estimate for \
     ranking PCB candidates, not a quote.";

/// (item, unit GBP, what it covers)
pub const PRICE_TABLE: [(&str, f64, &str); 9] = [
    ("resistor_0805", 0.05, "0805 thick/thin-film resistor, 1 %"),
    ("capacitor_c0g_small", 0.10, "0805 C0G/NP0 up to 10 nF"),
    (
        "capacitor_c0g_medium",
        0.35,
        "0805 C0G/NP0 above 10 nF up to 100 nF",
    ),
    (
        "capacitor_c0g_large",
        1.20,
        "C0G/NP0 above 100 nF (usually 1206/1210 in practice)",
    ),
    ("capacitor_x7r", 0.05, "0805 X7R decoupling"),
    ("diode_sod123", 0.08, "1N4148W in SOD-123"),
    (
        "opamp_quad_soic14",
        0.55,
        "quad op-amp in SOIC-14, TL074 class",
    ),
    ("header_2x3", 0.25, "2x3 pin header, 2.54 mm"),
    (
        "pcb_two_layer",
        1.00,
        "bare two-layer board, small prototype batch (per board)",
    ),
];

/// A single op-amp in SOIC-8 (the low-pass equivalent's). Listed in a BOM's
/// price table only when the board has one, so other BOMs are unchanged.
pub const SINGLE_OPAMP_PRICE: (&str, f64, &str) = (
    "opamp_single_soic8",
    0.40,
    "single op-amp in SOIC-8, TL071/OPA171 class",
);

/// The 2xN header of an AMES combined board, priced per pin. Listed in a
/// BOM's price table only for combined boards, so every other BOM stays as
/// it was.
pub const HEADER_2XN_PRICE: (&str, f64, &str) = (
    "header_2xn",
    0.05,
    "2xN pin header, 2.54 mm, per pin (combined boards)",
);

fn price(item: &str) -> f64 {
    PRICE_TABLE
        .iter()
        .chain(std::iter::once(&SINGLE_OPAMP_PRICE))
        .chain(std::iter::once(&HEADER_2XN_PRICE))
        .find(|(k, _, _)| *k == item)
        .map(|(_, p, _)| *p)
        .unwrap_or(0.0)
}

fn price_item(pkg: &Package) -> &'static str {
    let part = pkg.part.to_ascii_lowercase();
    match pkg.kind.to_ascii_lowercase().as_str() {
        "resistor" => "resistor_0805",
        "capacitor" if part.contains("x7r") => "capacitor_x7r",
        "capacitor" => match pkg.value_si {
            Some(v) if v <= 10e-9 * 1.0001 => "capacitor_c0g_small",
            Some(v) if v <= 100e-9 * 1.0001 => "capacitor_c0g_medium",
            _ => "capacitor_c0g_large",
        },
        "diode" => "diode_sod123",
        "op-amp" if pkg.footprint.name == "SOIC-8" => "opamp_single_soic8",
        "op-amp" => "opamp_quad_soic14",
        _ if pkg.footprint.name.starts_with("PinHeader_2x")
            && pkg.footprint.name != "PinHeader_2x03" =>
        {
            "header_2xn"
        }
        _ => "header_2x3",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BomLine {
    /// References on this line, comma separated (`R3, R6`).
    pub reference: String,
    pub references: Vec<String>,
    pub value: String,
    pub part: String,
    pub footprint: String,
    pub kicad_footprint: String,
    pub qty: usize,
    pub price_item: String,
    pub unit_gbp: f64,
    pub line_gbp: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PriceRow {
    pub item: &'static str,
    pub unit_gbp: f64,
    pub covers: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bom {
    pub circuit: String,
    pub currency: &'static str,
    pub lines: Vec<BomLine>,
    pub parts_gbp: f64,
    pub board_gbp: f64,
    pub total_gbp: f64,
    pub price_basis: &'static str,
    pub price_table: Vec<PriceRow>,
    pub notes: Vec<String>,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The BOM of a record's board. `combined` marks an AMES combined board
/// (the record has an `interwoven` section), as for [`packages`].
pub fn bom(circuit: &str, spice: &SpiceCircuit, combined: bool) -> Result<Bom, String> {
    let (pkgs, _) = packages(spice, combined)?;
    let mut groups: BTreeMap<(String, String, String), Vec<&Package>> = BTreeMap::new();
    for p in &pkgs {
        groups
            .entry((
                p.value.clone(),
                p.part.clone(),
                p.footprint.name.to_string(),
            ))
            .or_default()
            .push(p);
    }
    let mut lines: Vec<BomLine> = groups
        .into_values()
        .map(|ps| {
            let mut refs: Vec<String> = ps.iter().map(|p| p.reference.clone()).collect();
            refs.sort();
            let item = price_item(ps[0]);
            let unit = if item == "header_2xn" {
                round2(price(item) * ps[0].footprint.pads.len() as f64)
            } else {
                price(item)
            };
            BomLine {
                reference: refs.join(", "),
                references: refs,
                value: ps[0].value.clone(),
                part: ps[0].part.clone(),
                footprint: ps[0].footprint.name.into(),
                kicad_footprint: ps[0].footprint.kicad.into(),
                qty: ps.len(),
                price_item: item.into(),
                unit_gbp: unit,
                line_gbp: round2(unit * ps.len() as f64),
            }
        })
        .collect();
    lines.sort_by(|a, b| a.reference.cmp(&b.reference));
    let parts: f64 = lines.iter().map(|l| l.line_gbp).sum();
    let board = price("pcb_two_layer");
    let singles: Vec<&str> = pkgs
        .iter()
        .filter(|p| p.kind == "op-amp" && p.footprint.name == "SOIC-8")
        .map(|p| p.reference.as_str())
        .collect();
    let quads = pkgs
        .iter()
        .any(|p| p.kind == "op-amp" && p.footprint.name != "SOIC-8");
    let inputs: Vec<&str> = pkgs
        .iter()
        .filter(|p| p.reference == "J1")
        .flat_map(|p| {
            p.functions
                .iter()
                .filter(|(_, f)| f.ends_with("(filter input)"))
                .filter_map(|(pad, _)| p.nets.get(pad).map(String::as_str))
        })
        .collect();
    let mut notes = Vec::new();
    if combined {
        let quad_count = pkgs
            .iter()
            .filter(|p| p.kind == "op-amp" && p.footprint.name != "SOIC-8")
            .count();
        notes.push(format!(
            "{quad_count} quad op-amp(s) implement the members' op-amp sections, packed back to \
             back across members; spare sections are wired as grounded followers."
        ));
    } else if quads || singles.is_empty() {
        notes.push(
            "U1 is one quad op-amp implementing the record's op-amp sections; the spare section is \
             wired as a grounded follower."
                .to_string(),
        );
    }
    if !singles.is_empty() {
        notes.push(format!(
            "{} {} a single op-amp in SOIC-8 (TL071/OPA171 pinout: IN- pin 2, IN+ pin 3, V- pin 4, \
             OUT pin 6, V+ pin 7; pins 1, 5 and 8 left open).",
            singles.join(", "),
            if singles.len() == 1 { "is" } else { "are each" }
        ));
    }
    notes.push(if combined {
        "J1 carries VCC, VEE, GND, the shared stimulus input IN and every member's outputs.".into()
    } else if inputs.is_empty() {
        "J1 carries VCC, VEE, GND and the outputs.".into()
    } else {
        format!(
            "J1 carries VCC, VEE, GND, the filter input {} and the outputs.",
            inputs.join(", ")
        )
    });
    let decoupled = pkgs.iter().any(|p| {
        p.kind.eq_ignore_ascii_case("capacitor")
            && p.nets.values().any(|n| n == "VCC" || n == "VEE")
            && p.nets.values().any(|n| n == crate::pcb::GND)
    });
    if !combined && pkgs.iter().any(|p| p.kind == "op-amp") && !decoupled {
        notes.push(
            "The record lists no supply decoupling: fit 100 nF X7R from VCC and from VEE to GND \
             at the op-amp, as its part notes say (not in this BOM)."
                .into(),
        );
    }
    if lines.iter().any(|l| l.price_item == "capacitor_c0g_large") {
        notes.push(
            "C0G capacitors above 100 nF are large and costly; the contract's 0805 footprint is \
             kept, but a 1206/1210 part (or a film capacitor) may be needed."
                .into(),
        );
    }
    Ok(Bom {
        circuit: circuit.to_string(),
        currency: "GBP",
        lines,
        parts_gbp: round2(parts),
        board_gbp: board,
        total_gbp: round2(parts + board),
        price_basis: PRICE_BASIS,
        price_table: PRICE_TABLE
            .iter()
            .chain((!singles.is_empty()).then_some(&SINGLE_OPAMP_PRICE))
            .chain(combined.then_some(&HEADER_2XN_PRICE))
            .map(|(item, unit_gbp, covers)| PriceRow {
                item,
                unit_gbp: *unit_gbp,
                covers,
            })
            .collect(),
        notes,
    })
}
