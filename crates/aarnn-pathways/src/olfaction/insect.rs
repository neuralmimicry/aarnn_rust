// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Insect olfactory pathway for the hexapod's antennae.
//!
//! Body-side: two antennae, each an epithelium of ORNs with one receptor
//! each (`aarnn_embodiment::olfaction::insect_panel`: the literature
//! receptors with known ligands, then a statistical repertoire), sampling
//! continuously through the sensillum boundary layer.
//!
//! Network (Drosophila anatomy; Wilson 2013 for the antennal lobe; Aso et
//! al. 2014 for the mushroom body):
//! * Antennal lobe, one per side: one glomerulus per receptor type. ORNs
//!   project to both lobes, more strongly to the ipsilateral one, which
//!   gives the left/right contrast flies use to steer (Gaudry et al. 2013).
//!   Uniglomerular PNs (cholinergic; about 3 per glomerulus) take their
//!   glomerulus's ORNs; GABAergic LNs pool all glomeruli and inhibit ORN
//!   output and PNs (divisive normalisation; Olsen & Wilson 2008).
//! * Mushroom body calyx, one per side: Kenyon cells each sampling ~6-7
//!   random ipsilateral PNs (Caron et al. 2013); the APL neuron, excited by
//!   all KCs and inhibiting them all, keeps coding sparse (Lin et al. 2014).
//! * Lateral horn: LHNs pooling PNs (the innate pathway; here no seeded
//!   motor projection).
//! * MBONs per side: approach and avoidance compartments, every KC to every
//!   MBON of its side with weak, plastic synapses. These synapses are where
//!   experience writes which odours predict food (Hige et al. 2015).
//! * DANs: PAM (reward) cells driven by the body's energy gain, as sugar
//!   drives PAM DANs (Liu et al. 2012; Burke et al. 2012); PPL1
//!   (punishment) cells without a seeded input. They are the modulatory
//!   cells of the teacher-gated plasticity; the MBONs are the plastic cells.
//! * MBON -> descending centre: each side's MBONs reach that side's
//!   steering and approach descending neurons through weak synapses; only
//!   after learning do odours drive them.
use serde_json::{Map, json};

use aarnn_embodiment::olfaction::{Epithelium, Sampling, insect_panel};

use super::reward_sensor;
use crate::audition::{periphery_sensor, side_name, side_tag, tono};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
use crate::framework::{BodySpec, PathwayDepth};
use crate::hubs;
use crate::olfaction::primate::pick;

pub const MODULE: &str = "aarnn_embodiment::olfaction::Epithelium";
const RATE: f64 = 40.0;
/// Initial KC -> MBON drive: too weak to fire an MBON from odour alone.
pub const KC_MBON_MV: f64 = 0.6;
/// PN -> KC claw drive at the 40 Hz design rate (raw weight 3.0, a ~4 mV
/// unitary EPSP at rest, runtime layer depth 1). One PN spike never fires a
/// KC; a KC needs several co-active claws (Gruntman & Turner 2013), which
/// with APL feedback keeps the code sparse and KCs near silent at rest
/// (Turner et al. 2008). (5 mV/ms per claw was a 27 mV unitary EPSP: every
/// PN spike fired its KCs, 16 Hz at rest.)
pub const KC_CLAW_MV: f64 = 0.66;
/// PN -> LHN drive at the design rate (raw 4.5, a ~7 mV unitary EPSP;
/// PN -> LHN connections are stronger than PN -> KC, Jeanne & Wilson 2015).
pub const LHN_PN_MV: f64 = 1.0;
/// Initial MBON -> DN drive.
pub const MBON_DN_MV: f64 = 4.0;

pub struct Sizes {
    pub receptor_types: usize,
    pub orns_per_type: usize,
    pub pns_per_glomerulus: usize,
    pub lns: usize,
    pub kcs: usize,
    pub kc_claws: usize,
    pub lhns: usize,
    pub mbons: usize,
    pub pam: usize,
    pub ppl1: usize,
}

pub fn sizes(depth: PathwayDepth) -> Sizes {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => Sizes {
            receptor_types: 16,
            orns_per_type: 2,
            pns_per_glomerulus: 1,
            lns: 4,
            kcs: 60,
            kc_claws: 6,
            lhns: 6,
            mbons: 2,
            pam: 2,
            ppl1: 1,
        },
        PathwayDepth::Standard => Sizes {
            receptor_types: 32,
            orns_per_type: 4,
            pns_per_glomerulus: 2,
            lns: 12,
            kcs: 300,
            kc_claws: 6,
            lhns: 16,
            mbons: 4,
            pam: 6,
            ppl1: 2,
        },
        PathwayDepth::Detailed => Sizes {
            receptor_types: 50,
            orns_per_type: 10,
            pns_per_glomerulus: 3,
            lns: 40,
            kcs: 1000,
            kc_claws: 7,
            lhns: 40,
            mbons: 8,
            pam: 12,
            ppl1: 4,
        },
    }
}

/// Glomerulus of a literature receptor (Couto, Alenius & Dickson 2005;
/// Fishilevich & Vosshall 2005); synthetic receptors get their own.
pub fn glomerulus(receptor: &str) -> String {
    match receptor {
        "Or42b" => "DM1",
        "Or67d" => "DA1",
        "Or65a" => "DL3",
        "Or56a" => "DA2",
        "Gr21a_Gr63a" => "V",
        "Ir64a" => "DP1m",
        "Ir84a" => "VL2a",
        "Or22a" => "DM2",
        "Or92a" => "VA2",
        "Or59b" => "DM4",
        "Or42a" => "VM7d",
        other => return format!("glom_{other}"),
    }
    .into()
}

/// The body-side antennae (left, right) for this depth.
pub fn antennae(depth: PathwayDepth, devices: &[String]) -> Vec<Epithelium> {
    let s = sizes(depth);
    devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            Epithelium::new(
                d,
                insect_panel(s.receptor_types, 0xF1E5),
                s.orns_per_type,
                Sampling::Continuous { tau_s: 0.02 },
                21 + i as u64,
            )
        })
        .collect()
}

pub fn build_into(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let devices = body
        .olfactory
        .as_ref()
        .map(|o| o.devices.clone())
        .filter(|d| d.len() == 2)
        .ok_or("insect olfaction needs two antennae")?;
    let s = sizes(depth);
    let ants = antennae(depth, &devices);
    let dn = hubs::insect_centre(f);
    f.ty("OLF:uPN", spiking("RS", 0.0));
    f.ty("OLF:LN_GABA", spiking("FS", 0.0));
    f.ty("OLF:KC", spiking("RS", 0.0));
    f.ty("OLF:APL_GABA", graded_apl());
    f.ty("OLF:LHN", spiking("RS", 0.0));
    f.ty("OLF:MBON", spiking("RS", 0.0));
    f.ty("OLF:PAM_dopaminergic", spiking("RS", 0.0));
    f.ty("OLF:PPL1_dopaminergic", spiking("RS", 0.0));
    let ng = s.receptor_types;
    let mut pns: Vec<Vec<String>> = vec![Vec::new(), Vec::new()];
    for side in 0..2 {
        let ys = if side == 0 { 1.0 } else { -1.0 };
        let tag = side_tag(side);
        // glomerular PNs
        let mut glom_pns: Vec<Vec<String>> = Vec::new();
        for (g, r) in ants[side].receptors.iter().enumerate() {
            let u = tono(g, ng);
            let gname = glomerulus(&r.name);
            let a = attrs(&[
                ("glomerulus", json!(gname)),
                ("receptor", json!(r.name)),
                ("side", json!(side_name(side))),
            ]);
            let mut v = Vec::new();
            for k in 0..s.pns_per_glomerulus {
                let c = f.cell(
                    format!("olf.al.uPN.{tag}{g:02}{k}"),
                    "OLF:uPN",
                    "antennal_lobe",
                    [
                        0.55 + 0.1 * (u * std::f64::consts::TAU).cos(),
                        ys * (0.35 + 0.08 * (u * std::f64::consts::TAU).sin()),
                        -0.2,
                    ],
                    a.clone(),
                );
                v.push(c);
            }
            glom_pns.push(v);
        }
        // ORNs of both antennae: ipsilateral strong, contralateral weaker
        for (src, ant) in ants.iter().enumerate() {
            let labels = ant.labels();
            for (g, r) in ant.receptors.iter().enumerate() {
                for k in 0..s.orns_per_type {
                    let label = &labels[g * s.orns_per_type + k];
                    let mut spec = Map::new();
                    spec.insert("receptor".into(), json!(r.name));
                    spec.insert("glomerulus".into(), json!(glomerulus(&r.name)));
                    spec.insert("synthetic".into(), json!(r.synthetic));
                    spec.insert("antenna".into(), json!(side_name(src)));
                    spec.insert("neuromod".into(), json!("other"));
                    let sn = periphery_sensor(f, label, "olfaction", MODULE, spec);
                    let gain = if src == side { 1.0 } else { 0.6 };
                    for p in &glom_pns[g] {
                        f.sense(&sn, p, w_sensor(40.0 * gain / s.orns_per_type as f64, 1.0));
                    }
                }
            }
        }
        // LNs: pooled, inhibit PNs of every glomerulus
        let all_pns: Vec<String> = glom_pns.iter().flatten().cloned().collect();
        for k in 0..s.lns {
            let ln = f.cell(
                format!("olf.al.LN.{tag}{k:02}"),
                "OLF:LN_GABA",
                "antennal_lobe",
                [0.5, ys * 0.33, -0.15],
                attrs(&[("side", json!(side_name(side)))]),
            );
            for p in &all_pns {
                f.connect(
                    p,
                    &ln,
                    w_drive_hz(6.0 / all_pns.len() as f64 * 4.0, 1.0, RATE),
                );
                f.connect(&ln, p, w_drive_hz(-4.0 / s.lns as f64 * 2.0, 1.0, RATE));
            }
        }
        pns[side] = all_pns;
    }
    // mushroom bodies and lateral horns
    for side in 0..2 {
        let ys = if side == 0 { 1.0 } else { -1.0 };
        let tag = side_tag(side);
        let sa = attrs(&[("side", json!(side_name(side)))]);
        let apl = f.cell(
            format!("olf.mb.APL.{tag}"),
            "OLF:APL_GABA",
            "mushroom_body",
            [0.1, ys * 0.3, 0.3],
            sa.clone(),
        );
        let mut kcs = Vec::new();
        for k in 0..s.kcs {
            let kc = f.cell(
                format!("olf.mb.KC.{tag}{k:04}"),
                "OLF:KC",
                "mb_calyx",
                [-0.2, ys * 0.35, 0.4],
                sa.clone(),
            );
            for j in 0..s.kc_claws {
                let p = pns[side][pick(0xC0 + side as u64, (k * 13 + j) as u64, pns[side].len())]
                    .clone();
                f.connect(&p, &kc, w_drive_hz(KC_CLAW_MV, 1.0, RATE));
            }
            f.connect(&kc, &apl, w_drive_hz(40.0 / s.kcs as f64, 1.0, RATE));
            f.connect(&apl, &kc, crate::fragment::w_drive(-6.0, 1.0));
            kcs.push(kc);
        }
        for k in 0..s.lhns {
            let lh = f.cell(
                format!("olf.lh.LHN.{tag}{k:02}"),
                "OLF:LHN",
                "lateral_horn",
                [-0.05, ys * 0.55, 0.25],
                sa.clone(),
            );
            for j in 0..8 {
                let p = pns[side][pick(0x1A + side as u64, (k * 11 + j) as u64, pns[side].len())]
                    .clone();
                f.connect(&p, &lh, w_drive_hz(LHN_PN_MV, 1.0, RATE));
            }
        }
        let mut mbons = Vec::new();
        for k in 0..s.mbons {
            let valence = if k % 2 == 0 { "approach" } else { "avoid" };
            let m = f.cell(
                format!("olf.mb.MBON.{tag}{k:02}"),
                "OLF:MBON",
                "mb_lobes",
                [0.0, ys * 0.25, 0.1],
                attrs(&[
                    ("side", json!(side_name(side))),
                    ("valence", json!(valence)),
                ]),
            );
            for kc in &kcs {
                f.connect(kc, &m, w_drive_hz(KC_MBON_MV, 1.0, RATE));
            }
            let (steer, appr, back) = (
                dn.steer[side].clone(),
                dn.approach[side].clone(),
                dn.backup[side].clone(),
            );
            if valence == "approach" {
                f.connect(&m, &steer, w_drive_hz(MBON_DN_MV, 1.0, RATE));
                f.connect(&m, &appr, w_drive_hz(MBON_DN_MV, 1.0, RATE));
            } else {
                f.connect(&m, &back, w_drive_hz(MBON_DN_MV * 0.5, 1.0, RATE));
            }
            mbons.push(m);
        }
        let reward = reward_sensor(f);
        for k in 0..s.pam {
            let d = f.cell(
                format!("olf.mb.PAM.{tag}{k:02}"),
                "OLF:PAM_dopaminergic",
                "mb_dan",
                [0.05, ys * 0.2, 0.05],
                attrs(&[
                    ("side", json!(side_name(side))),
                    ("modulator", json!("dopamine")),
                ]),
            );
            f.sense(&reward, &d, w_sensor(25.0, 1.0));
        }
        for k in 0..s.ppl1 {
            f.cell(
                format!("olf.mb.PPL1.{tag}{k:02}"),
                "OLF:PPL1_dopaminergic",
                "mb_dan",
                [-0.1, ys * 0.2, 0.35],
                attrs(&[
                    ("side", json!(side_name(side))),
                    ("modulator", json!("dopamine")),
                ]),
            );
        }
    }
    let mut p = Fragment::new();
    p.meta.insert(
        "olfaction".into(),
        json!({"family": "insect", "depth": depth.name(), "devices": devices, "receptor_types": s.receptor_types,
               "orns": 2 * s.receptor_types * s.orns_per_type, "sampling": "continuous", "periphery": MODULE,
               "plastic_cells": "olf.mb.MBON.*", "modulatory_cells": "olf.mb.PAM.*, olf.mb.PPL1.*"}),
    );
    f.merge(p)
}

/// APL: a graded, non-spiking GABAergic cell (Papadopoulou et al. 2011).
fn graded_apl() -> Map<String, serde_json::Value> {
    crate::fragment::exact(crate::fragment::graded(20.0, 20.0, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antennal_lobe_mushroom_body_and_no_innate_odour_drive() {
        let body = BodySpec::hexapod_plus();
        let mut f = Fragment::new();
        build_into(&mut f, &body, PathwayDepth::Core).unwrap();
        f.validate().unwrap();
        let c = f.stage_counts();
        assert_eq!(c["olf.al.uPN"], 2 * 16);
        assert_eq!(c["olf.mb.KC"], 120);
        assert_eq!(c["olf.mb.APL"], 2);
        for st in [
            "olf.al.LN",
            "olf.lh.LHN",
            "olf.mb.MBON",
            "olf.mb.PAM",
            "olf.mb.PPL1",
        ] {
            assert!(c.get(st).copied().unwrap_or(0) > 0, "{st}");
        }
        // Or67d ORNs reach the DA1 PNs and only them
        let da1: Vec<_> = f
            .cells
            .iter()
            .filter(|x| x.attrs.get("glomerulus").and_then(|v| v.as_str()) == Some("DA1"))
            .map(|x| x.name.clone())
            .collect();
        assert_eq!(da1.len(), 2);
        for (s, post, w) in f.sense_edges() {
            if s.contains(".Or67d.") {
                assert!(da1.iter().any(|d| d == post), "{s} -> {post}");
                assert!(w > 0.0);
            }
        }
        // ipsilateral ORN projection is stronger
        let wl = f
            .sense_edges()
            .find(|(s, p, _)| s.starts_with("hex_antenna_l.Or67d") && p.starts_with("olf.al.uPN.l"))
            .unwrap()
            .2;
        let wc = f
            .sense_edges()
            .find(|(s, p, _)| s.starts_with("hex_antenna_l.Or67d") && p.starts_with("olf.al.uPN.r"))
            .unwrap()
            .2;
        assert!(wl > wc);
        // KC -> MBON weak: 6 claws x 5 mV/ms PN drive vs 60 KCs x 0.6 mV/ms
        let w = f.syn_weight("olf.mb.KC.l0000", "olf.mb.MBON.l00").unwrap();
        assert!(w > 0.0 && w < w_drive_hz(1.0, 1.0, RATE));
    }
}
