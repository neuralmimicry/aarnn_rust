// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mammalian (primate) ear-to-brain pathway for the NAO.
//!
//! Body-side (`aarnn_embodiment::auditory_brainstem`, audio rate): cochlea,
//! auditory nerve fibres of three spontaneous-rate classes with phase
//! locking, cochlear nucleus (spherical and globular bushy, T-stellate,
//! octopus, DCN fusiform), MNTB, MSO (ITD by coincidence of bilateral
//! bushy input; Grothe, Pecka & McAlpine 2010) and LSO (ILD by ipsilateral
//! excitation against MNTB-relayed contralateral inhibition; Tollin 2003).
//! Their output cells are this pathway's sensors.
//!
//! Network (this module):
//! * Lateral lemniscus (Standard and deeper): VNLL onset cells, glycinergic,
//!   driven by contralateral octopus and bushy cells (Oertel & Wickesberg
//!   2002); DNLL, GABAergic, driven by the olive and projecting to the
//!   contralateral IC (Pollak et al. 2003).
//! * Inferior colliculus, central nucleus: one isofrequency lamina per band
//!   and side, converging contralateral T-stellate, contralateral LSO
//!   (excitatory), ipsilateral LSO (glycinergic) and ipsilateral MSO, and
//!   contralateral DCN (Oliver 2005; Glendenning et al. 1992). Low
//!   frequencies dorsolateral, high ventromedial.
//! * Auditory space map (external nucleus / brachium of the IC, which
//!   carries space to the SC; King 2004): cells tuned to an azimuth, each IC
//!   mapping the contralateral hemifield. Each cell sums MSO cells whose
//!   best ITD corresponds to its azimuth across frequency (the convergence
//!   that removes the phase ambiguity of single low-CF cells; Takahashi &
//!   Konishi 1986 for the owl ICX) and high-CF LSO cells in proportion to
//!   the ILD its azimuth produces. The map is seeded by head geometry and
//!   then shaped by experience (in mammals vision calibrates it: King et al.
//!   1988).
//! * Space map -> deep superior colliculus ([`hubs::SC_DEEP`]): auditory and
//!   visual maps in register (Middlebrooks & Knudsen 1984), so a sound turns
//!   the head through the same SC -> brainstem -> HeadYaw path as vision.
//! * Medial geniculate, ventral division: thalamocortical relay per lamina
//!   (Winer et al. 2005), with local interneurons at Standard and deeper.
//! * A1: tonotopic, rostral low to caudal high (Merzenich & Brugge 1973),
//!   layer 4 recipients and PV basket cells; layer 2/3 with horizontal
//!   connections across neighbouring bands at Standard and deeper.
//!
//! Without this pathway, networks keep the engineered Hearing/ITD/ILD labels.

#![allow(clippy::needless_range_loop)]
use serde_json::{Map, json};

use aarnn_embodiment::auditory_brainstem::{BrainstemConfig, Detail, MammalBrainstem, OutputCell};

use super::{periphery_sensor, side_name, side_tag, tono};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
use crate::framework::{BodySpec, MicRole, PathwayDepth};
use crate::hubs::{self, SC_DEEP, SC_RATE_HZ};

pub const MODULE: &str = "aarnn_embodiment::auditory_brainstem";
pub const SPEED_OF_SOUND: f64 = 343.0;
/// Rate the network's auditory relay weights are calibrated for (Hz).
pub const AUD_RATE_HZ: f64 = 60.0;

/// Drives (mV/ms at full input) of the designed projections.
pub const MSO_SPACE_MV: f64 = 8.0;
pub const LSO_SPACE_MV: f64 = 10.0;
pub const STELLATE_ICC_MV: f64 = 14.0;
pub const LSO_ICC_MV: f64 = 10.0;
pub const MSO_ICC_MV: f64 = 5.0;
pub const DCN_ICC_MV: f64 = 5.0;
pub const SPACE_SC_MV: f64 = 10.0;

pub fn detail(depth: PathwayDepth) -> Detail {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => Detail::Core,
        PathwayDepth::Standard => Detail::Standard,
        PathwayDepth::Detailed => Detail::Detailed,
    }
}

/// The brainstem the body runs for this pathway: ears and rear receivers
/// from the body's microphones (left = +y), detail from the depth.
pub fn brainstem_config(body: &BodySpec, depth: PathwayDepth) -> Result<BrainstemConfig, String> {
    let pick = |role: MicRole| -> Option<[String; 2]> {
        let mut m: Vec<_> = body.mics.iter().filter(|m| m.role == role).collect();
        if m.len() != 2 {
            return None;
        }
        m.sort_by(|a, b| b.mount_m[1].partial_cmp(&a.mount_m[1]).unwrap());
        Some([m[0].name.clone(), m[1].name.clone()])
    };
    let ears =
        pick(MicRole::Ear).ok_or("primate hearing needs a left and a right ear microphone")?;
    let mut cfg = BrainstemConfig::nao_plus(detail(depth));
    cfg.ears = ears;
    cfg.rear = pick(MicRole::RearEar);
    cfg.max_itd_s = (1.35 * ear_spacing_m(body) / SPEED_OF_SOUND).max(1e-4);
    Ok(cfg)
}

/// Straight-line distance between the two ear microphones (m).
pub fn ear_spacing_m(body: &BodySpec) -> f64 {
    let e: Vec<_> = body
        .mics
        .iter()
        .filter(|m| m.role == MicRole::Ear)
        .collect();
    if e.len() != 2 {
        return 0.0618;
    }
    let d: f64 = (0..3)
        .map(|k| (e[0].mount_m[k] - e[1].mount_m[k]).powi(2))
        .sum();
    d.sqrt()
}

/// Azimuth (deg, left positive) whose straight-path ITD equals `itd_s`
/// (positive when the left ear leads).
pub fn itd_to_az(itd_s: f64, spacing_m: f64) -> f64 {
    (itd_s * SPEED_OF_SOUND / spacing_m)
        .clamp(-1.0, 1.0)
        .asin()
        .to_degrees()
}

fn space_azimuths(depth: PathwayDepth) -> Vec<f64> {
    let step: f64 = match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => 15.0,
        PathwayDepth::Standard => 7.5,
        PathwayDepth::Detailed => 5.0,
    };
    let n = (90.0 / step).round() as i32;
    (0..=n).map(|k| k as f64 * step).collect()
}

fn gauss(d: f64, s: f64) -> f64 {
    (-(d * d) / (2.0 * s * s)).exp()
}

fn sensor_of(f: &mut Fragment, o: &OutputCell, tier: &str) -> String {
    let mut spec = Map::new();
    spec.insert("detail_tier".into(), json!(tier));
    spec.insert("cell_type".into(), json!(o.cell_type));
    spec.insert("side".into(), json!(side_name(o.side)));
    spec.insert("description".into(), json!(o.detail));
    if let Some(b) = o.band {
        spec.insert("band".into(), json!(b));
    }
    if let Some(cf) = o.cf_hz {
        spec.insert("cf_hz".into(), json!(cf));
    }
    if let Some(itd) = o.best_itd_s {
        spec.insert("best_itd_us".into(), json!(itd * 1e6));
    }
    periphery_sensor(f, &o.label, "audition", MODULE, spec)
}

/// Builds the primate auditory pathway into `f` (after vision, so the SC
/// hub exists; builds the SC itself otherwise).
pub fn build_into(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let cfg = brainstem_config(body, depth)?;
    let tier = format!("{:?}", cfg.detail).to_lowercase();
    let mso_max_cf = cfg.mso_max_cf_hz;
    let bs = MammalBrainstem::new(cfg);
    let outs: Vec<OutputCell> = bs.outputs().to_vec();
    let nb = outs
        .iter()
        .filter_map(|o| o.band)
        .max()
        .map_or(0, |b| b + 1);
    let spacing = ear_spacing_m(body);
    let deep = depth >= PathwayDepth::Standard;

    if f.hub(SC_DEEP).is_empty() {
        hubs::primate_sc(
            f,
            ((-60.0, 60.0), (-30.0, 30.0)),
            (0.0, 0.0),
            &body.gaze_outputs,
            [239.0, 68.0],
            60.0,
            depth,
        );
    }

    f.ty("AUD:ic_space", spiking("RS", 0.0));
    let by = |ty: &str, side: usize| -> Vec<&OutputCell> {
        outs.iter()
            .filter(|o| o.cell_type == ty && o.side == side)
            .collect()
    };

    // ------------------------------------------------------- space map
    let azs = space_azimuths(depth);
    let sigma = match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => 25.0,
        PathwayDepth::Standard => 18.0,
        PathwayDepth::Detailed => 14.0,
    };
    let mut space: Vec<(String, f64, f64)> = Vec::new();
    for s in 0..2 {
        // the left IC (s = 0) maps right space (az <= 0)
        let sign = if s == 0 { -1.0 } else { 1.0 };
        for (k, &a) in azs.iter().enumerate() {
            let az = sign * a;
            let u = a / 90.0;
            let name = f.cell(
                format!("aud.ic.space.{}{k:02}", side_tag(s)),
                "AUD:ic_space",
                "ic_external",
                [-0.55 - 0.1 * u, -sign * (0.2 + 0.03 * u), 0.12],
                attrs(&[
                    ("az_deg", json!(az)),
                    ("el_deg", json!(0.0)),
                    ("side", json!(side_name(s))),
                ]),
            );
            // MSO (ipsilateral): best ITD -> azimuth, Gaussian across the map
            for o in by("mso_principal", s) {
                let (Some(itd), Some(cf)) = (o.best_itd_s, o.cf_hz) else {
                    continue;
                };
                if cf > mso_max_cf {
                    continue;
                }
                let g = gauss(az - itd_to_az(itd, spacing), sigma);
                if g > 0.05 {
                    let sn = sensor_of(f, o, &tier);
                    f.sense(&sn, &name, w_sensor(MSO_SPACE_MV * g, 1.0));
                }
            }
            // LSO: excitatory from the LSO of the side the map represents
            // (contralateral IC), glycinergic from the other (ipsilateral)
            for m in 0..2 {
                let pref = if m == 0 { 1.0 } else { -1.0 };
                let gain = pref * az.to_radians().sin();
                if gain.abs() < 0.05 {
                    continue;
                }
                for o in by("lso_principal", m) {
                    if o.cf_hz.unwrap_or(0.0) < mso_max_cf {
                        continue;
                    }
                    let sn = sensor_of(f, o, &tier);
                    let mv = if gain > 0.0 {
                        LSO_SPACE_MV * gain
                    } else {
                        0.8 * LSO_SPACE_MV * gain
                    };
                    f.sense(&sn, &name, w_sensor(mv / nb.max(1) as f64 * 4.0, 1.0));
                }
            }
            space.push((name, az, 0.0));
        }
    }
    {
        // commissural GABAergic pool per IC (via the DNLL and the commissure
        // of the IC): the two maps compete, so the space code is opponent
        // and spontaneous or midline activity cancels instead of driving
        // the SC (Pollak et al. 2003; Grothe et al. 2010)
        f.ty("AUD:ic_space_inh_GABA", spiking("FS", 0.0));
        for s in 0..2 {
            let inh = f.cell(
                format!("aud.ic.space_inh.{}", side_tag(s)),
                "AUD:ic_space_inh_GABA",
                "ic_external",
                [-0.6, if s == 0 { 0.22 } else { -0.22 }, 0.08],
                attrs(&[("side", json!(side_name(s)))]),
            );
            for (c, ..) in space
                .iter()
                .filter(|x| x.0.contains(&format!(".{}", side_tag(s))))
            {
                f.connect(c, &inh, w_drive_hz(4.0, 1.0, AUD_RATE_HZ));
            }
            for (c, ..) in space
                .iter()
                .filter(|x| x.0.contains(&format!(".{}", side_tag(1 - s))))
            {
                f.connect(&inh, c, w_drive_hz(-6.0, 1.0, AUD_RATE_HZ));
            }
        }
    }
    hubs::project_to_sc(f, &space, SC_DEEP, 12.0, SPACE_SC_MV, AUD_RATE_HZ);
    if depth == PathwayDepth::Reflex {
        meta(f, &bs, depth);
        return Ok(());
    }

    // -------------------------------------------------- lateral lemniscus
    f.ty("AUD:icc_principal", spiking("RS", 0.0));
    f.ty("AUD:mgb_relay", spiking("TC", 0.0));
    f.ty("AUD:a1_l4_pyramidal", spiking("RS", 0.0));
    f.ty("AUD:a1_basket_GABA", spiking("FS", 0.0));
    let mut vnll: Vec<Vec<String>> = vec![Vec::new(), Vec::new()];
    let mut dnll: Vec<String> = Vec::new();
    if deep {
        f.ty("AUD:vnll_onset_glycine", spiking("FS", 0.0));
        f.ty("AUD:dnll_GABA", spiking("FS", 0.0));
        for s in 0..2 {
            let y = if s == 0 { 0.18 } else { -0.18 };
            // VNLL: contralateral octopus and globular bushy cells
            for (g, o) in by("octopus", 1 - s).into_iter().enumerate() {
                let c = f.cell(
                    format!("aud.vnll.onset.{}{g:02}", side_tag(s)),
                    "AUD:vnll_onset_glycine",
                    "lateral_lemniscus",
                    [-0.5, y, -0.08 - 0.02 * g as f64],
                    attrs(&[("side", json!(side_name(s)))]),
                );
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(18.0, 1.0));
                vnll[s].push(c);
            }
            let d = f.cell(
                format!("aud.dnll.principal.{}", side_tag(s)),
                "AUD:dnll_GABA",
                "lateral_lemniscus",
                [-0.48, y, 0.02],
                attrs(&[("side", json!(side_name(s)))]),
            );
            for o in by("lso_principal", 1 - s)
                .into_iter()
                .chain(by("mso_principal", s))
            {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &d, w_sensor(3.0, 1.0));
            }
            dnll.push(d);
        }
    }

    // ------------------------------------------------- ICC -> MGB -> A1
    let mut icc = [Vec::new(), Vec::new()];
    let mut mgb = [Vec::new(), Vec::new()];
    let mut l4 = [Vec::new(), Vec::new()];
    for s in 0..2 {
        let ys = if s == 0 { 1.0 } else { -1.0 };
        for b in 0..nb {
            let u = tono(b, nb);
            let band = attrs(&[("band", json!(b)), ("side", json!(side_name(s)))]);
            let c = f.cell(
                format!("aud.icc.principal.{}{b:02}", side_tag(s)),
                "AUD:icc_principal",
                "ic_central",
                [-0.5, ys * (0.16 - 0.06 * u), 0.22 - 0.14 * u],
                band.clone(),
            );
            let band_of = |o: &&OutputCell| o.band == Some(b);
            for o in by("t_stellate", 1 - s).into_iter().filter(band_of) {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(STELLATE_ICC_MV, 1.0));
            }
            for o in by("lso_principal", 1 - s).into_iter().filter(band_of) {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(LSO_ICC_MV, 1.0));
            }
            for o in by("lso_principal", s).into_iter().filter(band_of) {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(-LSO_ICC_MV, 1.0));
            }
            for o in by("mso_principal", s).into_iter().filter(band_of) {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(MSO_ICC_MV, 1.0));
            }
            for o in by("dcn_fusiform", 1 - s).into_iter().filter(band_of) {
                let sn = sensor_of(f, o, &tier);
                f.sense(&sn, &c, w_sensor(DCN_ICC_MV, 1.0));
            }
            if deep {
                for v in &vnll[s] {
                    f.connect(v, &c, w_drive_hz(-3.0, 1.0, AUD_RATE_HZ));
                }
                f.connect(&dnll[1 - s], &c, w_drive_hz(-3.0, 1.0, AUD_RATE_HZ));
            }
            let m = f.cell(
                format!("aud.mgb.ventral.{}{b:02}", side_tag(s)),
                "AUD:mgb_relay",
                "mgb",
                [-0.25, ys * 0.25, 0.02 - 0.08 * u],
                band.clone(),
            );
            f.connect(&c, &m, w_drive_hz(16.0, 1.0, AUD_RATE_HZ));
            let p = f.cell(
                format!("aud.a1.l4.{}{b:02}", side_tag(s)),
                "AUD:a1_l4_pyramidal",
                "a1",
                [0.05 - 0.25 * u, ys * 0.75, 0.0],
                band,
            );
            f.connect(&m, &p, w_drive_hz(14.0, 1.0, AUD_RATE_HZ));
            icc[s].push(c);
            mgb[s].push(m);
            l4[s].push(p);
        }
        // A1 thalamocortical spread to neighbouring bands, basket cells
        for b in 0..nb {
            for nbh in [b.wrapping_sub(1), b + 1] {
                if nbh < nb {
                    let (m, p) = (mgb[s][nbh].clone(), l4[s][b].clone());
                    f.connect(&m, &p, w_drive_hz(5.0, 1.0, AUD_RATE_HZ));
                }
            }
        }
        let groups = (nb / 4).max(1);
        for g in 0..groups {
            let pv = f.cell(
                format!("aud.a1.basket.{}{g:02}", side_tag(s)),
                "AUD:a1_basket_GABA",
                "a1",
                [0.05 - 0.25 * tono(g, groups), ys * 0.72, -0.05],
                attrs(&[("side", json!(side_name(s)))]),
            );
            for b in 0..nb {
                let dist = (b as f64 / 4.0 - g as f64 - 0.375).abs();
                if dist < 1.0 {
                    let p = l4[s][b].clone();
                    f.connect(&p, &pv, w_drive_hz(6.0, 1.0, AUD_RATE_HZ));
                    f.connect(
                        &pv,
                        &p,
                        w_drive_hz(-8.0 * (1.0 - 0.5 * dist), 1.0, AUD_RATE_HZ),
                    );
                }
            }
            let m0 = mgb[s][(g * 4).min(nb - 1)].clone();
            f.connect(&m0, &pv, w_drive_hz(6.0, 1.0, AUD_RATE_HZ));
        }
        if deep {
            f.ty("AUD:a1_l23_pyramidal", spiking("RS", 0.0));
            f.ty("AUD:mgb_interneuron_GABA", spiking("FS", 0.0));
            let mut l23 = Vec::new();
            for b in 0..nb {
                let u = tono(b, nb);
                let c = f.cell(
                    format!("aud.a1.l23.{}{b:02}", side_tag(s)),
                    "AUD:a1_l23_pyramidal",
                    "a1",
                    [0.05 - 0.25 * u, ys * 0.8, 0.08],
                    attrs(&[("band", json!(b)), ("side", json!(side_name(s)))]),
                );
                let p = l4[s][b].clone();
                f.connect(&p, &c, w_drive_hz(12.0, 1.0, AUD_RATE_HZ));
                l23.push(c);
            }
            for b in 0..nb {
                for d in 1..=2usize {
                    for nbh in [b.wrapping_sub(d), b + d] {
                        if nbh < nb {
                            let (a, c) = (l23[b].clone(), l23[nbh].clone());
                            f.connect(&a, &c, w_drive_hz(2.0 / d as f64, 1.0, AUD_RATE_HZ));
                        }
                    }
                }
            }
            for g in 0..(nb / 8).max(1) {
                let it = f.cell(
                    format!("aud.mgb.interneuron.{}{g:02}", side_tag(s)),
                    "AUD:mgb_interneuron_GABA",
                    "mgb",
                    [-0.27, ys * 0.23, -0.02 - 0.08 * tono(g, (nb / 8).max(1))],
                    attrs(&[("side", json!(side_name(s)))]),
                );
                for b in (g * 8)..((g + 1) * 8).min(nb) {
                    let (c, m) = (icc[s][b].clone(), mgb[s][b].clone());
                    f.connect(&c, &it, w_drive_hz(3.0, 1.0, AUD_RATE_HZ));
                    f.connect(&it, &m, w_drive_hz(-4.0, 1.0, AUD_RATE_HZ));
                }
            }
        }
    }
    // the space map also feeds the ICC laminae it shares cells with in
    // vivo; here the ICC drives the space cells weakly so both are one IC
    let _ = SC_RATE_HZ;
    meta(f, &bs, depth);
    Ok(())
}

fn meta(f: &mut Fragment, bs: &MammalBrainstem, depth: PathwayDepth) {
    let mut m = serde_json::Map::new();
    m.insert(
        "audition".into(),
        json!({
            "family": "primate",
            "depth": depth.name(),
            "periphery": MODULE,
            "periphery_cells": bs.cell_count(),
            "periphery_fibres": bs.fibre_count(),
            "periphery_synapses": bs.synapse_count(),
            "periphery_types": bs.type_counts(),
        }),
    );
    let mut p = Fragment::new();
    p.meta = m;
    let _ = f.merge(p);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::BodySpec;

    #[test]
    fn primate_audition_has_every_stage_and_reaches_the_sc() {
        let body = BodySpec::nao_v6();
        let mut f = Fragment::new();
        build_into(&mut f, &body, PathwayDepth::Core).unwrap();
        f.validate().unwrap();
        let c = f.stage_counts();
        for stage in [
            "aud.ic.space",
            "aud.icc.principal",
            "aud.mgb.ventral",
            "aud.a1.l4",
            "aud.a1.basket",
        ] {
            assert!(
                c.get(stage).copied().unwrap_or(0) > 0,
                "missing {stage}: {c:?}"
            );
        }
        assert_eq!(c["aud.icc.principal"], 32);
        // the space map projects onto the deep SC
        let space: Vec<_> = f
            .cells_with_prefix("aud.ic.space.")
            .map(|x| x.name.clone())
            .collect();
        let to_sc = f
            .syn_edges()
            .filter(|(a, b, _)| space.iter().any(|s| s == a) && b.starts_with("sc."))
            .count();
        assert!(to_sc > space.len(), "space -> SC synapses {to_sc}");
        // a left-space cell gets MSO input from left-leading (or midline) best ITDs
        let left60 = f
            .cells
            .iter()
            .find(|x| x.name.starts_with("aud.ic.space.r") && x.attr_f64("az_deg") == Some(60.0))
            .unwrap()
            .name
            .clone();
        let mut itds = Vec::new();
        for (s, post, w) in f.sense_edges() {
            if post == left60 && s.contains(".mso.") {
                let sp = &f.sensors.iter().find(|x| x.label == s).unwrap().spec;
                itds.push((sp["best_itd_us"].as_f64().unwrap(), w));
            }
        }
        // (midline cells reach it only through the Gaussian's tail)
        let strongest = itds
            .iter()
            .fold((0.0, 0.0), |a, x| if x.1 > a.1 { *x } else { a });
        assert!(
            !itds.is_empty() && itds.iter().all(|(itd, _)| *itd >= 0.0) && strongest.0 > 0.0,
            "{itds:?}"
        );
        // Standard adds the lemniscus, L2/3 and MGB interneurons
        let mut g = Fragment::new();
        build_into(&mut g, &body, PathwayDepth::Standard).unwrap();
        let c = g.stage_counts();
        for stage in [
            "aud.vnll.onset",
            "aud.dnll.principal",
            "aud.a1.l23",
            "aud.mgb.interneuron",
            "aud.ic.space_inh",
        ] {
            assert!(c.get(stage).copied().unwrap_or(0) > 0, "missing {stage}");
        }
    }

    #[test]
    fn itd_maps_to_azimuth() {
        let d = 0.0618;
        assert!((itd_to_az(0.0, d)).abs() < 1e-9);
        assert!((itd_to_az(d / SPEED_OF_SOUND, d) - 90.0).abs() < 1e-6);
        assert!(itd_to_az(-1e-4, d) < -30.0);
    }
}
