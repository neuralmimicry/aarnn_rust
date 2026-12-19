// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Plausible soma positions. A position far outside the body is a tracing
//! or registration error, not a place: in BANC v888 three sensory cells sit
//! at y 3.7-3.8 mm and z 11.8-12.5 mm, against a body 0.9 x 1.1 x 0.3 mm
//! across, and they alone stretch the normalised frame from 567 to 6,592 um
//! per unit. Such a position counts as missing.

use serde::Serialize;

/// Lower quantile of the envelope (upper: `1 - LOW_QUANTILE`).
pub const LOW_QUANTILE: f64 = 0.001;
/// Widening on each side, as a fraction of the quantile range.
pub const WIDEN: f64 = 0.5;

/// Per axis, the `[LOW_QUANTILE, 1 - LOW_QUANTILE]` range of the measured
/// positions widened by `WIDEN` of that range on each side. On BANC v888 it
/// excludes exactly the three cells above; on the male CNS v1.0 somata,
/// none.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Envelope {
    /// `[min, max]` per axis, in the positions' own unit.
    pub bounds: [[f64; 2]; 3],
}

impl Envelope {
    /// The envelope of `points`; `None` without points.
    pub fn of(points: &[[f64; 3]]) -> Option<Envelope> {
        if points.is_empty() {
            return None;
        }
        let mut bounds = [[0.0; 2]; 3];
        for (a, b) in bounds.iter_mut().enumerate() {
            let mut v: Vec<f64> = points.iter().map(|p| p[a]).collect();
            v.sort_by(f64::total_cmp);
            let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
            let (lo, hi) = (q(LOW_QUANTILE), q(1.0 - LOW_QUANTILE));
            let w = WIDEN * (hi - lo);
            *b = [lo - w, hi + w];
        }
        Some(Envelope { bounds })
    }

    pub fn contains(&self, p: [f64; 3]) -> bool {
        (0..3).all(|a| p[a] >= self.bounds[a][0] && p[a] <= self.bounds[a][1])
    }

    /// The rule, for reports and frames.
    pub fn rule() -> String {
        format!(
            "a position outside the {:.1}-{:.1} % range of the measured positions, widened by \
             {:.0} % of that range on each side, counts as missing",
            LOW_QUANTILE * 100.0,
            (1.0 - LOW_QUANTILE) * 100.0,
            WIDEN * 100.0
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cell kilometres away is out; the spread of real cells is in.
    #[test]
    fn far_outliers_fall_outside_the_envelope() {
        let mut pts: Vec<[f64; 3]> = (0..5000)
            .map(|i| {
                let f = i as f64;
                [f % 100.0, (f * 7.0) % 300.0, (f * 13.0) % 50.0]
            })
            .collect();
        pts.push([90.0, 3_800.0, 12_000.0]);
        let e = Envelope::of(&pts).unwrap();
        assert!(!e.contains([90.0, 3_800.0, 12_000.0]));
        assert_eq!(pts.iter().filter(|p| !e.contains(**p)).count(), 1);
        assert!(e.contains([0.0, 0.0, 0.0]) && e.contains([99.0, 299.0, 49.0]));
        // All at one place: everything at that place is in.
        let one = Envelope::of(&[[1.0, 2.0, 3.0]; 4]).unwrap();
        assert!(one.contains([1.0, 2.0, 3.0]));
        assert!(Envelope::of(&[]).is_none());
    }
}
