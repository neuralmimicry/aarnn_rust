// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Open-loop explorer contract of the *Ciona* larva network (feature `sim`).
//!
//! Every stimulus is derived from the `ciona_tadpole` body's own sensors at a
//! static pose (`closed_loop::pose_sensors`), so the open-loop channels carry
//! the values the body would send: a resting larva lit from its right
//! (ocellus side), the same larva turned away from the lamp, in the dark,
//! after the lamp dims (with the PR-II OFF transient of the body's `off`
//! receptors), tilted head-down, head-up or rolled, and after a 30 ms touch
//! of the left or right rostral trunk or of the tail.
//!
//! Measures, per muscle output (`mul`, `mulm`, `mur`, `murm`): the mean
//! activation over the response window, and 20 ms bins over the first
//! 300 ms of the response, so the tail-beat pattern (left/right
//! alternation and its timing), not only its vigour, is part of the contract.
//! Criteria are output equivalence to the intact network (paired by seed):
//! window means within 10 % + 0.02, bins within 25 % + 0.05.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use crate::closed_loop::pose_sensors;
use crate::net::Network;

const DURATION_MS: u32 = 800;
const ONSET_MS: u32 = 300;
const BIN_MS: u32 = 20;
const BINNED_MS: u32 = 300;

struct Task {
    id: String,
    family: &'static str,
    /// (channel, start, end, value, jitter)
    stimulus: Vec<(String, u32, u32, f64, bool)>,
    window: (u32, u32),
    bins_from: u32,
}

type Pose = BTreeMap<String, f64>;

fn pose(
    model: &Path,
    record: &Path,
    yaw: f64,
    pitch: f64,
    roll: f64,
    lamp: f64,
) -> Result<Pose, String> {
    Ok(pose_sensors(model, record, yaw, pitch, roll, lamp)?
        .into_iter()
        .collect())
}

/// Constant stimulus of `p` over [a, b), only for channels whose value is
/// above 1e-6 (silent channels need no segment).
fn segments(
    p: &Pose,
    a: u32,
    b: u32,
    jitter: bool,
    only: Option<&dyn Fn(&str) -> bool>,
) -> Vec<(String, u32, u32, f64, bool)> {
    p.iter()
        .filter(|(k, v)| **v > 1e-6 && only.is_none_or(|f| f(k)))
        .map(|(k, v)| (k.clone(), a, b, (v * 1e4).round() / 1e4, jitter))
        .collect()
}

pub fn generate(net: &Network, model: &Path, record_path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(record_path)
        .map_err(|e| format!("{}: {e}", record_path.display()))?;
    let record: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let sensors = record["io"]["sensors"]
        .as_array()
        .ok_or("record has no sensors")?;
    let neural = record["io"]["neural_sensory_names"]
        .as_array()
        .ok_or("no neural_sensory_names")?;
    let mut class_of: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for (s, n) in sensors.iter().zip(neural) {
        class_of.insert(
            n.as_str().unwrap_or("").to_string(),
            (
                s["cell_class"].as_str().unwrap_or("").to_string(),
                s["side"].as_str().unwrap_or("").to_string(),
                s["body"].as_str().unwrap_or("").to_string(),
            ),
        );
    }
    for ch in class_of.keys() {
        if !net.sensory.contains(ch) {
            return Err(format!("network has no channel {ch}"));
        }
    }
    let classes = &class_of;
    let is = |cls: &'static [&'static str]| {
        move |k: &str| classes.get(k).is_some_and(|c| cls.contains(&c.0.as_str()))
    };
    let half_pi = std::f64::consts::FRAC_PI_2;
    // Poses: lamp at +x. yaw +pi/2 turns the larva's right (ocellus) side to
    // the lamp; -pi/2 turns it away.
    let toward = pose(model, record_path, half_pi, 0.0, 0.0, 1.0)?;
    let away = pose(model, record_path, -half_pi, 0.0, 0.0, 1.0)?;
    let dark = pose(model, record_path, half_pi, 0.0, 0.0, 0.0)?;
    let dim = pose(model, record_path, half_pi, 0.0, 0.0, 0.2)?;
    let head_down = pose(model, record_path, half_pi, -1.0, 0.0, 1.0)?;
    let head_up = pose(model, record_path, half_pi, 1.0, 0.0, 1.0)?;
    let roll_left = pose(model, record_path, half_pi, 0.0, half_pi, 1.0)?;
    let roll_right = pose(model, record_path, half_pi, 0.0, -half_pi, 1.0)?;
    let light = is(&["PR-I", "PR-II", "PR-III"]);
    let gravity = is(&["Ant"]);
    let not_light = |k: &str| !light(k);
    let not_gravity = |k: &str| !gravity(k);
    let mut tasks = Vec::new();
    let rest = |extra: Vec<(String, u32, u32, f64, bool)>| -> Vec<(String, u32, u32, f64, bool)> {
        let mut s = extra;
        s.extend(segments(&toward, 0, DURATION_MS, false, None));
        s
    };
    tasks.push(Task {
        id: "rest-lit".into(),
        family: "discrimination",
        stimulus: rest(vec![]),
        window: (200, DURATION_MS),
        bins_from: ONSET_MS,
    });
    // Turned away from the lamp: the directional (PR-I) channels change.
    let mut s = segments(&toward, 0, ONSET_MS, false, Some(&light));
    s.extend(segments(&away, ONSET_MS, DURATION_MS, true, Some(&light)));
    s.extend(segments(&toward, 0, DURATION_MS, false, Some(&not_light)));
    tasks.push(Task {
        id: "turn-away".into(),
        family: "discrimination",
        stimulus: s,
        window: (ONSET_MS, DURATION_MS),
        bins_from: ONSET_MS,
    });
    tasks.push(Task {
        id: "dark".into(),
        family: "discrimination",
        stimulus: segments(&dark, 0, DURATION_MS, false, None),
        window: (200, DURATION_MS),
        bins_from: ONSET_MS,
    });
    // Shadow: the lamp dims to 0.2 at onset. PR-II (`off`, tau 150 ms)
    // report the relative dimming of an adapted level, in 50 ms steps.
    let mut s = segments(&toward, 0, ONSET_MS, false, Some(&light));
    s.extend(segments(
        &dim,
        ONSET_MS,
        DURATION_MS,
        true,
        Some(&is(&["PR-I", "PR-III"])),
    ));
    s.extend(segments(&toward, 0, DURATION_MS, false, Some(&not_light)));
    let tau = 0.15;
    let pr2: Vec<String> = class_of
        .iter()
        .filter(|(_, c)| c.0 == "PR-II")
        .map(|(k, _)| k.clone())
        .collect();
    for ch in &pr2 {
        // The body's irradiance on this receptor, lit and dimmed: both poses
        // report `off` = 0 (adapted), so use the lamp ratio (ambient term
        // included): relative dimming = 1 - 0.2.
        let e1 = 1.0;
        let e2 = 0.2;
        let mut t = ONSET_MS;
        while t < DURATION_MS {
            let mid = (t - ONSET_MS) as f64 / 1000.0 + 0.025;
            let y = e2 + (e1 - e2) * (-mid / tau).exp();
            let v = ((y - e2) / y).clamp(0.0, 1.0);
            if v > 0.01 {
                s.push((
                    ch.clone(),
                    t,
                    (t + 50).min(DURATION_MS),
                    (v * 1e4).round() / 1e4,
                    true,
                ));
            }
            t += 50;
        }
    }
    tasks.push(Task {
        id: "shadow".into(),
        family: "discrimination",
        stimulus: s,
        window: (ONSET_MS, DURATION_MS),
        bins_from: ONSET_MS,
    });
    for (id, p) in [
        ("head-down", &head_down),
        ("head-up", &head_up),
        ("roll-left", &roll_left),
        ("roll-right", &roll_right),
    ] {
        let mut s = segments(&toward, 0, ONSET_MS, false, Some(&gravity));
        s.extend(segments(p, ONSET_MS, DURATION_MS, true, Some(&gravity)));
        s.extend(segments(&toward, 0, DURATION_MS, false, Some(&not_gravity)));
        tasks.push(Task {
            id: id.into(),
            family: "discrimination",
            stimulus: s,
            window: (ONSET_MS, DURATION_MS),
            bins_from: ONSET_MS,
        });
    }
    let touch =
        |pick: &dyn Fn(&(String, String, String)) -> bool| -> Vec<(String, u32, u32, f64, bool)> {
            let mut s = rest(vec![]);
            for (ch, c) in &class_of {
                if pick(c) {
                    s.push((ch.clone(), ONSET_MS, ONSET_MS + 30, 1.0, true));
                }
            }
            s
        };
    tasks.push(Task {
        id: "touch-trunk-left".into(),
        family: "timing",
        stimulus: touch(&|c| c.0 == "RTEN" && c.1 == "L"),
        window: (ONSET_MS, DURATION_MS),
        bins_from: ONSET_MS,
    });
    tasks.push(Task {
        id: "touch-trunk-right".into(),
        family: "timing",
        stimulus: touch(&|c| c.0 == "RTEN" && c.1 == "R"),
        window: (ONSET_MS, DURATION_MS),
        bins_from: ONSET_MS,
    });
    tasks.push(Task {
        id: "touch-tail".into(),
        family: "timing",
        stimulus: touch(&|c| c.2.starts_with("tail_seg_")),
        window: (ONSET_MS, DURATION_MS),
        bins_from: ONSET_MS,
    });
    // Render TOML.
    let mut t = String::new();
    let _ = writeln!(
        t,
        "# SPDX-FileCopyrightText: masterkiga\n# SPDX-License-Identifier: MIT\n#\n# Licensed under the MIT License. See LICENSE in the project root.\n#"
    );
    let _ = writeln!(
        t,
        "# GENERATED by `ciona-sim suite` (tools/ciona-tadpole/src/suite.rs) from the ciona_tadpole"
    );
    let _ = writeln!(
        t,
        "# body record (stimuli = the body's own sensor readings at static poses). Open-loop"
    );
    let _ = writeln!(
        t,
        "# output-equivalence contract of the Ciona larva connectome network: per muscle output, the"
    );
    let _ = writeln!(
        t,
        "# response-window mean within 10 % + 0.02 and 20 ms bins of the first 300 ms within"
    );
    let _ = writeln!(
        t,
        "# 25 % + 0.05 of the intact network (paired seeds; cold start, frozen plasticity)."
    );
    let _ = writeln!(
        t,
        "# Conditions: lit rest, turning away from the lamp, dark, shadow (lamp dims to 0.2 with the"
    );
    let _ = writeln!(
        t,
        "# PR-II OFF transient), head-down/head-up/roll-left/roll-right (otolith), and 30 ms touches"
    );
    let _ = writeln!(
        t,
        "# of the left/right rostral trunk and of the tail. A simulated-body contract, not a claim"
    );
    let _ = writeln!(t, "# about larval behaviour.");
    let _ = writeln!(
        t,
        "schema_version = 1\nname = \"ciona-open-loop-v1\"\n\n[splits]\ndevelopment = [1, 2]\nlocked_validation = [101, 102, 103, 104]"
    );
    for task in &tasks {
        let _ = writeln!(
            t,
            "\n[[task]]\nid = \"{}\"\nfamily = \"{}\"\nduration_ms = {DURATION_MS}\njitter_ms = 4\nstimulus = [",
            task.id, task.family
        );
        for (ch, a, b, v, j) in &task.stimulus {
            let jit = if *j { ", jitter = true" } else { "" };
            let _ = writeln!(
                t,
                "  {{ channel = \"{ch}\", start_ms = {a}, end_ms = {b}, value = {v}{jit} }},"
            );
        }
        let _ = writeln!(t, "]\nmeasure = [");
        let mut crit = Vec::new();
        for o in &net.outputs {
            let name = format!("{o}_mean");
            let _ = writeln!(
                t,
                "  {{ name = \"{name}\", output = \"{o}\", start_ms = {}, end_ms = {}, stat = \"mean\" }},",
                task.window.0, task.window.1
            );
            crit.push(format!("  {{ measure = \"{name}\", op = \"within-reference\", amount = 0.1, value = 0.02 }},"));
            let mut a = task.bins_from;
            while a + BIN_MS <= (task.bins_from + BINNED_MS).min(DURATION_MS) {
                let name = format!("{o}_b{:03}", (a - task.bins_from) / BIN_MS);
                let _ = writeln!(
                    t,
                    "  {{ name = \"{name}\", output = \"{o}\", start_ms = {a}, end_ms = {}, stat = \"mean\" }},",
                    a + BIN_MS
                );
                crit.push(format!("  {{ measure = \"{name}\", op = \"within-reference\", amount = 0.25, value = 0.05 }},"));
                a += BIN_MS;
            }
        }
        let _ = writeln!(t, "]\ncriterion = [");
        for c in crit {
            let _ = writeln!(t, "{c}");
        }
        let _ = writeln!(t, "]");
    }
    Ok(t)
}
