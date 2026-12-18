// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! NAO chest sonars joined to the auditory pathway (see [`super`]).
use serde_json::json;

use super::{echo_net, head_for, sensor_of};
use crate::fragment::{Fragment, attrs, spiking, w_drive_hz, w_sensor};
use crate::framework::{BodySpec, PathwayDepth};
use crate::hubs::{self, SC_DEEP};

const RATE: f64 = 40.0;

pub fn build_into(f: &mut Fragment, body: &BodySpec, depth: PathwayDepth) -> Result<(), String> {
    let head = head_for(body.sonar.as_deref().ok_or("no sonar")?).ok_or("unknown sonar head")?;
    let net = echo_net(head.clone(), depth);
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
    f.ty("SONAR:mgb_fm_fm", spiking("TC", 0.0));
    f.ty("SONAR:ac_range", spiking("RS", 0.0));
    f.ty("SONAR:ic_echo_space", spiking("RS", 0.0));
    let outs = net.outputs().to_vec();
    let fm: Vec<_> = outs
        .iter()
        .filter(|o| o.cell_type == "fm_fm_delay_tuned")
        .collect();
    let ndel = fm.iter().filter(|o| o.receiver == 0).count();
    // MGB relay per delay (both receivers converge), cortex range map
    let mut range_cells = Vec::new();
    for k in 0..ndel {
        let cells: Vec<_> = (0..head.receivers.len())
            .filter_map(|rx| fm.iter().filter(|o| o.receiver == rx).nth(k))
            .collect();
        let r = cells[0].best_range_m.unwrap_or(0.0);
        let u = k as f64 / (ndel.max(2) - 1) as f64;
        let ra = attrs(&[("best_range_m", json!(r))]);
        let m = f.cell(
            format!("sonar.mgb.fm_fm.{k:02}"),
            "SONAR:mgb_fm_fm",
            "mgb",
            [-0.25, 0.22, -0.06],
            ra.clone(),
        );
        for o in cells {
            let sn = sensor_of(f, o, &head);
            f.sense(&sn, &m, w_sensor(30.0, 1.0));
        }
        let a = f.cell(
            format!("sonar.ac.range.{k:02}"),
            "SONAR:ac_range",
            "auditory_cortex_fm_fm",
            [0.1 - 0.3 * u, 0.7, 0.12],
            ra,
        );
        f.connect(&m, &a, w_drive_hz(16.0, 1.0, RATE));
        range_cells.push((a, r));
    }
    // neighbouring range cells excite each other weakly (map continuity)
    for k in 1..range_cells.len() {
        let (a, b) = (range_cells[k - 1].0.clone(), range_cells[k].0.clone());
        f.connect(&a, &b, w_drive_hz(1.5, 1.0, RATE));
        f.connect(&b, &a, w_drive_hz(1.5, 1.0, RATE));
    }
    // echo azimuth from the EI cells: left receiver points left
    let mut space = Vec::new();
    for o in outs.iter().filter(|o| o.cell_type == "echo_ei") {
        let rx = &head.receivers[o.receiver];
        let az = rx.2[1].atan2(rx.2[0]).to_degrees();
        let tag = if az >= 0.0 { 'l' } else { 'r' };
        let c = f.cell(
            format!("sonar.ic.echo_space.{tag}"),
            "SONAR:ic_echo_space",
            "ic_external",
            [-0.58, if az >= 0.0 { -0.22 } else { 0.22 }, 0.1],
            attrs(&[("az_deg", json!(az)), ("el_deg", json!(0.0))]),
        );
        let sn = sensor_of(f, o, &head);
        f.sense(&sn, &c, w_sensor(30.0, 1.0));
        // nearer echoes are more salient: near-range MGB cells add drive
        for (k, (_, r)) in range_cells.iter().enumerate() {
            if *r < 1.0 {
                let m = format!("sonar.mgb.fm_fm.{k:02}");
                f.connect(&m, &c, w_drive_hz(3.0 * (1.0 - r), 1.0, RATE));
            }
        }
        space.push((c, az, 0.0));
    }
    hubs::project_to_sc(f, &space, SC_DEEP, 12.0, 10.0, RATE);
    let mut p = Fragment::new();
    p.meta.insert(
        "echolocation".into(),
        json!({"family": "primate", "mode": "bat_echo_delay", "depth": depth.name(), "head": head.name,
               "periphery": super::MODULE, "periphery_cells": net.cell_count(),
               "note": "bat-like FM-FM echo-delay analysis on the NAO's chest sonars (an engineered sense for a primate body)"}),
    );
    f.merge(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nao_sonar_range_map_and_sc() {
        let mut f = Fragment::new();
        build_into(&mut f, &BodySpec::nao_v6(), PathwayDepth::Core).unwrap();
        f.validate().unwrap();
        let c = f.stage_counts();
        assert_eq!(c["sonar.ac.range"], 16);
        assert_eq!(c["sonar.ic.echo_space"], 2);
        assert!(
            f.syn_edges()
                .any(|(a, b, _)| a.starts_with("sonar.ic.echo_space") && b.starts_with("sc."))
        );
        let r: Vec<f64> = f
            .cells_with_prefix("sonar.ac.range.")
            .map(|x| x.attr_f64("best_range_m").unwrap())
            .collect();
        assert!(r.windows(2).all(|w| w[1] > w[0]), "chronotopic order {r:?}");
    }
}
