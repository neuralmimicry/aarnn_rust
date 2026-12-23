// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The low-pass equivalent gets a board with its filter input on J1. Before
//! this, its op-amp (`U1`, no section letter) was refused outright, so the
//! filter had no board and no input pin. Oscillator boards are unchanged
//! byte for byte (digests from origin/main ef6ea450).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use aarnn_ames_web::{bom, pcb};
use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, SpiceCircuit, lowpass_circuit};
use sha2::{Digest, Sha256};

/// (board, layout JSON, SVG, BOM JSON, KiCad netlist, package notes), from
/// origin/main ef6ea450.
const BEFORE: [(&str, &str, &str, &str, &str, &str); 6] = [
    (
        "osc-c1-cab1-22b66ebc45c82ec5",
        "24ad10cb673226c32cdfba5bc574d9f1fc012036740cb247131384330990b08a",
        "065f6cb248a5a9a9d1104748063f9d8eec7e5d9dac984628543ce388002dc8ad",
        "026eecf9651dff65d04d41f8482c32da8b42941e35c29bfe67848bec236f5378",
        "138d1607cfd74d90f9a30761ddd2356c1a09b80744bd935a316f2745ef630e88",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
    (
        "osc-c1-cab1-3f2ef62018589a17",
        "afe9de081e57cbb0aec99fe9209984f72be5ec49eaf28f3b22faa83451a343b4",
        "a9a2ab2e47450afa643a9a28cfb6b1f06c397e393034396ecfc72f8f4aced921",
        "f220f8154713bf124f143f370f9d58e3bd30dc18fe25122cfef041d53e008895",
        "3a324bfb44a855a5ae9fc86fc0f70951fe2a6a84576120bd5c08716db031c385",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
    (
        "osc-c1-cab1-93800f136bd2a669",
        "701e9b4498a5a21774e7dd09f8ff9202b9b29f39b269d8168e52c5442e855a2b",
        "d0e218208e94bac707ac1c502cc2b4f8a53863303fd3811a0abe04f4dfa21526",
        "071c6ebbf1e8d42b9ab6357a0cff3d39473929a13a1bf75098d2e53901a816db",
        "0f47dd065a9b60caab27ec69ce02f0f7a46122493b95a1bdd4e9029655974915",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
    (
        "osc-c1-cab1-d695ffca5bc158c1",
        "e296c1801fd486cc41763a3cabca9d67d2fb01c3a8aa2654ce3d1306ad37a360",
        "c82eaf0eaa05571338713d5c7c8898407fcb300a3c5ee38c5a7aafde25663b7c",
        "bac6791006c749568ebfba5d589d73d90d535f95c67dde57eb588d2f72bc74cc",
        "431534150da35a35c1c6d2737e32084b5028b57b28c9130c268c327eb3fd568f",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
    (
        "osc-c0-cab1-aef623372a3f3557",
        "ef85caa259bd6316b0950eca64e283db5d5a7f358a88dca7e301c69157f09423",
        "71c2b0330f8fd7f44bc80ece086e70a8332153862134c1dce4d8858aab75a8bd",
        "b3d3d268e564f04397694fa166590353527812a46ea20ca84f81f8b31b78cb96",
        "6eb8eb28c48c3ca38d7e86e9986c8eb353f1d30b60a80bfa61c659dcc57879eb",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
    (
        "osc-c1-cab1-740ab89de18315b0",
        "a6941762599ed21add939889291022399c0f6c239212b4d41c7eec80a104202b",
        "86c30a09704064a9f2552acd82f7d256c532d0d1554f2e09e9a4f4050aa15816",
        "1ba2eb72c704f8a5b2d0ba2f2b7b5b518c0b4a97838f0929864cf08cccc586b7",
        "deab79c6b809e14ef3975bc0359b40f7454c04662d64dfe577a3ee7399129c2f",
        "b74480a695f12f52f7edf4630dd2b9d5fb0b6af15923e4c97f1fca552d96ea07",
    ),
];

fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// The AN231E04 FilterBilinear low-pass equivalent, as generated.
fn lowpass() -> SpiceCircuit {
    let f = aarnn_an231::routing::BilinearFilter {
        cin: 12,
        cint: 185,
        cout: 12,
    };
    lowpass_circuit(&f, 4e6, "sonar FilterBilinear1").unwrap()
}

fn header(pkgs: &[pcb::Package]) -> Vec<(String, String)> {
    let j1 = pkgs.iter().find(|p| p.reference == "J1").unwrap();
    let mut pins: Vec<(u32, String, String)> = j1
        .nets
        .iter()
        .map(|(pad, net)| (pad.parse().unwrap(), net.clone(), j1.functions[pad].clone()))
        .collect();
    pins.sort();
    pins.into_iter().map(|(_, n, f)| (n, f)).collect()
}

#[test]
fn the_low_pass_board_brings_its_filter_input_out_on_j1() {
    let lp = lowpass();
    let (pkgs, _) = pcb::packages(&lp, false).unwrap();
    // The single op-amp on a SOIC-8, TL071/OPA171 pinout.
    let u1 = pkgs.iter().find(|p| p.reference == "U1").unwrap();
    assert_eq!(u1.footprint.name, "SOIC-8");
    let pin = |pad: &str| u1.nets.get(pad).map(String::as_str);
    assert_eq!(pin("2"), Some("N"), "IN-");
    assert_eq!(pin("3"), Some(pcb::GND), "IN+");
    assert_eq!(pin("4"), Some("VEE"));
    assert_eq!(pin("6"), Some("OUT"));
    assert_eq!(pin("7"), Some("VCC"));
    assert!(pin("1").is_none() && pin("5").is_none() && pin("8").is_none());
    // J1: power, the filter input, the output.
    let h = header(&pkgs);
    let nets: Vec<&str> = h.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(nets, vec!["VCC", "VEE", pcb::GND, "IN", "OUT"]);
    assert_eq!(h[3].1, "IN (filter input)");
    // It routes completely and passes the DRC.
    let cancel = AtomicBool::new(false);
    let layout = pcb::build_layout("lowpass", "h", &lp, false, &cancel).unwrap();
    assert!(layout.unrouted.is_empty(), "{:?}", layout.unrouted);
    assert!(layout.drc.ok, "{:?}", layout.drc.violations);
    let j1 = layout
        .components
        .iter()
        .find(|c| c.reference == "J1")
        .unwrap();
    assert!(j1.pads.iter().any(|p| p.net.as_deref() == Some("IN")));
    assert!(
        layout
            .notes
            .iter()
            .any(|n| n.contains("SOIC-8") && n.contains("filter input"))
    );
    let svg = pcb::svg::render(&layout);
    assert!(svg.starts_with("<svg"));
    // KiCad: a TL071 symbol and the input on the header.
    let net = pcb::kicad::netlist("lowpass", &lp.title, "2026-12-14T00:00:00Z", &pkgs);
    assert!(net.contains("(part \"TL071\")"), "{net}");
    assert!(net.contains("IN (filter input)"));
    // BOM: the single op-amp priced, the input and the missing decoupling
    // named.
    let b = bom::bom("lowpass", &lp, false).unwrap();
    let line = b.lines.iter().find(|l| l.reference == "U1").unwrap();
    assert_eq!(line.price_item, "opamp_single_soic8");
    assert!(b.price_table.iter().any(|r| r.item == "opamp_single_soic8"));
    assert!(b.notes.iter().any(|n| n.contains("filter input IN")));
    assert!(b.notes.iter().any(|n| n.contains("no supply decoupling")));
    assert!(b.notes.iter().all(|n| !n.contains("quad")));
}

#[test]
fn a_low_pass_on_a_quad_section_brings_its_input_out_too() {
    let mut lp = lowpass();
    for c in &mut lp.components {
        if c.reference == "U1" {
            c.reference = "U1A".into();
        }
    }
    let (pkgs, _) = pcb::packages(&lp, false).unwrap();
    let h = header(&pkgs);
    assert!(h.iter().any(|(n, f)| n == "IN" && f == "IN (filter input)"));
    assert!(h.iter().any(|(n, _)| n == "OUT"));
}

#[test]
fn a_lettered_low_pass_is_told_to_decouple_and_a_doubled_single_is_refused() {
    let mut lp = lowpass();
    for c in &mut lp.components {
        if c.reference == "U1" {
            c.reference = "U1A".into();
        }
    }
    let b = bom::bom("lp", &lp, false).unwrap();
    assert!(b.notes.iter().any(|n| n.contains("no supply decoupling")));
    let mut twice = lowpass();
    let u1 = twice
        .components
        .iter()
        .find(|c| c.reference == "U1")
        .unwrap()
        .clone();
    twice.components.push(u1);
    assert_eq!(
        pcb::packages(&twice, false).err().as_deref(),
        Some("op-amp U1 appears twice")
    );
}

#[test]
fn oscillator_boards_are_byte_identical_to_before() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut records = Vec::new();
    for dir in ["circuits-hw", "circuits-sim"] {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(root.join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        paths.sort();
        for p in paths {
            let r: CircuitRecord = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
            records.push(r);
        }
    }
    assert_eq!(records.len(), BEFORE.len());
    let cancel = AtomicBool::new(false);
    for (r, want) in records.iter().zip(BEFORE) {
        assert_eq!(r.id, want.0);
        let spice = r.spice.as_ref().unwrap();
        let layout = pcb::build_layout(&r.id, "h", spice, false, &cancel).unwrap();
        let svg = pcb::svg::render(&layout);
        let b = bom::bom(&r.id, spice, false).unwrap();
        let (pkgs, notes) = pcb::packages(spice, false).unwrap();
        let kicad = pcb::kicad::netlist(&r.id, &r.title, "2026-12-14T00:00:00Z", &pkgs);
        let id = &r.id;
        assert_eq!(
            digest(&serde_json::to_string(&layout).unwrap()),
            want.1,
            "{id}: layout"
        );
        assert_eq!(digest(&svg), want.2, "{id}: SVG");
        assert_eq!(
            digest(&serde_json::to_string(&b).unwrap()),
            want.3,
            "{id}: BOM"
        );
        assert_eq!(digest(&kicad), want.4, "{id}: KiCad netlist");
        assert_eq!(digest(&notes.join("\n")), want.5, "{id}: notes");
    }
}
