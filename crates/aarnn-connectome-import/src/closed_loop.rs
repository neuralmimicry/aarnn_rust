// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Closed-loop body profile for an extract, and scoring of closed-loop
//! traces against the intact network.
//!
//! A profile (`aarnn-closed-loop-profile-v1`) binds an extract to a MuJoCo
//! body:
//! - actuators: the body map's motor-neuron populations, decoded as the
//!   legacy native projection does (a rate with a 20 ms decay that drives a
//!   position servo around the middle of its range); an actuator without
//!   motor neurons holds the middle of its range;
//! - sensors: every proprioceptive input of the extract gets a declared
//!   transducer (joint angle, inverse angle, speed or load of a joint of its
//!   own leg); other inputs are silent unless a condition drives them;
//! - conditions: descending drives named by BANC cell type.
//!
//! The transducers are an engineering stand-in for the fly's proprioceptors,
//! not a model of their encoding.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::suite::Drive;

pub const PROFILE_SCHEMA: &str = "aarnn-closed-loop-profile-v1";
pub const TRACE_SCHEMA: &str = "aarnn-closed-loop-trace-v1";
pub const SCORE_SCHEMA: &str = "aarnn-closed-loop-score-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub schema_version: u32,
    pub profile_id: String,
    pub frame_ms: f64,
    pub warmup_ms: u32,
    pub duration_ms: u32,
    pub measure_from_ms: u32,
    /// Command gain of a motor population: coefficient = +-gain / size.
    pub decode_gain: f64,
    pub decode_tau_s: f64,
    /// Position-servo constants of the body (MJCF `position` actuators).
    pub servo_kp: f64,
    pub sensors: SensorConfig,
    #[serde(rename = "condition")]
    pub conditions: Vec<Condition>,
    pub tolerance: Tolerance,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SensorConfig {
    /// Input value (per 2 ms frame) at full signal.
    pub gain: f64,
    pub speed_ref_rad_s: f64,
    #[serde(rename = "rule")]
    pub rules: Vec<SensorRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SensorRule {
    /// Matches when `peripheral_target_type` contains this text.
    pub target_contains: String,
    /// Joint of the neuron's own leg: coxa, femur, tibia or tarsus.
    pub joint: String,
    /// Kinds assigned in turn over the leg's matching neurons (sorted IDs):
    /// angle, angle-inverse, speed, load.
    pub kinds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub id: String,
    #[serde(default)]
    pub drive: Vec<Drive>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tolerance {
    /// Readout equivalence: |x - intact| <= amount x |intact| + floor.
    pub amount: f64,
    pub floor: f64,
    /// Posture equivalence: mean over the front-leg joints of the absolute
    /// difference of the window-mean joint angle (rad). Sample-by-sample
    /// errors (`front_joint_nrmse`) are reported against a noise floor
    /// instead, because spike timing jitters the servos.
    pub joint_mean_rad: f64,
}

impl ProfileConfig {
    pub fn parse(text: &str) -> Result<ProfileConfig> {
        let c: ProfileConfig = toml::from_str(text)?;
        if c.schema_version != 1 {
            bail!("closed-loop profile schema_version {}", c.schema_version);
        }
        if c.frame_ms != 2.0 {
            bail!("frame_ms must be 2 (the explorer's frame)");
        }
        if c.measure_from_ms >= c.duration_ms || c.warmup_ms >= c.duration_ms {
            bail!("warmup and measurement must start before duration_ms");
        }
        for r in &c.sensors.rules {
            if !["coxa", "femur", "tibia", "tarsus"].contains(&r.joint.as_str()) {
                bail!("sensor rule joint {:?}", r.joint);
            }
            for k in &r.kinds {
                if !["angle", "angle-inverse", "speed", "load"].contains(&k.as_str()) {
                    bail!("sensor kind {k:?}");
                }
            }
            if r.kinds.is_empty() {
                bail!("sensor rule {:?} has no kinds", r.target_contains);
            }
        }
        Ok(c)
    }
}

fn leg_code(body_part: &str) -> Option<&'static str> {
    let parts: Vec<&str> = body_part.split(',').map(str::trim).collect();
    for (leg, code) in [("front_leg", "f"), ("middle_leg", "m"), ("hind_leg", "r")] {
        if parts.contains(&leg) {
            return Some(code);
        }
    }
    None
}

/// Build the closed-loop profile from an extract, its body map and the base
/// body profile (`drosophila_banc.json`).
pub fn build_profile(
    cfg: &ProfileConfig,
    doc: &Value,
    body_map: &Value,
    base: &Value,
    mjcf: (&str, &str),
) -> Result<Value> {
    let neurons = doc["neurons"].as_array().context("extract neurons")?;
    // Actuators: every body actuator; readouts from the body map.
    let map_by: BTreeMap<String, &Value> = body_map["actuators"]
        .as_array()
        .context("body map actuators")?
        .iter()
        .filter_map(|a| Some((a["name"].as_str()?.to_string(), a)))
        .collect();
    let mut actuators = Vec::new();
    for a in base["actuators"].as_array().context("base actuators")? {
        let name = a["name"].as_str().context("actuator name")?;
        let lo = a["control_range"][0].as_f64().context("control_range")?;
        let hi = a["control_range"][1].as_f64().context("control_range")?;
        let fmax = a["effort_range"][1].as_f64().unwrap_or(0.03);
        let mut readout = Vec::new();
        if let Some(m) = map_by.get(name) {
            let pop = |sign: f64| -> Vec<&Value> {
                m["readout"]
                    .as_array()
                    .map(|r| {
                        r.iter()
                            .filter(|e| e["coefficient"].as_f64().unwrap_or(0.0) * sign > 0.0)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            for sign in [1.0, -1.0] {
                let p = pop(sign);
                for e in &p {
                    readout.push(json!({"output": e["output"], "coefficient": sign * cfg.decode_gain / p.len() as f64, "muscle": e["muscle"]}));
                }
            }
        }
        actuators.push(json!({
            "name": name, "joint": a["joint"], "ctrlrange": [lo, hi], "forcerange_max": fmax,
            "positive_command": map_by.get(name).map(|m| m["positive_command"].clone()).unwrap_or(Value::Null),
            "readout": readout,
        }));
    }
    // Sensors: proprioceptive inputs by rule, kinds in turn per (leg, rule).
    let mut sensors = Vec::new();
    let mut silent = 0usize;
    let mut groups: BTreeMap<(String, usize), Vec<&Value>> = BTreeMap::new();
    for n in neurons
        .iter()
        .filter(|n| n["role"] == "sensory" && n["group"] == "sensory")
    {
        let target = n["peripheral_target_type"].as_str().unwrap_or("");
        let leg = n["body_part"].as_str().and_then(leg_code);
        let side = match n["side"].as_str() {
            Some("left") => Some("l"),
            Some("right") => Some("r"),
            _ => None,
        };
        let rule = cfg
            .sensors
            .rules
            .iter()
            .position(|r| target.contains(r.target_contains.as_str()));
        match (leg, side, rule) {
            (Some(l), Some(s), Some(r)) => {
                groups.entry((format!("{s}{l}"), r)).or_default().push(n)
            }
            _ => {
                silent += 1;
                sensors.push(json!({"input": n["id"], "kind": "silent", "source": target}));
            }
        }
    }
    let mut kinds_count: BTreeMap<String, usize> = BTreeMap::new();
    for ((leg, r), mut list) in groups {
        let rule = &cfg.sensors.rules[r];
        list.sort_by_key(|n| n["id"].as_str().unwrap_or("").parse::<u64>().unwrap_or(0));
        for (i, n) in list.iter().enumerate() {
            let kind = &rule.kinds[i % rule.kinds.len()];
            *kinds_count.entry(kind.clone()).or_insert(0) += 1;
            sensors.push(json!({
                "input": n["id"], "kind": kind, "joint": format!("{leg}_{}", rule.joint),
                "source": n["peripheral_target_type"], "cell_type": n["cell_type"],
            }));
        }
    }
    // Conditions.
    let mut conditions = Vec::new();
    for c in &cfg.conditions {
        let mut drive = Vec::new();
        for d in &c.drive {
            let hits: Vec<&Value> = neurons.iter().filter(|n| d.matches(n)).collect();
            if hits.is_empty() {
                bail!("condition {}: drive {} matches no input", c.id, d.label());
            }
            for n in hits {
                drive.push(json!({"input": n["id"], "value": d.value.unwrap_or(0.2), "cell_type": n["cell_type"], "side": n["side"]}));
            }
        }
        conditions.push(json!({"id": c.id, "drive": drive}));
    }
    Ok(json!({
        "schema": PROFILE_SCHEMA,
        "profile_id": cfg.profile_id,
        "base_profile": base["profile_id"], "base_digest": base["digest"],
        "mjcf": mjcf.0, "mjcf_sha256": mjcf.1,
        "extract": {"dataset": doc["dataset"]["name"], "assumption_version": doc["dynamics"]["assumption_version"]},
        "frame_ms": cfg.frame_ms, "warmup_ms": cfg.warmup_ms, "duration_ms": cfg.duration_ms, "measure_from_ms": cfg.measure_from_ms,
        "decode": {"tau_s": cfg.decode_tau_s, "gain": cfg.decode_gain,
                   "rule": "rate = rate x exp(-frame/tau) + sum(coefficient x spikes), clamped to +-1; servo target = mid-range + rate x half-range"},
        "servo_kp": cfg.servo_kp,
        "sensor_gain": cfg.sensors.gain, "speed_ref_rad_s": cfg.sensors.speed_ref_rad_s,
        "actuators": actuators,
        "sensors": sensors,
        "conditions": conditions,
        "tolerance": cfg.tolerance,
        "counts": {"sensors_by_kind": kinds_count, "silent_sensory_inputs": silent},
        "assumptions": [
            "transducers: angle = (q - lo)/(hi - lo), angle-inverse = 1 - angle, speed = |qdot|/speed_ref, load = |kp (ctrl - q)|/force max; input = sensor_gain x signal per 2 ms frame",
            "chordotonal (FeCO) neurons read the femur-tibia joint, hair plates the coxa, campaniform sensilla the coxa-trochanter (femur) load; kinds are assigned in turn over each leg's neurons by ID, not from their real response types",
            "orphan and unannotated proprioceptors, and descending neurons outside a condition, are silent",
            "actuators of legs without motor neurons in the extract hold the middle of their range (the body's reference pose)",
            "the decode reproduces the legacy native projection (aarnn-embodiment actuation.rs) for spiking outputs",
        ],
    }))
}

fn stats(v: &[f64]) -> (f64, f64) {
    let n = v.len().max(1) as f64;
    let m = v.iter().sum::<f64>() / n;
    let var = v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / n;
    (m, var.sqrt())
}

/// Score a closed-loop trace against the intact trace of the same condition.
pub fn score(intact: &Value, other: &Value, tol: &Tolerance) -> Result<Value> {
    for t in [intact, other] {
        if t["schema"] != TRACE_SCHEMA {
            bail!("not a closed-loop trace");
        }
    }
    if intact["condition"] != other["condition"] {
        bail!("traces of different conditions");
    }
    let rates = |t: &Value| -> BTreeMap<String, f64> {
        t["readout_mean"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(k, v)| (k.clone(), v.as_f64().unwrap_or(0.0)))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (r0, r1) = (rates(intact), rates(other));
    let mut within = 0usize;
    let mut mae = 0.0;
    for (k, &a) in &r0 {
        let b = r1.get(k).copied().unwrap_or(0.0);
        if (b - a).abs() <= tol.amount * a.abs() + tol.floor {
            within += 1;
        }
        mae += (b - a).abs();
    }
    mae /= r0.len().max(1) as f64;
    let joints: Vec<String> = intact["front_joints"]
        .as_array()
        .context("front_joints")?
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let series = |t: &Value, j: &str| -> Vec<f64> {
        t["angles"][j]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default()
    };
    let mut nrmse = Vec::new();
    let mut corr = Vec::new();
    let mut rmse_all = Vec::new();
    let mut mean_diff = Vec::new();
    let mut std_ratio = Vec::new();
    for j in &joints {
        let (a, b) = (series(intact, j), series(other, j));
        let n = a.len().min(b.len());
        if n == 0 {
            continue;
        }
        let rmse = ((0..n).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>() / n as f64).sqrt();
        rmse_all.push(rmse);
        let (ma, sa) = stats(&a[..n]);
        let (mb, sb) = stats(&b[..n]);
        mean_diff.push((ma - mb).abs());
        if sa > 1e-9 {
            std_ratio.push(sb / sa);
        }
        // A joint the intact network barely moves: normalise by 0.05 rad.
        nrmse.push(rmse / sa.max(0.05));
        if sa > 1e-6 && sb > 1e-6 {
            let c = (0..n).map(|i| (a[i] - ma) * (b[i] - mb)).sum::<f64>() / n as f64;
            corr.push(c / (sa * sb));
        }
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let disp = |t: &Value| -> [f64; 3] {
        let p = &t["thorax_displacement_m"];
        [0, 1, 2].map(|i| p[i].as_f64().unwrap_or(0.0))
    };
    let (d0, d1) = (disp(intact), disp(other));
    let disp_err = ((0..3).map(|i| (d0[i] - d1[i]).powi(2)).sum::<f64>()).sqrt();
    let readout_fraction = within as f64 / r0.len().max(1) as f64;
    let joint_nrmse = mean(&nrmse);
    let joint_mean = mean(&mean_diff);
    Ok(json!({
        "schema": SCORE_SCHEMA,
        "condition": intact["condition"], "network": other["network"],
        "readouts_within_tolerance": within, "readouts": r0.len(), "readout_fraction": readout_fraction,
        "readout_mae": mae,
        "front_joint_rmse_rad": mean(&rmse_all), "front_joint_nrmse": joint_nrmse,
        "front_joint_mean_abs_diff_rad": joint_mean, "front_joint_std_ratio": mean(&std_ratio),
        "front_joint_corr": if corr.is_empty() { Value::Null } else { json!(mean(&corr)) },
        "thorax_displacement_error_m": disp_err,
        "equivalent": readout_fraction >= 1.0 && joint_mean <= tol.joint_mean_rad,
        "intact_readout_mean": mean(&r0.values().copied().collect::<Vec<_>>()),
        "other_readout_mean": mean(&r1.values().copied().collect::<Vec<_>>()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(rate: f64, wobble: f64) -> Value {
        let a: Vec<f64> = (0..100).map(|i| (i as f64 * 0.1).sin() * 0.3).collect();
        let b: Vec<f64> = a.iter().map(|x| x + wobble).collect();
        json!({"schema": TRACE_SCHEMA, "condition": "c", "network": "n",
               "readout_mean": {"r1": rate, "r2": 0.0},
               "front_joints": ["lf_tibia"], "angles": {"lf_tibia": b},
               "thorax_displacement_m": [0.0, 0.0, 0.0]})
    }

    #[test]
    fn identical_traces_are_equivalent_and_offsets_are_not() {
        let tol = Tolerance {
            amount: 0.1,
            floor: 0.02,
            joint_mean_rad: 0.02,
        };
        let s = score(&trace(0.1, 0.0), &trace(0.1, 0.0), &tol).unwrap();
        assert_eq!(s["equivalent"], true);
        assert_eq!(s["readouts_within_tolerance"], 2);
        assert!((s["front_joint_corr"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        let s = score(&trace(0.1, 0.0), &trace(0.2, 0.2), &tol).unwrap();
        assert_eq!(s["equivalent"], false);
        assert_eq!(s["readouts_within_tolerance"], 1);
        assert!(s["front_joint_nrmse"].as_f64().unwrap() > 0.5);
    }

    #[test]
    fn sensors_cycle_kinds_per_leg_and_conditions_resolve() {
        let cfg = ProfileConfig::parse(
            r#"
schema_version = 1
profile_id = "t"
frame_ms = 2.0
warmup_ms = 100
duration_ms = 400
measure_from_ms = 200
decode_gain = 0.25
decode_tau_s = 0.02
servo_kp = 0.03
[sensors]
gain = 0.2
speed_ref_rad_s = 10.0
[[sensors.rule]]
target_contains = "chordotonal_organ"
joint = "tibia"
kinds = ["angle", "speed"]
[[condition]]
id = "bdn2"
drive = [{ cell_type = "DNg100" }]
[tolerance]
amount = 0.1
floor = 0.02
joint_mean_rad = 0.02
"#,
        )
        .unwrap();
        let doc = json!({"dataset": {"name": "x"}, "dynamics": {"assumption_version": "v"}, "neurons": [
            {"id": "3", "role": "sensory", "group": "sensory", "side": "left", "body_part": "front_leg", "peripheral_target_type": "chordotonal_organ"},
            {"id": "1", "role": "sensory", "group": "sensory", "side": "left", "body_part": "front_leg", "peripheral_target_type": "chordotonal_organ"},
            {"id": "2", "role": "sensory", "group": "sensory", "side": "left", "body_part": "front_leg", "peripheral_target_type": "orphan"},
            {"id": "9", "role": "sensory", "group": "descending", "cell_type": "DNg100", "side": "left"}]});
        let base = json!({"profile_id": "b", "actuators": [{"name": "lf_tibia", "joint": "lf_tibia", "control_range": [-1.0, 0.0], "effort_range": [-0.02, 0.02]}]});
        let map = json!({"actuators": [{"name": "lf_tibia", "positive_command": "tibia flexion", "readout": [
            {"output": "readout_5", "coefficient": 0.5, "muscle": "tibia_flexor_muscle"},
            {"output": "readout_6", "coefficient": -1.0, "muscle": "tibia_extensor_muscle"}]}]});
        let p = build_profile(&cfg, &doc, &map, &base, ("b.xml", "00")).unwrap();
        let s = p["sensors"].as_array().unwrap();
        let kind = |id: &str| {
            s.iter().find(|x| x["input"] == id).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(kind("1"), "angle");
        assert_eq!(kind("3"), "speed");
        assert_eq!(kind("2"), "silent");
        assert_eq!(p["conditions"][0]["drive"][0]["input"], "9");
        let r = p["actuators"][0]["readout"].as_array().unwrap();
        assert_eq!(r[0]["coefficient"], 0.25);
        assert_eq!(r[1]["coefficient"], -0.25);
    }
}
