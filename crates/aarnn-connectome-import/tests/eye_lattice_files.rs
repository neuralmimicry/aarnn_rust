// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The committed per-individual eye lattices (one per complete fly import)
//! are retinotopic: neighbouring medulla columns sit on neighbouring
//! ommatidia. Each lattice lists, per ommatidium, the ommatidia of its
//! column's neighbouring columns (hex neighbours in the male CNS, in BANC
//! the synapse-weighted neighbours both columns list,
//! `vision::neighbour_rule`); the 95th percentile angle between them must be
//! within `vision::RETINOTOPY_P95_LIMIT` ommatidium spacings (the median
//! nearest-neighbour angle). An eye kept generic (a fallback, with its
//! reason in the file) is only checked for its count. The bio import checks
//! the same on its own columns (and fails a lattice that does not pass).

use std::collections::HashSet;
use std::path::PathBuf;

use aarnn_connectome_import::vision::{self, RETINOTOPY_P95_LIMIT};
use serde_json::Value;

fn lattice_path(individual: &str) -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/fly-pair-mujoco/lattice"
    ))
    .join(format!("drosophila_eye_lattice_{individual}.json"))
}

/// (individual, lowest and highest ommatidia per individual eye).
const LATTICES: [(&str, usize, usize); 2] = [("malecns_v1", 850, 900), ("banc_v888", 850, 900)];

#[test]
fn individual_lattices_are_retinotopic() {
    for (individual, lo, hi) in LATTICES {
        let path = lattice_path(individual);
        let lat = vision::load_lattice(&path).unwrap();
        assert_eq!(lat.schema, "aarnn-ommatidia-lattice-v2", "{individual}");
        assert_eq!(lat.individual.as_deref(), Some(individual));
        let json: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for (s, eye) in json["eyes"].as_array().unwrap().iter().enumerate() {
            let side = eye["side"].as_str().unwrap();
            let omm = eye["ommatidia"].as_array().unwrap();
            if !eye["summary"]["fallback"].is_null() {
                // The generic eye: ids and count unchanged.
                assert_eq!(omm.len(), 721, "{individual} {side} fallback");
                continue;
            }
            assert!(
                (lo..=hi).contains(&omm.len()),
                "{individual} {side}: {} ommatidia",
                omm.len()
            );
            // Anchors are unique, and every new ommatidium has one.
            let mut anchors = HashSet::new();
            for o in omm {
                if let Some(a) = o["anchor_id"].as_u64() {
                    assert!(anchors.insert(a), "{individual} {side}: anchor {a} twice");
                } else {
                    assert_ne!(o["origin"], "column", "{individual} {side}: {o}");
                }
            }
            // Neighbour angles from the lattice's own neighbour lists.
            let neighbours: Vec<Vec<usize>> = omm
                .iter()
                .map(|o| {
                    o["neighbours"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap() as usize)
                        .collect()
                })
                .collect();
            let ids: Vec<Option<usize>> = (0..omm.len()).map(Some).collect();
            let r = vision::retinotopy(&lat.eyes[s], &ids, &neighbours);
            let pairs = r["neighbour_pairs"].as_u64().unwrap() as usize;
            assert!(
                pairs > 2 * omm.len(),
                "{individual} {side}: {pairs} neighbour pairs"
            );
            let p95 = r["neighbour_angle_deg"]["p95"].as_f64().unwrap();
            let spacing = r["lattice_spacing_deg"].as_f64().unwrap();
            assert!(
                p95 <= RETINOTOPY_P95_LIMIT * spacing,
                "{individual} {side}: neighbouring columns' ommatidia p95 {p95:.2} deg, \
                 spacing {spacing:.2} deg: {r}"
            );
            // A real eye: spacing a few degrees (Drosophila about 4.5-5 deg).
            assert!((3.0..7.0).contains(&spacing), "{individual} {side}: {r}");
        }
    }
}

#[test]
fn the_generic_eye_is_v1_and_unmapped() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/fly-pair-mujoco/lattice/drosophila_eye_lattice.json"
    ));
    let lat = vision::load_lattice(&path).unwrap();
    assert_eq!(lat.schema, "aarnn-ommatidia-lattice-v1");
    assert!(!lat.mapped(0) && !lat.mapped(1));
    assert_eq!((lat.eyes[0].len(), lat.eyes[1].len()), (721, 721));
}
