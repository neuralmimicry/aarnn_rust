// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mammalian olfactory pathway for the NAO+ nose.
//!
//! Body-side: a sniff-sampled epithelium in the head (NAO+ extension), one
//! receptor type per ORN, a statistical receptor repertoire
//! (`aarnn_embodiment::olfaction::mammal_panel`). The sniff rate is a body
//! output the network may drive.
//!
//! Network:
//! * Glomeruli: all ORNs of one receptor type converge on one glomerulus per
//!   bulb (Mombaerts et al. 1996; Ressler, Sullivan & Buck 1994). The
//!   glomerulus is neuropil, not a cell; its cells are:
//!   - periglomerular (PG) cells, GABAergic, inhibiting the glomerulus's
//!     output cells (Shao et al. 2009);
//!   - external tufted (ET) cells (Standard and deeper), driving the
//!     glomerulus's mitral cells (Gire et al. 2012);
//!   - tufted cells: more sensitive and earlier in the sniff;
//!   - mitral cells: later in the sniff, longer-range lateral inhibition
//!     (Fukunaga et al. 2012; Igarashi et al. 2012).
//! * Granule cells: GABAergic, reciprocal dendrodendritic synapses with
//!   mitral and tufted cells across glomeruli (Shepherd 2004); random
//!   sparse partners.
//! * Piriform cortex: layer-2 pyramidal cells with distributed, non-
//!   topographic mitral input from a few percent of glomeruli (Stettler &
//!   Axel 2009; Miyamichi et al. 2011), sparse recurrent associational
//!   connections and feedback (FS) inhibition (Franks et al. 2011).
//! * Olfactory tubercle: D1 and D2 medium spiny neurons, from tufted cells
//!   (Igarashi et al. 2012) and piriform; they come to encode learned odour
//!   value (Gadziola et al. 2015; Millman & Murthy 2020).
//! * Cortical amygdala and lateral entorhinal stubs from mitral cells.
//! * VTA dopaminergic cells driven by the body's energy gain (innate). They
//!   are the modulatory cells for teacher-gated plasticity; OT and piriform
//!   inputs are where an odour-reward association can be written.
#![allow(clippy::needless_range_loop)]
use serde_json::{Map, json};

use aarnn_embodiment::olfaction::{Epithelium, Sampling, mammal_panel};

use super::reward_sensor;
use crate::audition::{periphery_sensor, tono};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
use crate::framework::{BodySpec, PathwayDepth};

pub const MODULE: &str = "aarnn_embodiment::olfaction::Epithelium";
const RATE: f64 = 40.0;

pub struct Sizes {
    pub receptor_types: usize,
    pub orns_per_type: usize,
    pub mitral: usize,
    pub tufted: usize,
    pub pg: usize,
    pub granule: usize,
    pub piriform: usize,
    pub tubercle: usize,
    pub amygdala: usize,
    pub entorhinal: usize,
    pub vta: usize,
}

pub fn sizes(depth: PathwayDepth) -> Sizes {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => Sizes {
            receptor_types: 24,
            orns_per_type: 2,
            mitral: 1,
            tufted: 1,
            pg: 1,
            granule: 48,
            piriform: 64,
            tubercle: 16,
            amygdala: 8,
            entorhinal: 8,
            vta: 4,
        },
        PathwayDepth::Standard => Sizes {
            receptor_types: 64,
            orns_per_type: 4,
            mitral: 2,
            tufted: 2,
            pg: 2,
            granule: 256,
            piriform: 256,
            tubercle: 48,
            amygdala: 16,
            entorhinal: 16,
            vta: 8,
        },
        PathwayDepth::Detailed => Sizes {
            receptor_types: 160,
            orns_per_type: 8,
            mitral: 3,
            tufted: 3,
            pg: 3,
            granule: 960,
            piriform: 800,
            tubercle: 96,
            amygdala: 32,
            entorhinal: 32,
            vta: 12,
        },
    }
}

/// The body-side nose for this depth.
pub fn epithelium(depth: PathwayDepth, device: &str) -> Epithelium {
    let s = sizes(depth);
    Epithelium::new(
        device,
        mammal_panel(s.receptor_types, 0x0A5E),
        s.orns_per_type,
        Sampling::Sniff {
            sniff_hz: 2.0,
            tau_s: 0.05,
        },
        5,
    )
}

/// Deterministic pseudo-random choice (SplitMix-style hash).
pub fn pick(seed: u64, i: u64, n: usize) -> usize {
    let mut z = seed.wrapping_add(i.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) % n.max(1) as u64) as usize
}

pub fn build_into(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let device = body
        .olfactory
        .as_ref()
        .and_then(|o| o.devices.first().cloned())
        .ok_or("mammal olfaction needs a nose")?;
    let s = sizes(depth);
    let epi = epithelium(depth, &device);
    let labels = epi.labels();
    let deep = depth >= PathwayDepth::Standard;
    f.ty("OLF:mitral", spiking("RS", 0.0));
    f.ty("OLF:tufted", spiking("RS", 2.0));
    f.ty("OLF:periglomerular_GABA", spiking("LTS", 0.0));
    f.ty("OLF:granule_GABA", spiking("LTS", 0.0));
    f.ty("OLF:piriform_pyramidal", spiking("RS", 0.0));
    f.ty("OLF:piriform_fs_GABA", spiking("FS", 0.0));
    f.ty("OLF:tubercle_D1_msn_GABA", spiking("RS", 0.0));
    f.ty("OLF:tubercle_D2_msn_GABA", spiking("RS", 0.0));
    f.ty("OLF:amygdala_cortical", spiking("RS", 0.0));
    f.ty("OLF:entorhinal_l2", spiking("RS", 0.0));
    f.ty("OLF:vta_dopaminergic", spiking("RS", 0.0));
    let mut mitral = Vec::new();
    let mut tufted = Vec::new();
    for (g, r) in epi.receptors.iter().enumerate() {
        let u = tono(g, s.receptor_types);
        // glomerular sheet on the bulb surface (dorsal -> ventral by index)
        let th = u * std::f64::consts::PI;
        let gp = [0.9, 0.12 * th.cos(), 0.15 - 0.3 * u];
        let glom = attrs(&[
            ("glomerulus", json!(r.name)),
            ("receptor", json!(r.name)),
            ("synthetic", json!(r.synthetic)),
        ]);
        let mut outs_g = Vec::new();
        let mut pgs = Vec::new();
        for k in 0..s.pg {
            pgs.push(f.cell(
                format!("olf.ob.pg.{g:03}{k}"),
                "OLF:periglomerular_GABA",
                "ob_glomerular",
                [gp[0] + 0.02, gp[1], gp[2]],
                glom.clone(),
            ));
        }
        let et = if deep {
            f.ty("OLF:external_tufted", spiking("CH", 0.0));
            Some(f.cell(
                format!("olf.ob.et.{g:03}"),
                "OLF:external_tufted",
                "ob_glomerular",
                [gp[0] + 0.01, gp[1], gp[2]],
                glom.clone(),
            ))
        } else {
            None
        };
        for k in 0..s.tufted {
            let c = f.cell(
                format!("olf.ob.tufted.{g:03}{k}"),
                "OLF:tufted",
                "ob_epl",
                [gp[0] - 0.03, gp[1], gp[2]],
                glom.clone(),
            );
            tufted.push(c.clone());
            outs_g.push((c, 1.3));
        }
        for k in 0..s.mitral {
            let c = f.cell(
                format!("olf.ob.mitral.{g:03}{k}"),
                "OLF:mitral",
                "ob_mitral",
                [gp[0] - 0.06, gp[1], gp[2]],
                glom.clone(),
            );
            mitral.push(c.clone());
            outs_g.push((c, 1.0));
        }
        for k in 0..s.orns_per_type {
            let label = &labels[g * s.orns_per_type + k];
            let mut spec = Map::new();
            spec.insert("receptor".into(), json!(r.name));
            spec.insert("synthetic".into(), json!(r.synthetic));
            spec.insert("neuromod".into(), json!("other"));
            let sn = periphery_sensor(f, label, "olfaction", MODULE, spec);
            let n = s.orns_per_type as f64;
            for (c, gain) in &outs_g {
                f.sense(&sn, c, w_sensor(30.0 * gain / n, 1.0));
            }
            for p in &pgs {
                f.sense(&sn, p, w_sensor(20.0 / n, 1.0));
            }
            if let Some(e) = &et {
                f.sense(&sn, e, w_sensor(30.0 / n, 1.0));
            }
        }
        for p in &pgs {
            for (c, _) in &outs_g {
                f.connect(p, c, w_drive_hz(-6.0 / s.pg as f64, 1.0, RATE));
            }
        }
        if let Some(e) = &et {
            for (c, _) in &outs_g {
                f.connect(e, c, w_drive_hz(6.0, 1.0, RATE));
            }
        }
    }
    // granule cells: reciprocal with random mitral/tufted partners. Unitary
    // M/T -> granule EPSPs are small (Schoppa et al. 1998; raw weight 1.0,
    // ~3 mV at rest, runtime layer depth 1), so a granule cell needs several
    // co-active partners and is near silent at rest (Cazakoff et al. 2014).
    // (6 partners at 5 mV/ms each was a suprathreshold unitary EPSP: every
    // M/T spike fired its granule cells, 18 Hz at rest.)
    let mt: Vec<String> = mitral.iter().chain(&tufted).cloned().collect();
    let partners = 12.min(mt.len());
    for k in 0..s.granule {
        let u = tono(k, s.granule);
        let gc = f.cell(
            format!("olf.ob.granule.{k:04}"),
            "OLF:granule_GABA",
            "ob_granule",
            [0.75, 0.1 * (u * std::f64::consts::TAU).cos(), 0.1 - 0.2 * u],
            Map::new(),
        );
        for j in 0..partners {
            let m = mt[pick(0x6C, (k * 31 + j) as u64, mt.len())].clone();
            f.connect(&m, &gc, w_drive_hz(0.22, 1.0, RATE));
            f.connect(&gc, &m, w_drive_hz(-1.5, 1.0, RATE));
        }
    }
    // piriform: each pyramidal samples ~5 % of mitral cells, no topography
    let mut pir = Vec::new();
    let per_pyr = ((mitral.len() as f64 * 0.08).round() as usize).max(3);
    for k in 0..s.piriform {
        let u = tono(k, s.piriform);
        let p = f.cell(
            format!("olf.piriform.l2_pyramidal.{k:04}"),
            "OLF:piriform_pyramidal",
            "piriform",
            [0.5 - 0.4 * u, 0.55, -0.35],
            Map::new(),
        );
        for j in 0..per_pyr {
            let m = mitral[pick(0x91, (k * 17 + j) as u64, mitral.len())].clone();
            f.connect(&m, &p, w_drive_hz(10.0 / per_pyr as f64 * 2.0, 1.0, RATE));
        }
        pir.push(p);
    }
    // sparse associational recurrence and feedback inhibition
    for k in 0..s.piriform {
        for j in 0..3 {
            let t = pick(0xA5, (k * 7 + j) as u64, s.piriform);
            if t != k {
                let (a, b) = (pir[k].clone(), pir[t].clone());
                f.connect(&a, &b, w_drive_hz(1.5, 1.0, RATE));
            }
        }
    }
    for g in 0..(s.piriform / 8).max(1) {
        let fs = f.cell(
            format!("olf.piriform.fs.{g:03}"),
            "OLF:piriform_fs_GABA",
            "piriform",
            [0.4 - 0.3 * tono(g, s.piriform / 8), 0.52, -0.32],
            Map::new(),
        );
        for k in (g * 8)..((g + 1) * 8).min(s.piriform) {
            let p = pir[k].clone();
            f.connect(&p, &fs, w_drive_hz(3.0, 1.0, RATE));
        }
        for j in 0..16 {
            let p = pir[pick(0xF5, (g * 16 + j) as u64, s.piriform)].clone();
            f.connect(&fs, &p, w_drive_hz(-4.0, 1.0, RATE));
        }
    }
    // olfactory tubercle (learned value), amygdala and LEC stubs
    let mut ot = Vec::new();
    for k in 0..s.tubercle {
        let d1 = k % 3 != 2;
        let ty = if d1 {
            "OLF:tubercle_D1_msn_GABA"
        } else {
            "OLF:tubercle_D2_msn_GABA"
        };
        let c = f.cell(
            format!("olf.ot.msn.{k:03}"),
            ty,
            "olfactory_tubercle",
            [0.45, 0.25, -0.55],
            attrs(&[("receptor_class", json!(if d1 { "D1" } else { "D2" }))]),
        );
        // sub-threshold unitary inputs (raw 4.8 and 3.2, ~5-7 mV): MSNs sit
        // in a hyperpolarised down state and fire only with convergent input
        // (Wesson & Wilson 2010: OT units near silent at rest)
        for j in 0..4 {
            let t = tufted[pick(0x07, (k * 5 + j) as u64, tufted.len())].clone();
            f.connect(&t, &c, w_drive_hz(1.05, 1.0, RATE));
        }
        for j in 0..4 {
            let p = pir[pick(0x08, (k * 5 + j) as u64, pir.len())].clone();
            f.connect(&p, &c, w_drive_hz(0.7, 1.0, RATE));
        }
        ot.push(c);
    }
    for (prefix, n, ty, region, pos) in [
        (
            "olf.amygdala.cortical",
            s.amygdala,
            "OLF:amygdala_cortical",
            "cortical_amygdala",
            [0.2, 0.5, -0.6],
        ),
        (
            "olf.lec.l2",
            s.entorhinal,
            "OLF:entorhinal_l2",
            "lateral_entorhinal",
            [-0.1, 0.6, -0.5],
        ),
    ] {
        for k in 0..n {
            let c = f.cell(format!("{prefix}.{k:03}"), ty, region, pos, Map::new());
            for j in 0..4 {
                let m = mitral[pick(n as u64 ^ 0x33, (k * 9 + j) as u64, mitral.len())].clone();
                f.connect(&m, &c, w_drive_hz(4.0, 1.0, RATE));
            }
            if prefix.contains("lec") {
                for j in 0..3 {
                    let p = pir[pick(0x44, (k * 9 + j) as u64, pir.len())].clone();
                    f.connect(&p, &c, w_drive_hz(2.0, 1.0, RATE));
                }
            }
        }
    }
    // VTA dopaminergic cells: driven by the body's energy gain only
    let reward = reward_sensor(f);
    for k in 0..s.vta {
        let c = f.cell(
            format!("olf.vta.dopaminergic.{k:02}"),
            "OLF:vta_dopaminergic",
            "vta",
            [-0.4, 0.05, -0.4],
            attrs(&[("modulator", json!("dopamine"))]),
        );
        f.sense(&reward, &c, w_sensor(25.0, 1.0));
    }
    let mut p = Fragment::new();
    p.meta.insert(
        "olfaction".into(),
        json!({"family": "primate", "depth": depth.name(), "device": device, "receptor_types": s.receptor_types,
               "orns": labels.len(), "sampling": "sniff", "periphery": MODULE,
               "plastic_cells": "olf.ot.*, olf.piriform.*", "modulatory_cells": "olf.vta.dopaminergic.*"}),
    );
    f.merge(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nose_to_cortex_stages_and_glomerular_convergence() {
        let body = BodySpec::nao_plus();
        let mut f = Fragment::new();
        build_into(&mut f, &body, PathwayDepth::Core).unwrap();
        f.validate().unwrap();
        let c = f.stage_counts();
        for st in [
            "olf.ob.mitral",
            "olf.ob.tufted",
            "olf.ob.pg",
            "olf.ob.granule",
            "olf.piriform.l2_pyramidal",
            "olf.ot.msn",
            "olf.amygdala.cortical",
            "olf.lec.l2",
            "olf.vta.dopaminergic",
        ] {
            assert!(c.get(st).copied().unwrap_or(0) > 0, "missing {st}");
        }
        // every ORN of a receptor type reaches exactly its own glomerulus's mitral cell
        let m0 = "olf.ob.mitral.0000";
        let rec = f.cell_ref(m0).unwrap().attrs["receptor"]
            .as_str()
            .unwrap()
            .to_string();
        for (s, post, _) in f.sense_edges() {
            if post == m0 {
                let sp = &f.sensors.iter().find(|x| x.label == s).unwrap().spec;
                assert_eq!(sp["receptor"].as_str().unwrap(), rec);
            }
        }
        // no odour -> motor wiring
        assert!(f.motor_edges().next().is_none());
        assert!(f.has_sensor(super::super::REWARD_SENSOR));
    }
}
