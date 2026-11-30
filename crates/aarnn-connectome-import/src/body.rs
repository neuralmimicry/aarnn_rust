// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Motor-neuron populations -> body actuators.
//!
//! Maps an extract's motor-neuron readouts onto the 24 leg actuators of the
//! MuJoCo fly (`sim/content/embodiments/generated/drosophila_banc.json`:
//! `{l,r}{f,m,r}_{coxa,femur,tibia,tarsus}`) by leg (`body_part_effector`),
//! side and muscle target (`peripheral_target_type`, as annotated in BANC
//! from the MANC motor-neuron types). Each actuator command is
//! `gain x (mean agonist readout - mean antagonist readout)`.
//!
//! The body is a functional surrogate with four degrees of freedom per leg:
//! coxa yaw (protraction/retraction) and femur, tibia and tarsus flexion in
//! the leg plane. Muscles that move a degree of freedom the body lacks
//! (femur reductor: femur rotation; sternal adductor: coxa adduction) are
//! left unmapped and listed. The direction of each joint's positive angle in
//! the MuJoCo model is not verified against the muscle action; the mapping
//! records the anatomical direction it assumes.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

pub const BODY_MAP_SCHEMA: &str = "aarnn-connectome-body-map-v1";
pub const MAPPING_VERSION: &str = "banc-mn-muscle-to-dof-v1";

/// (joint, +1 agonist / -1 antagonist, anatomical action) of a muscle target.
pub fn muscle_action(target: &str) -> Option<(&'static str, i8, &'static str)> {
    Some(match target {
        "tergopleural_promotor_muscle" => ("coxa", 1, "coxa promotion (protraction)"),
        "sternal_anterior_rotator_muscle" => ("coxa", 1, "coxa anterior rotation"),
        "pleural_remotor_and_abductor_muscle" => ("coxa", -1, "coxa remotion (retraction)"),
        "sternal_posterior_rotator_muscle" => ("coxa", -1, "coxa posterior rotation"),
        "trochanter_flexor_muscle" | "accessory_trochanter_flexor_muscle" => {
            ("femur", 1, "trochanter (femur) flexion")
        }
        "trochanter_extensor_muscle"
        | "tergotrochanter_extensor_muscle"
        | "sternotrochanter_extensor_muscle" => ("femur", -1, "trochanter (femur) extension"),
        "tibia_flexor_muscle" | "accessory_tibia_flexor_muscle" => ("tibia", 1, "tibia flexion"),
        "tibia_extensor_muscle" => ("tibia", -1, "tibia extension"),
        "tarsus_depressor_muscle" => ("tarsus", 1, "tarsus depression"),
        // The long tendon muscle pulls the pretarsus (claw) depressor tendon;
        // the body's single tarsus joint stands for tarsus and pretarsus.
        "long_tendon_muscle" => ("tarsus", 1, "pretarsus depression (long tendon)"),
        "tarsus_levator_muscle" => ("tarsus", -1, "tarsus levation"),
        _ => return None,
    })
}

fn leg_code(leg: &str) -> Option<&'static str> {
    match leg {
        "front_leg" => Some("f"),
        "middle_leg" => Some("m"),
        "hind_leg" => Some("r"),
        _ => None,
    }
}

fn side_code(side: &str) -> Option<&'static str> {
    match side {
        "left" => Some("l"),
        "right" => Some("r"),
        _ => None,
    }
}

/// Build the mapping from an extract (`doc`) and the body profile.
pub fn build(doc: &Value, profile: &Value, gain: f64) -> Result<Value> {
    let actuators: Vec<String> = profile["actuators"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if actuators.is_empty() {
        bail!("the body profile has no actuators");
    }
    let mut groups: BTreeMap<String, (Vec<Value>, Vec<Value>)> = BTreeMap::new();
    let mut unmapped = Vec::new();
    let mut side_mismatch = 0u64;
    let neurons = doc["neurons"].as_array().cloned().unwrap_or_default();
    for n in neurons.iter().filter(|n| n["role"] == "output") {
        let id = n["id"].as_str().unwrap_or_default();
        let target = n["peripheral_target_type"].as_str().unwrap_or("");
        let leg = n["body_part"].as_str().and_then(leg_code);
        let side = n["side"].as_str().and_then(side_code);
        if let (Some(nerve), Some(s)) = (n["nerve"].as_str(), n["side"].as_str()) {
            if !nerve.starts_with(s) {
                side_mismatch += 1;
            }
        }
        let entry = json!({
            "output": id, "muscle": target, "manc_cell_type": n["manc_cell_type"], "cell_type": n["cell_type"],
        });
        let (Some(leg), Some(side)) = (leg, side) else {
            unmapped.push(
                json!({"output": id, "muscle": target, "reason": "no leg or side annotation"}),
            );
            continue;
        };
        let Some((joint, sign, _)) = muscle_action(target) else {
            let reason = match target {
                "femur_reductor_muscle" => {
                    "femur reductor: rotation about the femur axis, a degree of freedom the body lacks"
                }
                "sternal_adductor_muscle" => {
                    "sternal adductor: coxa adduction, a degree of freedom the body lacks"
                }
                "" => "no muscle-target annotation",
                _ => "muscle target without a declared action",
            };
            unmapped.push(json!({"output": id, "muscle": target, "reason": reason}));
            continue;
        };
        let name = format!("{side}{leg}_{joint}");
        if !actuators.contains(&name) {
            bail!("actuator {name} is not in the body profile");
        }
        let g = groups.entry(name).or_default();
        if sign > 0 { &mut g.0 } else { &mut g.1 }.push(entry);
    }
    let mut out = Vec::new();
    for a in &actuators {
        let (ag, an) = groups.remove(a).unwrap_or_default();
        let joint = a.split('_').nth(1).unwrap_or("");
        let action = |s: i8| {
            [
                "tergopleural_promotor_muscle",
                "pleural_remotor_and_abductor_muscle",
                "trochanter_flexor_muscle",
                "trochanter_extensor_muscle",
                "tibia_flexor_muscle",
                "tibia_extensor_muscle",
                "tarsus_depressor_muscle",
                "tarsus_levator_muscle",
            ]
            .iter()
            .filter_map(|m| muscle_action(m))
            .find(|(j, sg, _)| *j == joint && *sg == s)
            .map(|x| x.2)
            .unwrap_or("")
        };
        let coef = |list: &Vec<Value>, s: f64| -> Vec<Value> {
            let c = s * gain / list.len().max(1) as f64;
            list.iter()
                .map(|e| {
                    let mut e = e.clone();
                    e["coefficient"] = json!(c);
                    e
                })
                .collect()
        };
        out.push(json!({
            "name": a,
            "positive_command": action(1),
            "negative_command": action(-1),
            "agonists": ag.len(),
            "antagonists": an.len(),
            "status": match (ag.is_empty(), an.is_empty()) {
                (true, true) => "no motor neuron in the extract",
                (false, false) => "agonist and antagonist populations",
                _ => "one population only",
            },
            "readout": coef(&ag, 1.0).into_iter().chain(coef(&an, -1.0)).collect::<Vec<_>>(),
        }));
    }
    let mapped: usize = out
        .iter()
        .map(|a| a["readout"].as_array().map(|r| r.len()).unwrap_or(0))
        .sum();
    Ok(json!({
        "schema": BODY_MAP_SCHEMA,
        "mapping_version": MAPPING_VERSION,
        "profile_id": profile["profile_id"],
        "profile_digest": profile["digest"],
        "extract": {"name": doc["dataset"]["name"], "assumption_version": doc["dynamics"]["assumption_version"]},
        "decode": format!("command = {gain} x (mean agonist readout - mean antagonist readout); readout = motor-neuron output activation per 2 ms frame"),
        "assumptions": [
            "each motor neuron drives the muscle of its BANC peripheral_target_type (MANC motor-neuron type), on the leg of its body_part_effector and side",
            "the body's femur joint stands for the coxa-trochanter joint (trochanter flexors/extensors); the tarsus joint for tarsus and pretarsus (long tendon muscle)",
            "coxa promotor and anterior rotator are protraction, remotor and posterior rotator retraction",
            "the sign of each MuJoCo joint angle relative to the anatomical direction is not verified",
            "activation, force and muscle dynamics are not modelled: the command is a population rate difference",
        ],
        "counts": {"outputs": neurons.iter().filter(|n| n["role"] == "output").count(), "mapped": mapped, "unmapped": unmapped.len(), "nerve_side_mismatch": side_mismatch},
        "actuators": out,
        "unmapped": unmapped,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muscles_map_to_joints_with_antagonists() {
        assert_eq!(
            muscle_action("tibia_flexor_muscle").map(|x| (x.0, x.1)),
            Some(("tibia", 1))
        );
        assert_eq!(
            muscle_action("tibia_extensor_muscle").map(|x| (x.0, x.1)),
            Some(("tibia", -1))
        );
        assert_eq!(muscle_action("femur_reductor_muscle"), None);
        let profile = json!({"profile_id": "drosophila_banc", "actuators": [
            {"name": "lf_tibia"}, {"name": "rf_tibia"}, {"name": "lf_coxa"}]});
        let doc = json!({"dataset": {"name": "x"}, "dynamics": {"assumption_version": "v"}, "neurons": [
            {"id": "readout_1", "role": "output", "side": "left", "body_part": "front_leg", "peripheral_target_type": "tibia_flexor_muscle", "nerve": "left_prothoracic_leg_nerve"},
            {"id": "readout_2", "role": "output", "side": "left", "body_part": "front_leg", "peripheral_target_type": "accessory_tibia_flexor_muscle"},
            {"id": "readout_3", "role": "output", "side": "left", "body_part": "front_leg", "peripheral_target_type": "tibia_extensor_muscle"},
            {"id": "readout_4", "role": "output", "side": "right", "body_part": "front_leg", "peripheral_target_type": "femur_reductor_muscle"},
            {"id": "x", "role": "hidden"}]});
        let m = build(&doc, &profile, 1.0).unwrap();
        let lf = &m["actuators"][0];
        assert_eq!(lf["name"], "lf_tibia");
        assert_eq!(lf["agonists"], 2);
        assert_eq!(lf["antagonists"], 1);
        assert_eq!(lf["readout"][0]["coefficient"], 0.5);
        assert_eq!(lf["readout"][2]["coefficient"], -1.0);
        assert_eq!(
            m["actuators"][1]["status"],
            "no motor neuron in the extract"
        );
        assert_eq!(m["counts"]["unmapped"], 1);
        assert_eq!(m["counts"]["mapped"], 3);
        assert_eq!(m["counts"]["nerve_side_mismatch"], 0);
    }
}
