// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Footprints (KiCad standard library geometry, nominal IPC sizes) and the
//! mapping from a record's SPICE components to board packages: 0805 for
//! resistors and capacitors, SOD-123 for diodes, SOIC-14 quad op-amps for
//! op-amp sections (`U1A`..`U1D`), a SOIC-8 for a single op-amp (`U1`, as
//! the low-pass equivalent has), and a 2x3 header for VCC, VEE, GND, the
//! circuit's stimulus input when it has one, and the outputs (a 2xN header,
//! with the shared input `IN`, on combined boards).

use std::collections::BTreeMap;

use aarnn_fpaa_orchestrator::circuit::SpiceCircuit;

/// The board's name for SPICE node 0.
pub const GND: &str = "GND";

#[derive(Debug, Clone, PartialEq)]
pub struct PadDef {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Through-hole (both layers) with this drill, else top-layer SMD.
    pub drill: Option<f64>,
    pub round: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FootprintDef {
    /// Short name shown in the layout (`0805`, `SOD-123`, ...).
    pub name: &'static str,
    /// KiCad library footprint id.
    pub kicad: &'static str,
    pub pads: Vec<PadDef>,
    /// Body outline (silkscreen), full size.
    pub body: (f64, f64),
    /// Courtyard, full size: placement keeps courtyards apart.
    pub courtyard: (f64, f64),
}

fn smd(name: &str, x: f64, y: f64, w: f64, h: f64) -> PadDef {
    PadDef {
        name: name.into(),
        x,
        y,
        w,
        h,
        drill: None,
        round: false,
    }
}

pub fn chip_0805(kicad: &'static str) -> FootprintDef {
    FootprintDef {
        name: "0805",
        kicad,
        pads: vec![
            smd("1", -0.95, 0.0, 1.0, 1.4),
            smd("2", 0.95, 0.0, 1.0, 1.4),
        ],
        body: (2.0, 1.25),
        courtyard: (3.4, 2.0),
    }
}

/// SOD-123: pad 1 is the cathode.
pub fn sod123() -> FootprintDef {
    FootprintDef {
        name: "SOD-123",
        kicad: "Diode_SMD:D_SOD-123",
        pads: vec![
            smd("1", -1.65, 0.0, 0.9, 1.2),
            smd("2", 1.65, 0.0, 0.9, 1.2),
        ],
        body: (2.7, 1.6),
        courtyard: (4.8, 2.2),
    }
}

/// SOIC-14, 3.9 mm body, 1.27 mm pitch; pin 1 top left, counter-clockwise.
pub fn soic14() -> FootprintDef {
    let mut pads = Vec::new();
    for n in 1..=14u32 {
        let (x, y) = if n <= 7 {
            (-2.475, -3.81 + f64::from(n - 1) * 1.27)
        } else {
            (2.475, 3.81 - f64::from(n - 8) * 1.27)
        };
        pads.push(smd(&n.to_string(), x, y, 1.95, 0.6));
    }
    FootprintDef {
        name: "SOIC-14",
        kicad: "Package_SO:SOIC-14_3.9x8.7mm_P1.27mm",
        pads,
        body: (3.9, 8.65),
        courtyard: (7.4, 9.2),
    }
}

/// The largest pin header a board gets (2x20).
pub const MAX_HEADER_ROWS: usize = 20;

/// Short and KiCad names of the 2xN headers, N = 3..=20.
const HEADERS: [(&str, &str); MAX_HEADER_ROWS - 2] = [
    (
        "PinHeader_2x03",
        "Connector_PinHeader_2.54mm:PinHeader_2x03_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x04",
        "Connector_PinHeader_2.54mm:PinHeader_2x04_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x05",
        "Connector_PinHeader_2.54mm:PinHeader_2x05_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x06",
        "Connector_PinHeader_2.54mm:PinHeader_2x06_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x07",
        "Connector_PinHeader_2.54mm:PinHeader_2x07_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x08",
        "Connector_PinHeader_2.54mm:PinHeader_2x08_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x09",
        "Connector_PinHeader_2.54mm:PinHeader_2x09_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x10",
        "Connector_PinHeader_2.54mm:PinHeader_2x10_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x11",
        "Connector_PinHeader_2.54mm:PinHeader_2x11_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x12",
        "Connector_PinHeader_2.54mm:PinHeader_2x12_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x13",
        "Connector_PinHeader_2.54mm:PinHeader_2x13_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x14",
        "Connector_PinHeader_2.54mm:PinHeader_2x14_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x15",
        "Connector_PinHeader_2.54mm:PinHeader_2x15_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x16",
        "Connector_PinHeader_2.54mm:PinHeader_2x16_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x17",
        "Connector_PinHeader_2.54mm:PinHeader_2x17_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x18",
        "Connector_PinHeader_2.54mm:PinHeader_2x18_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x19",
        "Connector_PinHeader_2.54mm:PinHeader_2x19_P2.54mm_Vertical",
    ),
    (
        "PinHeader_2x20",
        "Connector_PinHeader_2.54mm:PinHeader_2x20_P2.54mm_Vertical",
    ),
];

/// SOIC-8, 3.9 mm body, 1.27 mm pitch; pin 1 top left, counter-clockwise.
pub fn soic8() -> FootprintDef {
    let mut pads = Vec::new();
    for n in 1..=8u32 {
        let (x, y) = if n <= 4 {
            (-2.475, -1.905 + f64::from(n - 1) * 1.27)
        } else {
            (2.475, 1.905 - f64::from(n - 5) * 1.27)
        };
        pads.push(smd(&n.to_string(), x, y, 1.95, 0.6));
    }
    FootprintDef {
        name: "SOIC-8",
        kicad: "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
        pads,
        body: (3.9, 4.9),
        courtyard: (7.4, 5.4),
    }
}

/// 2x3 pin header, 2.54 mm pitch, odd pins in the left column.
pub fn header_2x3() -> FootprintDef {
    header_2xn(3)
}

/// 2xN pin header (N clamped to 3..=20), 2.54 mm pitch, odd pins in the
/// left column, centred on the footprint origin.
pub fn header_2xn(rows: usize) -> FootprintDef {
    let rows = rows.clamp(3, MAX_HEADER_ROWS);
    let mut pads = Vec::new();
    let mid = (rows as f64 - 1.0) / 2.0;
    for n in 1..=(2 * rows) as u32 {
        let col = f64::from((n - 1) % 2);
        let row = f64::from((n - 1) / 2);
        pads.push(PadDef {
            name: n.to_string(),
            x: col * 2.54 - 1.27,
            y: (row - mid) * 2.54,
            w: 1.7,
            h: 1.7,
            drill: Some(1.0),
            round: n != 1,
        });
    }
    let (name, kicad) = HEADERS[rows - 3];
    FootprintDef {
        name,
        kicad,
        pads,
        body: (5.08, rows as f64 * 2.54),
        courtyard: (5.6, rows as f64 * 2.54 + 0.58),
    }
}

/// A package to place: one footprint with each pad's net.
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub reference: String,
    pub value: String,
    pub kind: String,
    pub part: String,
    pub footprint: FootprintDef,
    /// pad name -> net (unconnected pads absent)
    pub nets: BTreeMap<String, String>,
    /// pad name -> pin function (for KiCad and the connections table)
    pub functions: BTreeMap<String, String>,
    /// The record's components this package implements (op-amp sections).
    pub implements: Vec<String>,
    pub value_si: Option<f64>,
}

/// Board net name for a SPICE node.
pub fn board_net(node: &str) -> String {
    if node == "0" || node.eq_ignore_ascii_case("gnd") {
        GND.to_string()
    } else {
        node.to_string()
    }
}

/// Quad op-amp pin numbers (OUT, IN-, IN+) per section A..D, standard
/// TL074 / OPA4171 pinout; V+ is pin 4 and V- pin 11.
const QUAD_SECTIONS: [(&str, &str, &str); 4] = [
    ("1", "2", "3"),
    ("7", "6", "5"),
    ("8", "9", "10"),
    ("14", "13", "12"),
];

/// Single op-amp pins (SPICE pin, SOIC-8 pad), the standard TL071 / OPA171
/// pinout. Pads 1 and 5 (offset null on a TL071) and 8 are left open.
const SINGLE_PINS: [(&str, &str); 5] = [
    ("OUT", "6"),
    ("IN-", "2"),
    ("IN+", "3"),
    ("V+", "7"),
    ("V-", "4"),
];

/// The function a stimulus input has on the header.
pub fn input_function(net: &str) -> String {
    format!("{net} (filter input)")
}

/// The nets the netlist drives from an independent source (`V`/`I`
/// lines): the circuit's stimulus inputs, which reach the board through
/// its header. Power and ground are never inputs. Names are matched to the
/// components' nets without regard to case, as SPICE does.
fn stimulus_inputs(netlist: &str, nets: &std::collections::BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in netlist.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if !toks
            .first()
            .is_some_and(|t| t.starts_with(['V', 'v', 'I', 'i']))
        {
            continue;
        }
        for node in toks.iter().skip(1).take(2) {
            let node = board_net(node);
            if [GND, "VCC", "VEE"]
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&node))
            {
                continue;
            }
            if let Some(net) = nets.iter().find(|n| n.eq_ignore_ascii_case(&node))
                && !out.contains(net)
            {
                out.push(net.clone());
            }
        }
    }
    out
}

/// Map the record's components to packages. `combined` is set for an AMES
/// combined board (a record with an `interwoven` section): only then does
/// the header grow past 2x3 to bring out the shared input `IN`, a summed
/// output `SUM` and every member's outputs. Every other record keeps the
/// 2x3 header, with the circuit's stimulus inputs when it has any, whatever
/// its nets are called. Errors name what cannot be
/// placed.
pub fn packages(
    spice: &SpiceCircuit,
    combined: bool,
) -> Result<(Vec<Package>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut notes = Vec::new();
    // op-amp sections grouped by package reference (U1A -> U1, section A).
    let mut quads: BTreeMap<String, BTreeMap<usize, &aarnn_fpaa_orchestrator::circuit::Component>> =
        BTreeMap::new();
    // Single op-amps: a reference without a section letter (U1).
    let mut singles: Vec<&aarnn_fpaa_orchestrator::circuit::Component> = Vec::new();
    for c in &spice.components {
        let kind = c.kind.to_ascii_lowercase();
        let pin = |name: &str| {
            c.pins
                .iter()
                .find(|(p, _)| p.eq_ignore_ascii_case(name))
                .map(|(_, n)| board_net(n))
        };
        if kind.contains("op-amp") {
            let r = c.reference.as_str();
            let (pkg, sec) = r.split_at(r.len().saturating_sub(1));
            let idx = match sec {
                "A" | "a" => 0,
                "B" | "b" => 1,
                "C" | "c" => 2,
                "D" | "d" => 3,
                _ if sec.bytes().all(|b| b.is_ascii_digit()) && !sec.is_empty() => {
                    if singles.iter().any(|s| s.reference == c.reference) {
                        return Err(format!("op-amp {r} appears twice"));
                    }
                    singles.push(c);
                    continue;
                }
                _ => {
                    return Err(format!(
                        "op-amp {r}: reference must end in A-D (a quad section) or a digit (a \
                         single op-amp)"
                    ));
                }
            };
            if pkg.is_empty() {
                return Err(format!("op-amp section {r}: no package reference"));
            }
            if quads
                .entry(pkg.to_string())
                .or_default()
                .insert(idx, c)
                .is_some()
            {
                return Err(format!("op-amp section {r} appears twice"));
            }
            continue;
        }
        let (footprint, names): (FootprintDef, [&str; 2]) = match kind.as_str() {
            "resistor" => (chip_0805("Resistor_SMD:R_0805_2012Metric"), ["1", "2"]),
            "capacitor" => (chip_0805("Capacitor_SMD:C_0805_2012Metric"), ["1", "2"]),
            // SOD-123 pad 1 is the cathode.
            "diode" => (sod123(), ["K", "A"]),
            other => return Err(format!("{}: no footprint for kind '{other}'", c.reference)),
        };
        let mut nets = BTreeMap::new();
        let mut functions = BTreeMap::new();
        for (pad, spice_pin) in ["1", "2"].iter().zip(names) {
            let net = pin(spice_pin)
                .ok_or_else(|| format!("{}: pin {spice_pin} missing", c.reference))?;
            nets.insert(pad.to_string(), net);
            functions.insert(pad.to_string(), spice_pin.to_string());
        }
        if c.pins.len() != 2 {
            return Err(format!(
                "{}: expected 2 pins, has {}",
                c.reference,
                c.pins.len()
            ));
        }
        out.push(Package {
            reference: c.reference.clone(),
            value: c.value.clone(),
            kind: c.kind.clone(),
            part: c.part.clone(),
            footprint,
            nets,
            functions,
            implements: vec![c.reference.clone()],
            value_si: c.value_si,
        });
    }
    let mut outputs: Vec<String> = Vec::new();
    for (pkg, sections) in &quads {
        let mut nets = BTreeMap::new();
        let mut functions = BTreeMap::new();
        let mut implements = Vec::new();
        let mut supply: Option<(String, String)> = None;
        let mut part = String::new();
        for (idx, (out_pin, inn_pin, inp_pin)) in QUAD_SECTIONS.iter().enumerate() {
            let letter = ["A", "B", "C", "D"][idx];
            match sections.get(&idx) {
                Some(c) => {
                    let get = |name: &str| {
                        c.pins
                            .iter()
                            .find(|(p, _)| p.eq_ignore_ascii_case(name))
                            .map(|(_, n)| board_net(n))
                            .ok_or_else(|| format!("{}: pin {name} missing", c.reference))
                    };
                    let out_net = get("OUT")?;
                    nets.insert(out_pin.to_string(), out_net.clone());
                    nets.insert(inn_pin.to_string(), get("IN-")?);
                    nets.insert(inp_pin.to_string(), get("IN+")?);
                    let s = (get("V+")?, get("V-")?);
                    match &supply {
                        None => supply = Some(s),
                        Some(prev) if *prev != s => {
                            return Err(format!(
                                "{}: supplies differ between sections of {pkg}",
                                c.reference
                            ));
                        }
                        _ => {}
                    }
                    implements.push(c.reference.clone());
                    if part.is_empty() {
                        part = c.part.clone();
                    }
                    outputs.push(out_net);
                }
                None => {
                    // Unused section: follower with IN+ grounded, the usual
                    // way to keep a spare op-amp quiet.
                    let fb = format!("{pkg}{letter}_UNUSED");
                    nets.insert(out_pin.to_string(), fb.clone());
                    nets.insert(inn_pin.to_string(), fb);
                    nets.insert(inp_pin.to_string(), GND.to_string());
                    notes.push(format!(
                        "{pkg} section {letter} is unused: wired as a grounded follower"
                    ));
                }
            }
            functions.insert(out_pin.to_string(), format!("OUT{letter}"));
            functions.insert(inn_pin.to_string(), format!("-IN{letter}"));
            functions.insert(inp_pin.to_string(), format!("+IN{letter}"));
        }
        let (vp, vn) = supply.ok_or_else(|| format!("{pkg}: no sections"))?;
        nets.insert("4".into(), vp);
        nets.insert("11".into(), vn);
        functions.insert("4".into(), "V+".into());
        functions.insert("11".into(), "V-".into());
        out.push(Package {
            reference: pkg.clone(),
            value: "quad op-amp".into(),
            kind: "op-amp".into(),
            part,
            footprint: soic14(),
            nets,
            functions,
            implements,
            value_si: None,
        });
    }
    for c in &singles {
        if quads.contains_key(&c.reference) {
            return Err(format!(
                "{}: names both a single op-amp and a quad package",
                c.reference
            ));
        }
        let mut nets = BTreeMap::new();
        let mut functions = BTreeMap::new();
        for (spice_pin, pad) in SINGLE_PINS {
            let net = c
                .pins
                .iter()
                .find(|(p, _)| p.eq_ignore_ascii_case(spice_pin))
                .map(|(_, n)| board_net(n))
                .ok_or_else(|| format!("{}: pin {spice_pin} missing", c.reference))?;
            if spice_pin == "OUT" {
                outputs.push(net.clone());
            }
            nets.insert(pad.to_string(), net);
            functions.insert(pad.to_string(), spice_pin.to_string());
        }
        for pad in ["1", "5", "8"] {
            functions.insert(pad.to_string(), "NC".to_string());
        }
        out.push(Package {
            reference: c.reference.clone(),
            value: "single op-amp".into(),
            kind: "op-amp".into(),
            part: c.part.clone(),
            footprint: soic8(),
            nets,
            functions,
            implements: vec![c.reference.clone()],
            value_si: None,
        });
    }
    // Header: VCC, VEE, GND, the stimulus input of a driven circuit (the
    // low-pass equivalent's IN) and up to three outputs on a 2x3 header. A
    // combined board (AMES interweaving, flagged by the caller from the
    // record, never guessed from net names) instead brings out its shared
    // stimulus input `IN`, a summed output `SUM` when it has one, and every
    // member's outputs, on a 2xN header.
    let all_nets: std::collections::BTreeSet<String> =
        out.iter().flat_map(|p| p.nets.values().cloned()).collect();
    let mut header_nets: Vec<(String, String)> = Vec::new();
    for (net, function) in [("VCC", "VCC"), ("VEE", "VEE"), (GND, "GND")] {
        if all_nets.contains(net) {
            header_nets.push((net.to_string(), function.to_string()));
        }
    }
    outputs.sort();
    outputs.dedup();
    if combined {
        let extras: Vec<&str> = ["IN", "SUM"]
            .into_iter()
            .filter(|n| all_nets.contains(*n) && !outputs.iter().any(|o| o == n))
            .collect();
        let max_outputs = 2 * MAX_HEADER_ROWS - header_nets.len() - extras.len();
        for n in &extras {
            let function = if *n == "IN" {
                "IN (shared stimulus)"
            } else {
                "SUM"
            };
            header_nets.push((n.to_string(), function.to_string()));
        }
        if outputs.len() > max_outputs {
            notes.push(format!(
                "only {max_outputs} of {} op-amp outputs fit the header",
                outputs.len()
            ));
        }
        for o in outputs.iter().take(max_outputs) {
            header_nets.push((o.clone(), format!("OUT {o}")));
        }
    } else {
        let inputs: Vec<String> = stimulus_inputs(&spice.netlist, &all_nets)
            .into_iter()
            .filter(|n| !outputs.contains(n))
            .collect();
        let room = 6usize.saturating_sub(header_nets.len());
        if inputs.len() > room {
            notes.push(format!(
                "only {room} of {} stimulus inputs fit the 2x3 header",
                inputs.len()
            ));
        }
        for n in inputs.iter().take(room) {
            header_nets.push((n.clone(), input_function(n)));
        }
        let max_outputs = if inputs.is_empty() {
            3
        } else {
            6usize.saturating_sub(header_nets.len()).min(3)
        };
        if outputs.len() > max_outputs {
            notes.push(if inputs.is_empty() {
                format!(
                    "only three of {} op-amp outputs fit the 2x3 header",
                    outputs.len()
                )
            } else {
                format!(
                    "only {max_outputs} of {} op-amp outputs fit the 2x3 header beside the input",
                    outputs.len()
                )
            });
        }
        for o in outputs.iter().take(max_outputs) {
            header_nets.push((o.clone(), format!("OUT {o}")));
        }
    }
    if !header_nets.is_empty() {
        let mut nets = BTreeMap::new();
        let mut functions = BTreeMap::new();
        for (i, (net, function)) in header_nets.iter().enumerate() {
            nets.insert((i + 1).to_string(), net.clone());
            functions.insert((i + 1).to_string(), function.clone());
        }
        let (footprint, value, part) = if combined {
            let rows = header_nets.len().div_ceil(2).max(3);
            (
                header_2xn(rows),
                format!("2x{rows} header"),
                format!("2x{rows} pin header, 2.54 mm"),
            )
        } else {
            (
                header_2x3(),
                "2x3 header".to_string(),
                "2x3 pin header, 2.54 mm".to_string(),
            )
        };
        out.push(Package {
            reference: "J1".into(),
            value,
            kind: "connector".into(),
            part,
            footprint,
            nets,
            functions,
            implements: Vec::new(),
            value_si: None,
        });
    }
    if out.is_empty() {
        return Err("no components".into());
    }
    Ok((out, notes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soic8_pinout_is_counter_clockwise() {
        let f = soic8();
        assert_eq!(f.pads.len(), 8);
        let at = |n: &str| {
            let p = f.pads.iter().find(|p| p.name == n).unwrap();
            (p.x, p.y)
        };
        assert!(at("1").0 < 0.0 && at("1").1 < 0.0);
        assert!(at("4").0 < 0.0 && at("4").1 > 0.0);
        assert!(at("5").0 > 0.0 && at("5").1 > 0.0);
        assert!(at("8").0 > 0.0 && at("8").1 < 0.0);
        assert!((at("2").1 - at("1").1 - 1.27).abs() < 1e-9);
    }

    #[test]
    fn stimulus_inputs_are_the_source_driven_nets() {
        let nets: std::collections::BTreeSet<String> =
            ["IN", "N", "OUT", "VCC", GND].map(String::from).into();
        let netlist = "* t\nVIN in 0 AC 1\nVCC VCC 0 5\nRIN IN N 1e3\n.save v(OUT)\n";
        assert_eq!(stimulus_inputs(netlist, &nets), vec!["IN".to_string()]);
        assert!(stimulus_inputs("R1 A 0 1k\n", &nets).is_empty());
    }

    #[test]
    fn soic_pinout_is_counter_clockwise() {
        let f = soic14();
        assert_eq!(f.pads[0].name, "1");
        assert!(f.pads[0].x < 0.0 && f.pads[0].y < 0.0);
        let p8 = f.pads.iter().find(|p| p.name == "8").unwrap();
        assert!(p8.x > 0.0 && p8.y > 0.0);
        let p14 = f.pads.iter().find(|p| p.name == "14").unwrap();
        assert!(p14.x > 0.0 && p14.y < 0.0);
    }
}
