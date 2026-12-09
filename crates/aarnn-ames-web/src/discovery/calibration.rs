// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Device-model calibration learnt from hardware measurements.
//!
//! Every hardware circuit record carries the frequency the device model
//! predicts from its capacitor codes and CAB clock and the frequency the
//! chip produced. Their ratio is the model's error for that chip and clock:
//! a constant ratio is a calibration offset (clock or capacitor ratio), a
//! ratio that moves with time is drift (temperature, ageing). Records are
//! grouped by board, chip and CAB clock; each group gets its mean, spread,
//! drift per day and a flag when the model is off or drifting. Simulated
//! records never enter.

use std::collections::BTreeMap;
use std::sync::Arc;

use aarnn_fpaa_orchestrator::circuit::Substrate;
use serde::Serialize;

use crate::store::CircuitEntry;

/// Mean model error above which a group is flagged (fraction).
pub const OFFSET_FLAG: f64 = 0.02;
/// Drift above which a group is flagged (fraction per day).
pub const DRIFT_FLAG: f64 = 0.005;
const MAX_POINTS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    pub unix_s: f64,
    pub ratio: f64,
    pub record: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group {
    pub board: String,
    pub chip: usize,
    pub f_cab_hz: Option<f64>,
    pub n: usize,
    /// Mean measured / predicted frequency.
    pub mean_ratio: f64,
    pub sd_ratio: f64,
    pub last_ratio: f64,
    /// Least-squares slope of the ratio against time, per day (three or
    /// more points over at least an hour).
    pub drift_per_day: Option<f64>,
    pub first_unix_s: f64,
    pub last_unix_s: f64,
    pub flags: Vec<String>,
    pub series: Vec<Point>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Calibration {
    pub groups: Vec<Group>,
    pub hardware_records: usize,
    pub flagged: usize,
    pub note: &'static str,
}

fn slope_per_day(points: &[Point]) -> Option<f64> {
    if points.len() < 3 {
        return None;
    }
    let t0 = points[0].unix_s;
    let span = points.last()?.unix_s - t0;
    if span < 3600.0 {
        return None;
    }
    let n = points.len() as f64;
    let xs: Vec<f64> = points.iter().map(|p| (p.unix_s - t0) / 86_400.0).collect();
    let mx = xs.iter().sum::<f64>() / n;
    let my = points.iter().map(|p| p.ratio).sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for (x, p) in xs.iter().zip(points) {
        sxy += (x - mx) * (p.ratio - my);
        sxx += (x - mx) * (x - mx);
    }
    (sxx > 0.0).then(|| sxy / sxx)
}

pub fn compute(records: &[Arc<CircuitEntry>]) -> Calibration {
    let mut groups: BTreeMap<(String, usize, String), Vec<Point>> = BTreeMap::new();
    let mut f_cab: BTreeMap<(String, usize, String), Option<f64>> = BTreeMap::new();
    let mut hw = 0;
    for e in records {
        let r = &e.record;
        if r.substrate != Substrate::FpaaHardware {
            continue;
        }
        hw += 1;
        let Some(pred) = r
            .behaviour
            .predicted_hz
            .filter(|p| p.is_finite() && *p > 0.0)
        else {
            continue;
        };
        let ratio = r.behaviour.measured_hz / pred;
        if !ratio.is_finite() {
            continue;
        }
        let board = r.fpaa.board_id.clone().unwrap_or_else(|| r.board.clone());
        let band = r
            .fpaa
            .f_cab_hz
            .map_or("unknown".to_string(), |f| format!("{f:.4e}"));
        let key = (board, r.fpaa.chip, band);
        f_cab.insert(key.clone(), r.fpaa.f_cab_hz);
        groups.entry(key).or_default().push(Point {
            unix_s: r.logged_unix_s,
            ratio,
            record: e.id.clone(),
        });
    }
    let mut out = Vec::new();
    for (key, mut pts) in groups {
        pts.sort_by(|a, b| a.unix_s.total_cmp(&b.unix_s));
        let n = pts.len();
        let mean = pts.iter().map(|p| p.ratio).sum::<f64>() / n as f64;
        let sd = if n > 1 {
            (pts.iter().map(|p| (p.ratio - mean).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt()
        } else {
            0.0
        };
        let drift = slope_per_day(&pts);
        let mut flags = Vec::new();
        if (mean - 1.0).abs() > OFFSET_FLAG {
            flags.push(format!(
                "the model is off by {:+.2} % on this chip and clock: recalibrate (clock or capacitor ratio)",
                100.0 * (mean - 1.0)
            ));
        }
        if let Some(d) = drift.filter(|d| d.abs() > DRIFT_FLAG) {
            flags.push(format!("drifting {:+.3} % per day", 100.0 * d));
        }
        let (first, last) = (pts[0].unix_s, pts[n - 1].unix_s);
        let last_ratio = pts[n - 1].ratio;
        if pts.len() > MAX_POINTS {
            pts.drain(..pts.len() - MAX_POINTS);
        }
        out.push(Group {
            f_cab_hz: f_cab.get(&key).copied().flatten(),
            board: key.0,
            chip: key.1,
            n,
            mean_ratio: mean,
            sd_ratio: sd,
            last_ratio,
            drift_per_day: drift,
            first_unix_s: first,
            last_unix_s: last,
            flags,
            series: pts,
        });
    }
    let flagged = out.iter().filter(|g| !g.flags.is_empty()).count();
    Calibration {
        groups: out,
        hardware_records: hw,
        flagged,
        note: "Measured over predicted oscillator frequency per board, chip and CAB clock, from \
               hardware circuit records only. Leak and capacitor-code calibration need a HIL \
               window (see the discovery design).",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_is_the_slope_per_day() {
        let pts: Vec<Point> = (0..5)
            .map(|i| Point {
                unix_s: 86_400.0 * f64::from(i),
                ratio: 1.0 + 0.01 * f64::from(i),
                record: String::new(),
            })
            .collect();
        let s = slope_per_day(&pts).unwrap();
        assert!((s - 0.01).abs() < 1e-12, "{s}");
        assert!(slope_per_day(&pts[..2]).is_none());
        let close: Vec<Point> = pts
            .iter()
            .map(|p| Point {
                unix_s: p.unix_s / 1000.0,
                ..p.clone()
            })
            .collect();
        assert!(slope_per_day(&close).is_none(), "under an hour");
    }
}
