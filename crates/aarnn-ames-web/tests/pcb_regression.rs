// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Ordinary records (no `interwoven` section) get exactly the boards they
//! got before combined boards existed: layout JSON, SVG, BOM JSON, KiCad
//! netlist and package notes of every oscillator fixture and of a low-pass
//! equivalent are compared, byte for byte through SHA-256, with digests
//! taken from origin/main at ef6ea450. A net called `IN` alone never makes
//! a board combined: only the caller's flag (from `record.interwoven`)
//! does.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use aarnn_ames_web::{bom, pcb};
use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, SpiceCircuit, lowpass_circuit};
use sha2::{Digest, Sha256};

/// (board, layout JSON, SVG, BOM JSON, KiCad netlist, package notes), from
/// origin/main ef6ea450 (before AMES combined boards).
const BEFORE: [(&str, &str, &str, &str, &str, &str); 7] = [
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
    (
        "lowpass-u1a",
        "6061c22ae4dbce3448ac788465e3af1ffe991ddf4aa6fe1c74ba1edcbe8a02a5",
        "c0990dc52d46b6e3d69c312de3017861c757c2b5b6670721a1a23eafe91d755b",
        "f1a0a4cabaf30c0196e40e867c21bdc61b20ac0c52857cba5deba4402df9d21f",
        "61343a6dea8ba7edef4fc85b10c8553ecbb3b5c75725c95bb3c50c5098dcec91",
        "0e6560d17fc88b4c5bf0d8ca19a481e75479cab735e857e6bd01df1d2c64a1f8",
    ),
];

fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// The AN231E04 FilterBilinear low-pass equivalent (input net `IN`).
fn lowpass() -> SpiceCircuit {
    let f = aarnn_an231::routing::BilinearFilter {
        cin: 12,
        cint: 185,
        cout: 12,
    };
    lowpass_circuit(&f, 4e6, "sonar FilterBilinear1").unwrap()
}

/// The low pass with its op-amp as section A of a package, so it reaches
/// the header (as generated, `U1` has no section letter: see below).
fn lowpass_lettered() -> SpiceCircuit {
    let mut lp = lowpass();
    for c in &mut lp.components {
        if c.reference == "U1" {
            c.reference = "U1A".into();
        }
    }
    lp
}

fn boards() -> Vec<(String, String, SpiceCircuit)> {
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
            let r: CircuitRecord = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
            assert!(r.interwoven.is_none());
            out.push((r.id.clone(), r.title.clone(), r.spice.unwrap()));
        }
    }
    let lp = lowpass_lettered();
    out.push(("lowpass-u1a".into(), lp.title.clone(), lp));
    out
}

#[test]
fn ordinary_boards_are_byte_identical_to_before_combined_boards() {
    let cancel = AtomicBool::new(false);
    let got = boards();
    assert_eq!(got.len(), BEFORE.len());
    for ((name, title, spice), want) in got.iter().zip(BEFORE) {
        assert_eq!(name, want.0);
        let layout = pcb::build_layout(name, "h", spice, false, &cancel).unwrap();
        let svg = pcb::svg::render(&layout);
        let b = bom::bom(name, spice, false).unwrap();
        let (pkgs, notes) = pcb::packages(spice, false).unwrap();
        let kicad = pcb::kicad::netlist(name, title, "2026-12-14T00:00:00Z", &pkgs);
        assert_eq!(
            digest(&serde_json::to_string(&layout).unwrap()),
            want.1,
            "{name}: layout"
        );
        assert_eq!(digest(&svg), want.2, "{name}: SVG");
        assert_eq!(
            digest(&serde_json::to_string(&b).unwrap()),
            want.3,
            "{name}: BOM"
        );
        assert_eq!(digest(&kicad), want.4, "{name}: KiCad netlist");
        assert_eq!(digest(&notes.join("\n")), want.5, "{name}: notes");
    }
}

#[test]
fn a_net_called_in_does_not_make_a_board_combined() {
    let lp = lowpass_lettered();
    assert!(lp.nets.contains_key("IN"));
    let j1 = |combined: bool| {
        let (pkgs, _) = pcb::packages(&lp, combined).unwrap();
        pkgs.into_iter().find(|p| p.reference == "J1").unwrap()
    };
    let plain = j1(false);
    assert_eq!(plain.footprint.name, "PinHeader_2x03");
    assert!(
        plain
            .functions
            .values()
            .all(|f| !f.contains("shared stimulus")),
        "{:?}",
        plain.functions
    );
    let b = bom::bom("lp", &lp, false).unwrap();
    assert!(b.notes.iter().all(|n| !n.contains("shared stimulus")));
    assert!(b.price_table.iter().all(|r| r.item != "header_2xn"));
    // Flagged as combined (a record with an `interwoven` section), the same
    // netlist brings IN out as the shared stimulus.
    let flagged = j1(true);
    assert!(
        flagged
            .functions
            .values()
            .any(|f| f == "IN (shared stimulus)")
    );
    let b = bom::bom("lp", &lp, true).unwrap();
    assert!(
        b.notes
            .iter()
            .any(|n| n.contains("shared stimulus input IN"))
    );
    assert!(b.price_table.iter().any(|r| r.item == "header_2xn"));
}

#[test]
fn the_low_pass_as_generated_is_refused_as_before() {
    // Its op-amp is `U1`, with no section letter: the PCB path refuses it,
    // on origin/main and here alike.
    let lp = lowpass();
    let cancel = AtomicBool::new(false);
    let want = "op-amp section U1: reference must end in A-D";
    assert_eq!(
        pcb::build_layout("lp", "h", &lp, false, &cancel)
            .err()
            .as_deref(),
        Some(want)
    );
    assert_eq!(bom::bom("lp", &lp, false).err().as_deref(), Some(want));
}
