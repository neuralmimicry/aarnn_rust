// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hexapod front sonars (see [`super`]): a cross-species echo-delay graft
//! (default) or a moth-like tympanal ultrasound sense.
//!
//! Both seed only the avoidance reflexes insects have for looming or touched
//! obstacles: a near object drives backing (as looming drives the giant
//! fibre and MDNs; Card & Dickinson 2008, Bidaye et al. 2014), an object on
//! one side drives turning away from it (antennal touch avoidance in
//! cockroaches, Baba et al. 2010; negative phonotaxis to ultrasound in moths
//! and crickets, Roeder 1967, Nolen & Hoy 1984). No controller rule or
//! distance threshold exists: what the robot does follows from the cells.
use serde_json::{Map, json};

use super::{OPTION, TYMPANAL_MODULE, echo_net, head_for, sensor_of};
use crate::audition::{periphery_sensor, side_name, side_tag};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
#[cfg(test)]
use crate::framework::PathwayDepth;
use crate::framework::{BodySpec, Selection};
use crate::hubs;

const RATE: f64 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SonarMode {
    EchoDelayGraft,
    TympanalDetect,
}

impl SonarMode {
    pub fn from_selection(sel: &Selection) -> Self {
        match sel.options.get(OPTION).and_then(|v| v.as_str()) {
            Some("tympanal_detect") => Self::TympanalDetect,
            _ => Self::EchoDelayGraft,
        }
    }
}

pub fn build_into(f: &mut Fragment, body: &BodySpec, sel: &Selection) -> Result<(), String> {
    let head = head_for(body.sonar.as_deref().ok_or("no sonar")?).ok_or("unknown sonar head")?;
    let dn = hubs::insect_centre(f);
    let mode = SonarMode::from_selection(sel);
    match mode {
        SonarMode::EchoDelayGraft => {
            let net = echo_net(head.clone(), sel.depth);
            f.ty("SONAR:graft_range", spiking("RS", 0.0));
            f.ty("SONAR:graft_lal_avoid", spiking("RS", 0.0));
            let outs = net.outputs().to_vec();
            let fm: Vec<_> = outs
                .iter()
                .filter(|o| o.cell_type == "fm_fm_delay_tuned")
                .cloned()
                .collect();
            // range map (cross-species): one cell per delay, both receivers
            let ndel = fm.iter().filter(|o| o.receiver == 0).count();
            let mut range = Vec::new();
            for k in 0..ndel {
                let r = fm
                    .iter()
                    .filter(|o| o.receiver == 0)
                    .nth(k)
                    .and_then(|o| o.best_range_m)
                    .unwrap_or(0.0);
                let c = f.cell(
                    format!("sonar.graft.range.{k:02}"),
                    "SONAR:graft_range",
                    "sonar_graft",
                    [0.3, 0.0, 0.35 - 0.02 * k as f64],
                    attrs(&[("best_range_m", json!(r)), ("cross_species", json!(true))]),
                );
                for rx in 0..2 {
                    let o = fm
                        .iter()
                        .filter(|o| o.receiver == rx)
                        .nth(k)
                        .unwrap()
                        .clone();
                    let sn = sensor_of(f, &o, &head);
                    f.sense(&sn, &c, w_sensor(30.0, 1.0));
                }
                range.push((c, r));
            }
            // LAL avoidance premotor cells: echo azimuth (EI) gated by range
            for s in 0..2 {
                let tag = side_tag(s);
                let lal = f.cell(
                    format!("sonar.graft.lal_avoid.{tag}"),
                    "SONAR:graft_lal_avoid",
                    "lal",
                    [0.05, if s == 0 { 0.3 } else { -0.3 }, -0.1],
                    attrs(&[
                        ("side", json!(side_name(s))),
                        ("cross_species", json!(true)),
                    ]),
                );
                let ei = outs
                    .iter()
                    .find(|o| o.cell_type == "echo_ei" && o.receiver == s)
                    .unwrap()
                    .clone();
                let sn = sensor_of(f, &ei, &head);
                f.sense(&sn, &lal, w_sensor(16.0, 1.0));
                for (c, r) in &range {
                    if *r < 0.6 {
                        f.connect(c, &lal, w_drive_hz(6.0 * (1.0 - r / 0.6), 1.0, RATE));
                    }
                }
                // turn away: an echo on the left drives right turning
                f.connect(&lal, &dn.steer[1 - s], w_drive_hz(12.0, 1.0, RATE));
            }
            // very near echoes drive backing on both sides
            for (c, r) in &range {
                if *r < 0.2 {
                    for s in 0..2 {
                        f.connect(
                            c,
                            &dn.backup[s],
                            w_drive_hz(10.0 * (1.0 - r / 0.2), 1.0, RATE),
                        );
                    }
                }
            }
            let mut p = Fragment::new();
            p.meta.insert(
                "echolocation".into(),
                json!({"family": "insect", "mode": "echo_delay_graft", "cross_species": true, "depth": sel.depth.name(),
                       "head": head.name, "periphery": super::MODULE, "periphery_cells": net.cell_count(),
                       "note": "CROSS-SPECIES GRAFT: a bat FM-FM echo-delay circuit feeding insect steering (LAL -> DNs); no insect computes echo delay"}),
            );
            f.merge(p)
        }
        SonarMode::TympanalDetect => {
            f.ty("SONAR:moth_int", spiking("RS", 0.0));
            f.ty("SONAR:moth_escape", spiking("IB", 0.0));
            for s in 0..2 {
                let rx = head.receivers[s].0.clone();
                let tag = side_tag(s);
                let y = if s == 0 { 0.3 } else { -0.3 };
                let int = f.cell(
                    format!("sonar.tg.int504.{tag}"),
                    "SONAR:moth_int",
                    "pterothoracic_ganglion",
                    [-0.4, y, -0.9],
                    attrs(&[("side", json!(side_name(s)))]),
                );
                let esc = f.cell(
                    format!("sonar.tg.escape.{tag}"),
                    "SONAR:moth_escape",
                    "pterothoracic_ganglion",
                    [-0.42, y * 0.6, -0.92],
                    attrs(&[("side", json!(side_name(s)))]),
                );
                for (cell, thr) in [("A1", "sensitive"), ("A2", "insensitive")] {
                    let mut spec = Map::new();
                    spec.insert("receiver".into(), json!(rx));
                    spec.insert("cell".into(), json!(cell));
                    spec.insert("threshold".into(), json!(thr));
                    spec.insert("ping_period_s".into(), json!(head.period_s));
                    let sn = periphery_sensor(
                        f,
                        &format!("{rx}.tymp_{cell}.0000"),
                        "echolocation",
                        TYMPANAL_MODULE,
                        spec,
                    );
                    if cell == "A1" {
                        f.sense(&sn, &int, w_sensor(20.0, 1.0));
                    } else {
                        f.sense(&sn, &esc, w_sensor(24.0, 1.0));
                    }
                }
                // quiet ultrasound: turn away; loud: back off
                f.connect(&int, &dn.steer[1 - s], w_drive_hz(10.0, 1.0, RATE));
                for t in 0..2 {
                    f.connect(&esc, &dn.backup[t], w_drive_hz(10.0, 1.0, RATE));
                }
            }
            let mut p = Fragment::new();
            p.meta.insert(
                "echolocation".into(),
                json!({"family": "insect", "mode": "tympanal_detect", "cross_species": false, "depth": sel.depth.name(),
                       "head": head.name, "periphery": TYMPANAL_MODULE, "note": "moth-like ultrasound detection: level, no range"}),
            );
            f.merge(p)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::{Biomimicry, PathwayKind};
    use std::collections::BTreeMap;

    fn sel(mode: &str) -> Selection {
        let mut options = BTreeMap::new();
        options.insert(OPTION.to_string(), json!(mode));
        Selection {
            biomimicry: Biomimicry::Insect,
            depth: PathwayDepth::Core,
            pathways: vec![PathwayKind::Echolocation],
            options,
        }
    }

    #[test]
    fn graft_is_labelled_and_tympanal_has_no_range() {
        let body = BodySpec::freenove_hexapod();
        let mut f = Fragment::new();
        build_into(&mut f, &body, &sel("echo_delay_graft")).unwrap();
        f.validate().unwrap();
        assert_eq!(f.meta["echolocation"]["cross_species"], json!(true));
        assert_eq!(f.stage_counts()["sonar.graft.range"], 16);
        assert!(
            f.syn_weight("sonar.graft.lal_avoid.l", "loco.dn.DNa02.r")
                .unwrap()
                > 0.0
        );
        let mut g = Fragment::new();
        build_into(&mut g, &body, &sel("tympanal_detect")).unwrap();
        g.validate().unwrap();
        assert!(g.cells_with_prefix("sonar.graft").next().is_none());
        assert_eq!(g.sensors.len(), 4);
    }
}
