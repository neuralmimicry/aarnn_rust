// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! KiCad netlist (S-expression, export version "E") for the board's
//! packages, importable by Pcbnew ("Update PCB from schematic" / netlist
//! import) with the standard KiCad footprint libraries.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::footprint::Package;

/// (reference, pin, pin function)
type Node<'a> = (&'a str, &'a str, Option<&'a str>);

fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn lib_part(pkg: &Package) -> (&'static str, &'static str, &'static str) {
    match pkg.kind.to_ascii_lowercase().as_str() {
        "resistor" => ("Device", "R", "Resistor"),
        "capacitor" => ("Device", "C", "Unpolarized capacitor"),
        "diode" => ("Device", "D", "Diode"),
        "op-amp" if pkg.footprint.name == "SOIC-8" => (
            "Amplifier_Operational",
            "TL071",
            "Single operational amplifier",
        ),
        "op-amp" => (
            "Amplifier_Operational",
            "TL074",
            "Quad operational amplifier",
        ),
        _ => (
            "Connector_Generic",
            "Conn_02x03_Odd_Even",
            "Generic connector, double row, 02x03",
        ),
    }
}

/// The netlist text. `date` is an ISO-8601 timestamp.
pub fn netlist(circuit: &str, title: &str, date: &str, pkgs: &[Package]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "(export (version \"E\")");
    let _ = writeln!(s, "  (design");
    let _ = writeln!(s, "    (source {})", q(circuit));
    let _ = writeln!(s, "    (date {})", q(date));
    let _ = writeln!(
        s,
        "    (tool {})",
        q(concat!("aarnn-ames-web ", env!("CARGO_PKG_VERSION")))
    );
    let _ = writeln!(s, "    (sheet (number \"1\") (name \"/\") (tstamps \"/\")");
    let _ = writeln!(
        s,
        "      (title_block (title {}) (company \"NeuralMimicry\")",
        q(title)
    );
    let _ = writeln!(
        s,
        "        (comment (number \"1\") (value \"PCB equivalent of an FPAA circuit record (AMES)\"))))"
    );
    let _ = writeln!(s, "  )");
    let _ = writeln!(s, "  (components");
    let mut sorted: Vec<&Package> = pkgs.iter().collect();
    sorted.sort_by(|a, b| a.reference.cmp(&b.reference));
    for p in &sorted {
        let (lib, part, desc) = lib_part(p);
        let _ = writeln!(
            s,
            "    (comp (ref {}) (value {}) (footprint {})",
            q(&p.reference),
            q(&p.value),
            q(p.footprint.kicad)
        );
        let _ = writeln!(s, "      (description {})", q(&p.part));
        let mut fields = format!("(field (name \"Part\") {})", q(&p.part));
        if !p.implements.is_empty() && p.implements != [p.reference.clone()] {
            let _ = write!(
                fields,
                " (field (name \"Sections\") {})",
                q(&p.implements.join(" "))
            );
        }
        let _ = writeln!(s, "      (fields {fields})");
        let _ = writeln!(
            s,
            "      (libsource (lib {}) (part {}) (description {}))",
            q(lib),
            q(part),
            q(desc)
        );
        let _ = writeln!(s, "      (sheetpath (names \"/\") (tstamps \"/\")))");
    }
    let _ = writeln!(s, "  )");
    // net -> (ref, pin, function)
    let mut nets: BTreeMap<&str, Vec<Node<'_>>> = BTreeMap::new();
    for p in &sorted {
        for (pad, net) in &p.nets {
            nets.entry(net.as_str()).or_default().push((
                p.reference.as_str(),
                pad.as_str(),
                p.functions.get(pad).map(String::as_str),
            ));
        }
    }
    let _ = writeln!(s, "  (nets");
    for (code, (net, nodes)) in nets.iter_mut().enumerate() {
        nodes.sort_by(|a, b| {
            a.0.cmp(b.0).then(
                a.1.parse::<u32>()
                    .unwrap_or(u32::MAX)
                    .cmp(&b.1.parse::<u32>().unwrap_or(u32::MAX)),
            )
        });
        let _ = writeln!(
            s,
            "    (net (code {}) (name {})",
            q(&(code + 1).to_string()),
            q(net)
        );
        for (r, pin, function) in nodes.iter() {
            match function {
                Some(fun) => {
                    let _ = writeln!(
                        s,
                        "      (node (ref {}) (pin {}) (pinfunction {}))",
                        q(r),
                        q(pin),
                        q(fun)
                    );
                }
                None => {
                    let _ = writeln!(s, "      (node (ref {}) (pin {}))", q(r), q(pin));
                }
            }
        }
        let _ = writeln!(s, "    )");
    }
    let _ = writeln!(s, "  )");
    let _ = writeln!(s, ")");
    s
}
