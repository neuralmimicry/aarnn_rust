// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The combined board: one shared stimulus input `IN`, each member behind
//! its selector, member cores kept exactly as logged (every element, value
//! and node, renamed `M<k>_*`), and what is identical shared: the op-amp
//! sections are packed into quad packages across members, decoupling is one
//! 100 nF pair per package, and one header carries power, `IN` and every
//! member's outputs. The netlist keeps the store's conventions (ideal
//! op-amps as `E<section>` lines, element lines and `.model`/`.ic` only), so
//! it passes the same sanitiser and the PCB, BOM and waveform paths take it
//! as they take any record.

use std::collections::BTreeMap;

use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, Component, SpiceCircuit, eng};
use serde::{Deserialize, Serialize};

use super::physics::{Coupling, OscTopology, parse_netlist};

/// The shared stimulus input.
pub const SHARED_INPUT: &str = "IN";
/// Holds `IN` at 0 V when nothing drives it (every member then free-runs).
pub const TERMINATION_OHMS: f64 = 10e3;
const SUM_OHMS: f64 = 10e3;
const SECTIONS: [&str; 4] = ["A", "B", "C", "D"];

/// One member going onto the board.
pub struct MemberInput<'a> {
    pub id: &'a str,
    pub record: &'a CircuitRecord,
    pub topology: &'a OscTopology,
    /// The selector: one resistor or capacitor from `IN` into the member's
    /// summing node, and its value (ohms or farads).
    pub coupling: Coupling,
    pub value_si: f64,
}

/// Where a member's parts went on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberMap {
    pub member: String,
    /// Net and reference suffix: `M1` nets are `M1_*`, parts `*_M1`.
    pub prefix: String,
    pub primary: String,
    pub quadrature: Option<String>,
    pub outputs: Vec<String>,
    pub inject_node: String,
    /// The selector part (`RINJ_Mk` or `CINJ_Mk`) and its kind.
    pub inject_part: String,
    pub coupling: Coupling,
    /// `(section in the member's record, section on the board)`.
    pub sections: Vec<(String, String)>,
    /// Member decoupling capacitors replaced by the shared ones.
    pub decoupling_removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub spice: SpiceCircuit,
    pub members: Vec<MemberMap>,
    /// What the members share, in words.
    pub shared: Vec<String>,
    pub packages: usize,
    /// Op-amp packages on the members' own boards together.
    pub separate_packages: usize,
    pub sections_used: usize,
    pub sum_output: bool,
}

fn is_ground(net: &str) -> bool {
    net == "0" || net.eq_ignore_ascii_case("gnd")
}

fn is_supply(net: &str) -> bool {
    net == "VCC" || net == "VEE"
}

fn rename(prefix: &str, net: &str) -> String {
    if is_ground(net) {
        "0".into()
    } else if is_supply(net) {
        net.to_string()
    } else {
        format!("{prefix}_{net}")
    }
}

fn pin_net(c: &Component, name: &str) -> Option<String> {
    c.pins
        .iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(name))
        .map(|(_, n)| n.clone())
}

fn is_decoupling(c: &Component) -> bool {
    c.kind == "capacitor"
        && c.pins.len() == 2
        && c.pins.iter().any(|(_, n)| is_supply(n))
        && c.pins.iter().any(|(_, n)| is_ground(n))
}

/// Quad packages a member's own board carries for these op-amp sections:
/// one per package reference (`U1A` and `U1B` share `U1`), and never fewer
/// than four sections need.
pub fn own_packages(section_refs: &[&str]) -> usize {
    let mut pkgs: Vec<&str> = section_refs
        .iter()
        .map(|r| r.char_indices().last().map_or("", |(i, _)| &r[..i]))
        .collect();
    pkgs.sort_unstable();
    pkgs.dedup();
    pkgs.len().max(section_refs.len().div_ceil(4))
}

/// Normalised `.model` text for comparing definitions.
fn model_key(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Combine the members. `sum` adds a passive summed output `SUM` (the
/// average of the members' primary outputs through equal resistors), for
/// members that drive the same target.
pub fn synthesise(members: &[MemberInput<'_>], title: &str, sum: bool) -> Result<Merged, String> {
    if members.len() < 2 {
        return Err("a combined board needs at least two members".into());
    }
    let mut lines: Vec<String> = Vec::new();
    let mut components: Vec<Component> = Vec::new();
    let mut maps = Vec::new();
    let mut ic: Vec<String> = Vec::new();
    // model name (lower) -> (normalised definition, name used on the board)
    let mut models: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut model_lines: Vec<String> = Vec::new();
    let mut slot = 0usize;
    let mut separate_packages = 0usize;
    let mut supply: Option<(String, String)> = None;
    let mut selector_lines = vec![
        "* selectors: one resistor or capacitor per member from the shared input into its \
         integrator's virtual ground"
            .to_string(),
    ];
    for (k, m) in members.iter().enumerate() {
        let prefix = format!("M{}", k + 1);
        let spice = m
            .record
            .spice
            .as_ref()
            .ok_or_else(|| format!("{}: no netlist", m.id))?;
        let net = parse_netlist(&spice.netlist).map_err(|e| format!("{}: {e}", m.id))?;
        if net.elements.iter().any(|e| matches!(e.letter, 'V' | 'I')) {
            return Err(format!(
                "{}: has its own sources; only free-running members are combined",
                m.id
            ));
        }
        // Models: identical definitions are shared, clashing ones renamed.
        let mut model_names: BTreeMap<String, String> = BTreeMap::new();
        for (name, line) in &net.models {
            let key = model_key(line);
            let toks: Vec<&str> = line.split_whitespace().collect();
            let orig = toks.get(1).copied().unwrap_or(name);
            match models.get(name) {
                Some((def, used)) if model_key_body(def) == model_key_body(&key) => {
                    model_names.insert(name.clone(), used.clone());
                }
                Some(_) => {
                    let renamed = format!("{orig}_{prefix}");
                    let mut t = toks.clone();
                    t[1] = &renamed;
                    model_lines.push(t.join(" "));
                    model_names.insert(name.clone(), renamed);
                }
                None => {
                    models.insert(name.clone(), (key.clone(), orig.to_string()));
                    model_lines.push(line.clone());
                    model_names.insert(name.clone(), orig.to_string());
                }
            }
        }
        // Op-amp sections in reference order go to the next free slots
        // (packed back to back: the hub's place and route gives the smaller
        // board this way than with each member starting a fresh package).
        let mut sections: Vec<&Component> = spice
            .components
            .iter()
            .filter(|c| c.kind.to_ascii_lowercase().contains("op-amp"))
            .collect();
        sections.sort_by(|a, b| a.reference.cmp(&b.reference));
        separate_packages += own_packages(
            &sections
                .iter()
                .map(|c| c.reference.as_str())
                .collect::<Vec<_>>(),
        );
        let mut section_map: BTreeMap<String, String> = BTreeMap::new();
        for c in &sections {
            let new_ref = format!("U{}{}", slot / 4 + 1, SECTIONS[slot % 4]);
            slot += 1;
            section_map.insert(c.reference.to_ascii_uppercase(), new_ref);
            let s = (
                pin_net(c, "V+").unwrap_or_default(),
                pin_net(c, "V-").unwrap_or_default(),
            );
            match &supply {
                None => supply = Some(s),
                Some(prev) if *prev != s => {
                    return Err(format!(
                        "{}: {} is supplied from {}/{}, the board from {}/{}",
                        m.id, c.reference, s.0, s.1, prev.0, prev.1
                    ));
                }
                _ => {}
            }
        }
        lines.push(format!(
            "* member {} ({prefix}): {}",
            k + 1,
            m.record.title.replace(['\n', '\r'], " ")
        ));
        for e in &net.elements {
            let name = if e.letter == 'E'
                && let Some(new_ref) = e
                    .name
                    .get(1..)
                    .and_then(|r| section_map.get(&r.to_ascii_uppercase()))
            {
                format!("E{new_ref}")
            } else {
                format!("{}_{prefix}", e.name)
            };
            let nodes: Vec<String> = e.nodes.iter().map(|n| rename(&prefix, n)).collect();
            let rest: Vec<String> = if e.letter == 'D' {
                e.rest
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        if i == 0 {
                            model_names
                                .get(&t.to_ascii_lowercase())
                                .cloned()
                                .unwrap_or_else(|| t.clone())
                        } else {
                            t.clone()
                        }
                    })
                    .collect()
            } else {
                e.rest.clone()
            };
            lines.push(format!("{name} {} {}", nodes.join(" "), rest.join(" ")));
        }
        for (node, value) in &net.ic {
            ic.push(format!("v({})={value}", rename(&prefix, node)));
        }
        let mut removed = Vec::new();
        let mut map_sections = Vec::new();
        for c in &spice.components {
            if is_decoupling(c) {
                removed.push(c.reference.clone());
                continue;
            }
            let reference = match section_map.get(&c.reference.to_ascii_uppercase()) {
                Some(r) => {
                    map_sections.push((c.reference.clone(), r.clone()));
                    r.clone()
                }
                None => format!("{}_{prefix}", c.reference),
            };
            if reference.len() > 32 {
                return Err(format!("{}: reference {reference} is too long", m.id));
            }
            let part = if section_map.contains_key(&c.reference.to_ascii_uppercase()) {
                format!(
                    "{} (section {} of a quad shared across members)",
                    c.part,
                    reference
                        .chars()
                        .last()
                        .map(String::from)
                        .unwrap_or_default()
                )
            } else {
                c.part.clone()
            };
            components.push(Component {
                reference,
                kind: c.kind.clone(),
                value: c.value.clone(),
                value_si: c.value_si,
                pins: c
                    .pins
                    .iter()
                    .map(|(p, n)| (p.clone(), rename(&prefix, n)))
                    .collect(),
                part,
            });
        }
        let t = m.topology;
        let inject_node = rename(&prefix, &t.inject_node);
        if !(m.value_si.is_finite() && m.value_si > 0.0) {
            return Err(format!("{}: no injection value", m.id));
        }
        let (inject_resistor, kind, value, part) = match m.coupling {
            Coupling::Resistor => (
                format!("RINJ_{prefix}"),
                "resistor",
                eng(m.value_si, "Ohm"),
                format!(
                    "E96 1 % metal film (resonant-capture injection: selects member {} by \
                     stimulus frequency)",
                    k + 1
                ),
            ),
            Coupling::Capacitor => (
                format!("CINJ_{prefix}"),
                "capacitor",
                eng(m.value_si, "F"),
                format!(
                    "C0G 2 % (resonant-capture injection, DC-blocking: selects member {} by \
                     stimulus frequency)",
                    k + 1
                ),
            ),
        };
        selector_lines.push(format!(
            "{inject_resistor} {SHARED_INPUT} {inject_node} {:.6e}",
            m.value_si
        ));
        components.push(Component {
            reference: inject_resistor.clone(),
            kind: kind.into(),
            value,
            value_si: Some(m.value_si),
            pins: vec![
                ("1".into(), SHARED_INPUT.into()),
                ("2".into(), inject_node.clone()),
            ],
            part,
        });
        maps.push(MemberMap {
            member: m.id.to_string(),
            prefix: prefix.clone(),
            primary: rename(&prefix, &t.primary),
            quadrature: t.quadrature.as_deref().map(|q| rename(&prefix, q)),
            outputs: t.outputs.iter().map(|o| rename(&prefix, o)).collect(),
            inject_node,
            inject_part: inject_resistor,
            coupling: m.coupling,
            sections: map_sections,
            decoupling_removed: removed,
        });
    }
    let packages = slot.div_ceil(4);
    selector_lines.push(format!("RTERM {SHARED_INPUT} 0 {TERMINATION_OHMS:.6e}"));
    components.push(Component {
        reference: "RTERM".into(),
        kind: "resistor".into(),
        value: eng(TERMINATION_OHMS, "Ohm"),
        value_si: Some(TERMINATION_OHMS),
        pins: vec![("1".into(), SHARED_INPUT.into()), ("2".into(), "0".into())],
        part: "E96 1 % metal film (holds IN at 0 V when nothing drives it)".into(),
    });
    if sum {
        for map in &maps {
            let reference = format!("RSUM_{}", map.prefix);
            selector_lines.push(format!("{reference} {} SUM {SUM_OHMS:.6e}", map.primary));
            components.push(Component {
                reference,
                kind: "resistor".into(),
                value: eng(SUM_OHMS, "Ohm"),
                value_si: Some(SUM_OHMS),
                pins: vec![
                    ("1".into(), map.primary.clone()),
                    ("2".into(), "SUM".into()),
                ],
                part: "E96 1 % metal film (passive summed output: the average of the members' \
                       sines into a high-impedance input)"
                    .into(),
            });
        }
    }
    let (vp, vn) = supply.unwrap_or_else(|| ("VCC".into(), "VEE".into()));
    for n in 1..=packages {
        for (reference, net) in [(format!("C_VCC{n}"), &vp), (format!("C_VEE{n}"), &vn)] {
            components.push(Component {
                reference,
                kind: "capacitor".into(),
                value: "100nF".into(),
                value_si: Some(100e-9),
                pins: vec![("1".into(), net.clone()), ("2".into(), "0".into())],
                part: format!("X7R decoupling at U{n}"),
            });
        }
    }
    let mut nets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in &components {
        for (pin, net) in &c.pins {
            nets.entry(net.clone())
                .or_default()
                .push(format!("{}.{}", c.reference, pin));
        }
    }
    let lowest = members
        .iter()
        .filter_map(|m| m.record.spice.as_ref())
        .min_by(|a, b| a.predicted_hz.total_cmp(&b.predicted_hz))
        .ok_or("no member netlist")?;
    let period = 1.0 / lowest.predicted_hz.max(1e-6);
    let fastest = members
        .iter()
        .filter_map(|m| m.record.spice.as_ref())
        .map(|s| s.predicted_hz)
        .fold(0.0, f64::max);
    let mut netlist = format!(
        "* {}\n\
         * AMES interwoven board: {} free-running oscillators on one shared stimulus input {SHARED_INPUT}.\n\
         * Each member is selected only by the physics of the stimulus: RINJ_Mk/CINJ_Mk feed IN into\n\
         * member k's integrator summing node (a virtual ground), so the member's own loop is the\n\
         * selector (resonant capture: a stimulus inside its lock range pulls it into phase lock;\n\
         * elsewhere it free-runs). With IN at 0 V (RTERM) every member runs as it was validated.\n\
         * Op-amp sections are packed across members into {packages} quad package(s); ideal\n\
         * (gain 1e6) here, on the board one quad per U with a 100 nF pair at each.\n",
        title.replace(['\n', '\r'], " "),
        members.len(),
    );
    for l in &lines {
        netlist.push_str(l);
        netlist.push('\n');
    }
    for l in &selector_lines {
        netlist.push_str(l);
        netlist.push('\n');
    }
    for l in &model_lines {
        netlist.push_str(l);
        netlist.push('\n');
    }
    if !ic.is_empty() {
        netlist.push_str(&format!(".ic {}\n", ic.join(" ")));
    }
    netlist.push_str(&format!(
        ".tran {:.6e} {:.6e} uic\n.end\n",
        1.0 / (fastest.max(1e-6) * 400.0),
        period * 34.0
    ));
    crate::spice::sanitize(&netlist).map_err(|e| format!("combined netlist refused: {e}"))?;
    let mut shared = vec![
        format!(
            "one stimulus input {SHARED_INPUT} (2x header pin), terminated by RTERM {}",
            eng(TERMINATION_OHMS, "Ohm")
        ),
        format!(
            "{slot} op-amp sections in {packages} quad package(s) across members \
             (separately: {separate_packages} package(s))"
        ),
        format!(
            "decoupling: one 100 nF pair per package ({} capacitors instead of {})",
            2 * packages,
            maps.iter()
                .map(|m| m.decoupling_removed.len())
                .sum::<usize>()
        ),
        "one header for power, IN and every member's outputs; one board outline".into(),
        "no bias network to share: every integrator's non-inverting input is at ground".into(),
    ];
    if sum {
        shared.push("a passive summed output SUM (members drive the same target)".into());
    } else {
        shared.push(
            "no summed output: the members drive different targets (a sum would mix layers)".into(),
        );
    }
    let notes = vec![
        "Combined by AMES interweaving from validated records; every member's core is kept \
         element for element (renamed M<k>_*), only its decoupling is replaced by the shared \
         pair at its package."
            .to_string(),
        "Selection is by stimulus physics only: no switch, multiplexer or controller. A stimulus \
         at a member's frequency (within its lock range) captures that member; the others keep \
         their own frequencies with a small forced response (the verified crosstalk)."
            .into(),
        "SIMULATED: the board is verified in ngspice only; it has never been built or measured."
            .into(),
    ];
    Ok(Merged {
        spice: SpiceCircuit {
            title: title.to_string(),
            netlist,
            components,
            nets,
            ideal_hz: lowest.ideal_hz,
            predicted_hz: lowest.predicted_hz,
            notes,
        },
        members: maps,
        shared,
        packages,
        separate_packages,
        sections_used: slot,
        sum_output: sum,
    })
}

/// A `.model` definition without its name, for comparing two definitions.
fn model_key_body(key: &str) -> String {
    key.split_whitespace().skip(2).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::interweave::physics::{Class, classify};

    fn record(dir: &str, file: &str) -> CircuitRecord {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(dir)
            .join(file);
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    fn topo(r: &CircuitRecord) -> OscTopology {
        match classify(r.spice.as_ref().unwrap()) {
            Class::Oscillator(t) => t,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_generator_oscillator_is_recognised() {
        let r = record("circuits-sim", "osc-c0-cab1-aef623372a3f3557.json");
        let t = topo(&r);
        assert_eq!(t.inject_node, "B_N", "the limiter's integrator");
        assert_eq!(t.inject_out, "V2");
        assert!((t.inject_cap_f - 150e-9).abs() < 1e-15);
        assert_eq!(t.primary, "V2");
        assert_eq!(t.quadrature.as_deref(), Some("V1"));
        assert_eq!(t.outputs, vec!["V1", "V2", "V3"]);
        assert_eq!(t.couple_r_ohm, Some(41.2e3));
        let d = t.regen_damping.unwrap();
        assert!((d - 0.05).abs() < 0.002, "{d}");
    }

    #[test]
    fn two_oscillators_merge_into_one_board_with_shared_parts() {
        let a = record("circuits-sim", "osc-c1-cab1-740ab89de18315b0.json");
        let b = record("circuits-sim", "osc-c0-cab1-aef623372a3f3557.json");
        let (ta, tb) = (topo(&a), topo(&b));
        let m = synthesise(
            &[
                MemberInput {
                    id: "a",
                    record: &a,
                    topology: &ta,
                    coupling: Coupling::Resistor,
                    value_si: 4.12e6,
                },
                MemberInput {
                    id: "b",
                    record: &b,
                    topology: &tb,
                    coupling: Coupling::Capacitor,
                    value_si: 7.5e-10,
                },
            ],
            "test board",
            false,
        )
        .unwrap();
        // Six sections pack into two quads: U1A-D, U2A-B.
        assert_eq!(m.sections_used, 6);
        assert_eq!(m.packages, 2);
        assert_eq!(
            m.members[1].sections,
            vec![
                ("U1A".to_string(), "U1D".to_string()),
                ("U1B".into(), "U2A".into()),
                ("U1C".into(), "U2B".into())
            ]
        );
        let n = &m.spice.netlist;
        // Member cores intact, renamed.
        assert!(n.contains("R3_M1 M1_V3 M1_A_N 5.110000e4"));
        assert!(n.contains("R3_M2 M2_V3 M2_A_N 3.650000e4"));
        assert!(n.contains("EU1D M2_V1 0 0 M2_A_N 1e6"));
        assert!(n.contains("EU2A M2_V2 0 0 M2_B_N 1e6"));
        assert!(n.contains("D1_M2 M2_LIM M2_B_N D1N4148"));
        // Selectors and termination.
        assert!(n.contains("RINJ_M1 IN M1_B_N 4.120000e6"));
        assert!(n.contains("CINJ_M2 IN M2_B_N 7.500000e-10"));
        assert_eq!(m.members[1].inject_part, "CINJ_M2");
        assert!(n.contains("RTERM IN 0 1.000000e4"));
        // One shared model, one .ic with every member's start.
        assert_eq!(n.matches(".model D1N4148").count(), 1);
        assert!(n.contains("v(M1_V2)=0.2") && n.contains("v(M2_V1)=0"));
        crate::spice::sanitize(n).unwrap();
        // Decoupling: one pair per package, members' own pairs removed.
        let caps: Vec<&str> = m
            .spice
            .components
            .iter()
            .filter(|c| c.reference.starts_with("C_V"))
            .map(|c| c.reference.as_str())
            .collect();
        assert_eq!(caps, vec!["C_VCC1", "C_VEE1", "C_VCC2", "C_VEE2"]);
        // Each member's own board has one quad: two packages separately.
        assert_eq!((m.packages, m.separate_packages), (2, 2));
        assert!(
            m.shared
                .iter()
                .any(|x| x.ends_with("(separately: 2 package(s))")),
            "{:?}",
            m.shared
        );
        assert_eq!(m.members[0].decoupling_removed, vec!["C_VCC", "C_VEE"]);
        // The PCB path takes it: two quads, a header with IN and the outputs.
        let (pkgs, _) = crate::pcb::packages(&m.spice, true).unwrap();
        let quads: Vec<&str> = pkgs
            .iter()
            .filter(|p| p.kind == "op-amp")
            .map(|p| p.reference.as_str())
            .collect();
        assert_eq!(quads, vec!["U1", "U2"]);
        let j1 = pkgs.iter().find(|p| p.reference == "J1").unwrap();
        let nets: Vec<&str> = j1.nets.values().map(String::as_str).collect();
        assert!(nets.contains(&"IN") && nets.contains(&"M1_V2") && nets.contains(&"M2_V3"));
        assert_eq!(j1.footprint.pads.len(), 10, "VCC VEE GND IN + six outputs");
        assert_eq!(m.members[0].primary, "M1_V2");
        assert_eq!(m.members[1].inject_node, "M2_B_N");
    }

    #[test]
    fn separate_packages_count_each_members_own_quads() {
        // One quad for up to four sections of one package.
        assert_eq!(own_packages(&["U1A", "U1B", "U1C"]), 1);
        assert_eq!(own_packages(&["U1A", "U1B", "U1C", "U1D"]), 1);
        // Sections spread over two packages need two, even if few.
        assert_eq!(own_packages(&["U1A", "U2A"]), 2);
        // Five sections never fit one quad.
        assert_eq!(own_packages(&["U1A", "U1B", "U1C", "U1D", "U2A"]), 2);
        assert_eq!(own_packages(&[]), 0);
    }

    #[test]
    fn a_summed_output_is_added_only_when_asked() {
        let a = record("circuits-sim", "osc-c1-cab1-740ab89de18315b0.json");
        let b = record("circuits-sim", "osc-c0-cab1-aef623372a3f3557.json");
        let (ta, tb) = (topo(&a), topo(&b));
        let inputs = [
            MemberInput {
                id: "a",
                record: &a,
                topology: &ta,
                coupling: Coupling::Resistor,
                value_si: 4.12e6,
            },
            MemberInput {
                id: "b",
                record: &b,
                topology: &tb,
                coupling: Coupling::Resistor,
                value_si: 3.24e6,
            },
        ];
        let m = synthesise(&inputs, "t", true).unwrap();
        assert!(m.spice.netlist.contains("RSUM_M1 M1_V2 SUM"));
        assert!(m.spice.nets.contains_key("SUM"));
        let no = synthesise(&inputs, "t", false).unwrap();
        assert!(!no.spice.nets.contains_key("SUM"));
    }
}
