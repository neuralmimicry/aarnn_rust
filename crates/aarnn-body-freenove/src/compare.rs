// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Real run versus twin run: per-channel and per-joint error, correlation,
//! lag and gait frequency, for the sim-to-real gap.
//!
//! The usual pairing: record a real run, serve its brain outputs with
//! `aarnn-freenove replay-brain`, run the MuJoCo twin in lock step against
//! that brain with a trace (`aarnn-mujoco --profile hexapod --trace T`),
//! then `aarnn-freenove compare REAL.jsonl T`. Both runs then received the
//! same motor commands, so the differences are the body's.
//!
//! Every channel is reported with its provenance: an estimate compared with
//! the twin's measurement is a check of the estimate, not of the robot.
use crate::record::read_jsonl;
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Series {
    pub name: String,
    pub provenance: String,
    pub samples: usize,
    pub rmse: f64,
    pub correlation: Option<f64>,
    /// Real lags the twin by this much at best alignment (s, +-0.3 s).
    pub lag_s: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Report {
    pub real: String,
    pub twin: String,
    pub overlap_s: f64,
    pub sensors: Vec<Series>,
    /// Joint angles in degrees: real efference copy (or command) vs twin.
    pub joints: Vec<Series>,
    pub gait_hz_real: Option<f64>,
    pub gait_hz_twin: Option<f64>,
    pub notes: Vec<String>,
}

/// Time-stamped vectors.
struct Run {
    t: Vec<f64>,
    sensors: Vec<Vec<f64>>,
    joints: Vec<Vec<f64>>,
}

fn rows_of(rows: &[Value], joints_key: &str) -> Run {
    let mut run = Run {
        t: Vec::new(),
        sensors: Vec::new(),
        joints: Vec::new(),
    };
    for r in rows {
        let Some(t) = r["time_s"].as_f64() else {
            continue;
        };
        let vec = |k: &str| -> Vec<f64> {
            r[k].as_array()
                .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect())
                .unwrap_or_default()
        };
        run.t.push(t);
        run.sensors.push(vec("sensors"));
        run.joints.push(vec(joints_key));
    }
    run
}

/// Linear interpolation of column `k` of `v` at time `t`.
fn at(times: &[f64], v: &[Vec<f64>], k: usize, t: f64) -> Option<f64> {
    if times.is_empty() || t < times[0] || t > *times.last()? {
        return None;
    }
    let i = times.partition_point(|x| *x < t);
    let get = |j: usize| {
        v.get(j)
            .and_then(|row| row.get(k))
            .copied()
            .filter(|x| x.is_finite())
    };
    if i == 0 {
        return get(0);
    }
    let (t0, t1) = (times[i - 1], times[i.min(times.len() - 1)]);
    let (a, b) = (get(i - 1)?, get(i.min(times.len() - 1))?);
    if t1 <= t0 {
        return Some(a);
    }
    Some(a + (b - a) * (t - t0) / (t1 - t0))
}

fn stats(a: &[f64], b: &[f64]) -> (f64, Option<f64>) {
    let n = a.len().min(b.len());
    if n == 0 {
        return (f64::NAN, None);
    }
    let rmse = (a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>() / n as f64).sqrt();
    let ma = a.iter().sum::<f64>() / n as f64;
    let mb = b.iter().sum::<f64>() / n as f64;
    let (mut sab, mut saa, mut sbb) = (0., 0., 0.);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma) * (x - ma);
        sbb += (y - mb) * (y - mb);
    }
    let corr = (saa > 1e-12 && sbb > 1e-12).then(|| sab / (saa * sbb).sqrt());
    (rmse, corr)
}

fn series(
    name: &str,
    provenance: &str,
    real: &Run,
    twin: &Run,
    pick: impl Fn(&Run) -> &Vec<Vec<f64>>,
    k: usize,
    scale: f64,
) -> Option<Series> {
    let lo = real.t.first()?.max(*twin.t.first()?);
    let hi = real.t.last()?.min(*twin.t.last()?);
    if hi <= lo {
        return None;
    }
    let sample = |shift: f64| -> (Vec<f64>, Vec<f64>) {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for (i, &t) in real.t.iter().enumerate() {
            if t < lo || t > hi {
                continue;
            }
            let Some(x) = pick(real)
                .get(i)
                .and_then(|r| r.get(k))
                .copied()
                .filter(|x| x.is_finite())
            else {
                continue;
            };
            if let Some(y) = at(&twin.t, pick(twin), k, t - shift) {
                a.push(x * scale);
                b.push(y * scale);
            }
        }
        (a, b)
    };
    let (a, b) = sample(0.);
    if a.is_empty() {
        return None;
    }
    let (rmse, correlation) = stats(&a, &b);
    let mut lag_s = 0.;
    let mut best = correlation.unwrap_or(f64::NEG_INFINITY);
    for step in -15..=15 {
        let shift = step as f64 * 0.02;
        let (a, b) = sample(shift);
        if let (_, Some(c)) = stats(&a, &b)
            && c > best + 1e-9
        {
            best = c;
            lag_s = shift;
        }
    }
    Some(Series {
        name: name.into(),
        provenance: provenance.into(),
        samples: a.len(),
        rmse,
        correlation,
        lag_s,
    })
}

/// Dominant oscillation frequency of a joint from mean crossings.
fn gait_hz(t: &[f64], v: &[Vec<f64>], k: usize) -> Option<f64> {
    let x: Vec<(f64, f64)> = t
        .iter()
        .zip(v)
        .filter_map(|(t, r)| r.get(k).copied().filter(|x| x.is_finite()).map(|x| (*t, x)))
        .collect();
    if x.len() < 8 {
        return None;
    }
    let mean = x.iter().map(|p| p.1).sum::<f64>() / x.len() as f64;
    let amp = x.iter().map(|p| (p.1 - mean).abs()).fold(0., f64::max);
    if amp < 1e-3 {
        return None;
    }
    let mut ups = Vec::new();
    for w in x.windows(2) {
        if w[0].1 < mean && w[1].1 >= mean {
            ups.push(w[1].0);
        }
    }
    (ups.len() >= 3).then(|| (ups.len() - 1) as f64 / (ups.last().unwrap() - ups[0]))
}

/// Compare a real recording with a twin trace.
pub fn compare(real_path: &Path, twin_path: &Path) -> Result<Report, String> {
    let (rh, rrows) = read_jsonl(real_path)?;
    let (th, trows) = read_jsonl(twin_path)?;
    if rh["schema"] != crate::record::SCHEMA {
        return Err(format!(
            "{}: not an aarnn-freenove recording",
            real_path.display()
        ));
    }
    let names: Vec<String> = rh["sensor_names"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let twin_names: Vec<String> = th["sensor_names"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut notes = Vec::new();
    if !twin_names.is_empty() && twin_names != names {
        return Err("the twin trace has a different sensor list".into());
    }
    if th["io_digest"]
        .as_str()
        .is_some_and(|d| Some(d) != rh["io_digest"].as_str())
    {
        notes.push("io digests differ: the runs used different body records".into());
    }
    let provenance: Vec<String> = rh["channels"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| c["provenance"].as_str().unwrap_or("?").to_string())
                .collect()
        })
        .unwrap_or_default();
    let real = rows_of(&rrows, "joint_q");
    let twin = rows_of(&trows, "joint_q");
    // Align clocks: both start at their first row.
    let shift = |r: Run| -> Run {
        let t0 = r.t.first().copied().unwrap_or(0.);
        Run {
            t: r.t.iter().map(|t| t - t0).collect(),
            ..r
        }
    };
    let (real, twin) = (shift(real), shift(twin));
    let overlap_s = match (real.t.last(), twin.t.last()) {
        (Some(a), Some(b)) => a.min(*b),
        _ => 0.,
    };
    let sensors = names
        .iter()
        .enumerate()
        .filter_map(|(k, n)| {
            series(
                n,
                provenance.get(k).map(String::as_str).unwrap_or("?"),
                &real,
                &twin,
                |r| &r.sensors,
                k,
                1.,
            )
        })
        .collect();
    let joint_names: Vec<String> = rh["output_names"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let joints = joint_names
        .iter()
        .enumerate()
        .filter_map(|(k, n)| {
            series(
                n,
                "estimated",
                &real,
                &twin,
                |r| &r.joints,
                k,
                180. / std::f64::consts::PI,
            )
        })
        .collect();
    if twin.joints.iter().all(Vec::is_empty) {
        notes.push("the twin trace has no joint_q rows".into());
    }
    Ok(Report {
        real: real_path.display().to_string(),
        twin: twin_path.display().to_string(),
        overlap_s,
        sensors,
        joints,
        gait_hz_real: gait_hz(&real.t, &real.joints, 0),
        gait_hz_twin: gait_hz(&twin.t, &twin.joints, 0),
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_delayed_copy_is_found_with_its_lag_and_frequency() {
        let dir =
            std::env::temp_dir().join(format!("aarnn-freenove-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names: Vec<String> = (0..2).map(|i| format!("s{i}")).collect();
        let joints: Vec<String> = (0..1).map(|i| format!("j{i}")).collect();
        let write = |path: &Path, schema: &str, delay: f64| {
            let mut out = String::new();
            out.push_str(
                &serde_json::json!({"schema": schema, "sensor_names": names, "output_names": joints,
                    "channels": [{"provenance": "measured"}, {"provenance": "estimated"}]})
                .to_string(),
            );
            out.push('\n');
            for i in 0..500 {
                let t = i as f64 * 0.02;
                let q = (2. * std::f64::consts::PI * 1.25 * (t - delay)).sin() * 0.3;
                out.push_str(
                    &serde_json::json!({"time_s": t, "sensors": [0.5 + q, 0.5], "joint_q": [q]})
                        .to_string(),
                );
                out.push('\n');
            }
            std::fs::write(path, out).unwrap();
        };
        let (r, t) = (dir.join("real.jsonl"), dir.join("twin.jsonl"));
        write(&r, crate::record::SCHEMA, 0.06);
        write(&t, "aarnn-mujoco-trace-v2", 0.);
        let rep = compare(&r, &t).unwrap();
        let j = &rep.joints[0];
        assert!((j.lag_s - 0.06).abs() < 0.011, "{j:?}");
        assert!((rep.gait_hz_real.unwrap() - 1.25).abs() < 0.02);
        assert_eq!(rep.sensors.len(), 2);
        assert_eq!(rep.sensors[0].provenance, "measured");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
