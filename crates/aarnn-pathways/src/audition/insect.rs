// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Insect hearing for the hexapod, selectable per species
//! (`options["audition.insect_hearing"]`).
//!
//! **Tympanal, cricket-like** (`"tympanal"`, the default): body-side
//! pressure-difference ears and receptor neurons
//! (`aarnn_embodiment::insect_hearing::TympanalPair`). Network:
//! * ON1 (omega neuron), one per side: excited by its own ear's receptors,
//!   inhibiting the contralateral ON1 and AN1, which sharpens the left/right
//!   contrast (Wohlers & Huber 1982; Selverston, Kleindienst & Huber 1985);
//! * AN1, one per side: ascends from the receptors tuned to the calling-song
//!   carrier and copies the syllable pattern (Wohlers & Huber 1982);
//! * the brain's pulse-pattern recogniser (Schöneich, Kostarakos & Hedwig
//!   2015): AN1 drives LN2 (inhibitory) and LN3 (coincidence); LN2 drives
//!   the rebound cell LN5, whose post-inhibitory rebound arrives one
//!   syllable period later at LN3; LN3 drives the feature detector LN4,
//!   inhibited by LN2;
//! * LN4 -> the ipsilateral steering descending neuron: female crickets
//!   turn towards the conspecific song, an innate (not learned) response
//!   (Hedwig & Poulet 2004).
//!
//! **Johnston's organ, fly-like** (`"johnstons_organ"`): body-side receiver
//! on each antenna's pressure-gradient pair
//! (`aarnn_embodiment::insect_hearing::JohnstonsOrgan`, constants matched
//! to the fly-pair world). Network:
//! * JO-A/B (sound) -> AMMC B1-like projection neurons, per side
//!   (Kamikouchi et al. 2009; Azevedo & Wilson 2017), then wedge (WED)
//!   neurons comparing the two antennae (Batchelor & Wilson 2019; WED is
//!   where inter-antenna differences are combined, Patella & Wilson 2018);
//! * JO-C/E (static deflection: gravity, wind) -> AMMC A1-like neurons that
//!   compare the antennae for wind direction (Suver et al. 2019);
//! * no motor projection is seeded: what the robot does with sound is left
//!   to experience.
#![allow(clippy::needless_range_loop)]
use serde_json::{Map, json};

use aarnn_embodiment::insect_hearing::{JoZone, JohnstonsOrgan, TympanalPair};

use super::{periphery_sensor, side_name, side_tag};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
use crate::framework::{BodySpec, MicRole, PathwayDepth, Selection};
use crate::hubs;

pub const TYMPANAL_MODULE: &str = "aarnn_embodiment::insect_hearing::TympanalPair";
pub const JO_MODULE: &str = "aarnn_embodiment::insect_hearing::JohnstonsOrgan";
pub const OPTION: &str = "audition.insect_hearing";
const RATE: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsectHearing {
    Tympanal,
    JohnstonsOrgan,
}

impl InsectHearing {
    pub fn from_selection(sel: &Selection) -> Self {
        match sel.options.get(OPTION).and_then(|v| v.as_str()) {
            Some("johnstons_organ") => Self::JohnstonsOrgan,
            _ => Self::Tympanal,
        }
    }
}

/// Receptors per ear at each depth.
pub fn tympanal_receptors(depth: PathwayDepth) -> usize {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => 9,
        PathwayDepth::Standard => 24,
        PathwayDepth::Detailed => 60,
    }
}

/// JO members per zone (A, B, C, D, E) at each depth. The fly-pair
/// contract uses (2, 2, 2, 1, 2); a real antenna has ~480 JO neurons.
pub fn jo_members(depth: PathwayDepth) -> [usize; 5] {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => [2, 2, 2, 1, 2],
        PathwayDepth::Standard => [8, 8, 6, 4, 6],
        PathwayDepth::Detailed => [40, 40, 30, 20, 30],
    }
}

/// Body-side tympanal ears for this body (device = tympanum mic pair name).
pub fn tympanal_pair(body: &BodySpec, depth: PathwayDepth) -> Result<TympanalPair, String> {
    let t: Vec<_> = body
        .mics
        .iter()
        .filter(|m| m.role == MicRole::Tympanum)
        .collect();
    if t.len() != 2 {
        return Err("tympanal hearing needs two tympanum microphones".into());
    }
    Ok(TympanalPair::cricket(
        "hex_tympanum",
        16_000.0,
        tympanal_receptors(depth),
        3,
    ))
}

/// Body-side Johnston's organs, one per antenna: (device, front mic, back mic).
pub fn johnstons_organs(
    body: &BodySpec,
    depth: PathwayDepth,
) -> Result<Vec<(JohnstonsOrgan, String, String)>, String> {
    let mut out = Vec::new();
    for side in ["left", "right"] {
        let front = body
            .mics
            .iter()
            .find(|m| m.role == MicRole::AntennaFront && m.name.contains(side))
            .ok_or("JO needs an antenna gradient pair per side")?;
        let back = body
            .mics
            .iter()
            .find(|m| m.role == MicRole::AntennaBack && m.name.contains(side))
            .ok_or("JO needs an antenna gradient pair per side")?;
        let d: f64 = (0..3)
            .map(|k| (front.mount_m[k] - back.mount_m[k]).powi(2))
            .sum::<f64>()
            .sqrt();
        let device = format!("hex_antenna_{}", &side[..1]);
        let jo = JohnstonsOrgan::new(
            &device,
            16_000.0,
            d,
            jo_members(depth),
            if side == "left" { 11 } else { 12 },
        );
        out.push((jo, front.name.clone(), back.name.clone()));
    }
    Ok(out)
}

pub fn build_into(f: &mut Fragment, body: &BodySpec, sel: &Selection) -> Result<(), String> {
    match InsectHearing::from_selection(sel) {
        InsectHearing::Tympanal => build_tympanal(f, body, sel.depth),
        InsectHearing::JohnstonsOrgan => build_jo(f, body, sel.depth),
    }
}

fn build_tympanal(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let ears = tympanal_pair(body, depth)?;
    let dn = hubs::insect_centre(f);
    f.ty("AUD:ON1_GABA", spiking("FS", 0.0));
    f.ty("AUD:AN1", spiking("RS", 0.0));
    f.ty("AUD:LN2_GABA", spiking("FS", 0.0));
    f.ty("AUD:LN3", spiking("RS", 0.0));
    f.ty("AUD:LN4", spiking("RS", 0.0));
    f.ty("AUD:LN5_rebound", spiking("TC", 0.0));
    let per = ears.receptors.len() / 2;
    let mut on1 = Vec::new();
    let mut an1 = Vec::new();
    for s in 0..2 {
        let y = if s == 0 { 0.3 } else { -0.3 };
        let tag = side_tag(s);
        let side = attrs(&[("side", json!(side_name(s)))]);
        on1.push(f.cell(
            format!("aud.tg.ON1.{tag}"),
            "AUD:ON1_GABA",
            "prothoracic_ganglion",
            [-0.3, y * 0.5, -0.9],
            side.clone(),
        ));
        an1.push(f.cell(
            format!("aud.tg.AN1.{tag}"),
            "AUD:AN1",
            "prothoracic_ganglion",
            [-0.3, y, -0.85],
            side,
        ));
    }
    for s in 0..2 {
        for (k, (label, side, cf, thr)) in ears.receptors.iter().enumerate() {
            if *side != s {
                continue;
            }
            let mut spec = Map::new();
            spec.insert("side".into(), json!(side_name(s)));
            spec.insert("cf_hz".into(), json!(cf));
            spec.insert("threshold_db_spl".into(), json!(thr));
            spec.insert("index".into(), json!(k % per));
            let sn = periphery_sensor(f, label, "audition", TYMPANAL_MODULE, spec);
            // ON1 takes every receptor; AN1 those near the carrier
            f.sense(&sn, &on1[s], w_sensor(10.0 / per as f64 * 3.0, 1.0));
            let near = (cf / ears.carrier_hz).log2().abs() < 0.3;
            if near {
                f.sense(&sn, &an1[s], w_sensor(14.0 / per as f64 * 3.0, 1.0));
            }
        }
        // contralateral inhibition by ON1
        let (o, a, oc) = (on1[s].clone(), an1[1 - s].clone(), on1[1 - s].clone());
        f.connect(&o, &a, w_drive_hz(-10.0, 1.0, RATE));
        f.connect(&o, &oc, w_drive_hz(-6.0, 1.0, RATE));
    }
    // brain: pulse-pattern recogniser per side, LN4 -> ipsilateral steering
    for s in 0..2 {
        let y = if s == 0 { 0.25 } else { -0.25 };
        let tag = side_tag(s);
        let side = attrs(&[("side", json!(side_name(s)))]);
        let ln2 = f.cell(
            format!("aud.brain.LN2.{tag}"),
            "AUD:LN2_GABA",
            "protocerebrum",
            [0.0, y, 0.1],
            side.clone(),
        );
        let ln3 = f.cell(
            format!("aud.brain.LN3.{tag}"),
            "AUD:LN3",
            "protocerebrum",
            [0.02, y, 0.12],
            side.clone(),
        );
        let ln4 = f.cell(
            format!("aud.brain.LN4.{tag}"),
            "AUD:LN4",
            "protocerebrum",
            [0.04, y, 0.14],
            side.clone(),
        );
        let ln5 = f.cell(
            format!("aud.brain.LN5.{tag}"),
            "AUD:LN5_rebound",
            "protocerebrum",
            [0.0, y, 0.16],
            side,
        );
        let a = an1[s].clone();
        f.connect(&a, &ln2, w_drive_hz(12.0, 1.0, RATE));
        f.connect(&a, &ln3, w_drive_hz(7.0, 1.0, RATE));
        f.connect(&ln2, &ln5, w_drive_hz(-12.0, 1.0, RATE));
        f.connect(&ln5, &ln3, w_drive_hz(7.0, 1.0, RATE));
        f.connect(&ln3, &ln4, w_drive_hz(12.0, 1.0, RATE));
        f.connect(&ln2, &ln4, w_drive_hz(-4.0, 1.0, RATE));
        // innate phonotaxis: turn towards the side that hears the song
        f.connect(&ln4, &dn.steer[s], w_drive_hz(10.0, 1.0, RATE));
        f.connect(&ln4, &dn.approach[s], w_drive_hz(4.0, 1.0, RATE));
    }
    note(f, "tympanal", depth, ears.receptors.len());
    Ok(())
}

fn build_jo(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let organs = johnstons_organs(body, depth)?;
    f.ty("AUD:AMMC_B1", spiking("RS", 0.0));
    f.ty("AUD:AMMC_A1", spiking("RS", 0.0));
    f.ty("AUD:WED", spiking("RS", 0.0));
    f.ty("AUD:WED_inh_GABA", spiking("FS", 0.0));
    let n_b1 = match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => 2,
        PathwayDepth::Standard => 4,
        PathwayDepth::Detailed => 8,
    };
    let mut b1 = [Vec::new(), Vec::new()];
    let mut a1 = Vec::new();
    let mut total = 0;
    for (s, (jo, ..)) in organs.iter().enumerate() {
        let y = if s == 0 { 0.35 } else { -0.35 };
        let tag = side_tag(s);
        for k in 0..n_b1 {
            b1[s].push(f.cell(
                format!("aud.ammc.B1.{tag}{k}"),
                "AUD:AMMC_B1",
                "ammc",
                [0.3, y, -0.1 - 0.03 * k as f64],
                attrs(&[("side", json!(side_name(s)))]),
            ));
        }
        a1.push(f.cell(
            format!("aud.ammc.A1.{tag}"),
            "AUD:AMMC_A1",
            "ammc",
            [0.32, y, -0.05],
            attrs(&[("side", json!(side_name(s)))]),
        ));
        for n in &jo.neurons {
            let mut spec = Map::new();
            spec.insert("side".into(), json!(side_name(s)));
            spec.insert("zone".into(), json!(n.zone.label()));
            spec.insert("member".into(), json!(n.member));
            spec.insert("push".into(), json!(n.push));
            let sn = periphery_sensor(f, &n.label, "audition", JO_MODULE, spec);
            total += 1;
            match n.zone {
                JoZone::A | JoZone::B | JoZone::D => {
                    // B1 cells mix A and B input; member parity spreads them
                    let k = (n.member + if n.zone == JoZone::B { 1 } else { 0 }) % n_b1;
                    f.sense(&sn, &b1[s][k], w_sensor(12.0, 1.0));
                }
                JoZone::C | JoZone::E => {
                    // A1 compares the antennae: push on this side, pull on the other
                    let sign = if n.zone == JoZone::E { 1.0 } else { -0.6 };
                    f.sense(&sn, &a1[s], w_sensor(10.0 * sign, 1.0));
                }
            }
        }
    }
    // WED: inter-antenna comparison, excited ipsilaterally, inhibited by
    // the contralateral side through a GABAergic cell
    for s in 0..2 {
        let y = if s == 0 { 0.4 } else { -0.4 };
        let tag = side_tag(s);
        let w = f.cell(
            format!("aud.wed.WED.{tag}"),
            "AUD:WED",
            "wedge",
            [0.2, y, 0.0],
            attrs(&[("side", json!(side_name(s)))]),
        );
        let i = f.cell(
            format!("aud.wed.inh.{tag}"),
            "AUD:WED_inh_GABA",
            "wedge",
            [0.18, y * 0.8, 0.02],
            attrs(&[("side", json!(side_name(s)))]),
        );
        for c in b1[s].clone() {
            f.connect(&c, &w, w_drive_hz(8.0, 1.0, RATE));
        }
        for c in b1[1 - s].clone() {
            f.connect(&c, &i, w_drive_hz(8.0, 1.0, RATE));
        }
        f.connect(&i, &w, w_drive_hz(-8.0, 1.0, RATE));
    }
    note(f, "johnstons_organ", depth, total);
    Ok(())
}

fn note(f: &mut Fragment, kind: &str, depth: PathwayDepth, receptors: usize) {
    let mut p = Fragment::new();
    p.meta.insert(
        "audition".into(),
        json!({"family": "insect", "hearing": kind, "depth": depth.name(), "receptors": receptors}),
    );
    let _ = f.merge(p);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::{Biomimicry, BodySpec, PathwayKind};
    use std::collections::BTreeMap;

    fn sel(depth: PathwayDepth, hearing: &str) -> Selection {
        let mut options = BTreeMap::new();
        options.insert(OPTION.to_string(), json!(hearing));
        Selection {
            biomimicry: Biomimicry::Insect,
            depth,
            pathways: vec![PathwayKind::Audition],
            options,
        }
    }

    #[test]
    fn tympanal_and_jo_pathways_build() {
        let body = BodySpec::hexapod_plus();
        let mut f = Fragment::new();
        build_into(&mut f, &body, &sel(PathwayDepth::Core, "tympanal")).unwrap();
        f.validate().unwrap();
        let c = f.stage_counts();
        for st in [
            "aud.tg.ON1",
            "aud.tg.AN1",
            "aud.brain.LN2",
            "aud.brain.LN3",
            "aud.brain.LN4",
            "aud.brain.LN5",
        ] {
            assert_eq!(c.get(st), Some(&2), "{st}");
        }
        assert!(f.syn_weight("aud.brain.LN4.l", "loco.dn.DNa02.l").unwrap() > 0.0);
        assert!(f.syn_weight("aud.brain.LN4.l", "loco.dn.DNa02.r").is_none());
        let mut g = Fragment::new();
        build_into(&mut g, &body, &sel(PathwayDepth::Core, "johnstons_organ")).unwrap();
        g.validate().unwrap();
        assert_eq!(g.sensors.len(), 2 * 9);
        assert!(g.stage_counts()["aud.ammc.B1"] == 4 && g.stage_counts()["aud.wed.WED"] == 2);
        // JO has no seeded motor projection
        assert!(
            !g.syn_edges()
                .any(|(a, b, _)| a.starts_with("aud.") && b.starts_with("loco."))
        );
    }
}
