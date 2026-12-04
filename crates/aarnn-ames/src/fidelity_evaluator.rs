// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Fidelity evaluator (AMES module `fidelity-evaluator`).
//!
//! Compares an implementation's responses with the biological reference on
//! the same stimuli and returns two independent verdicts (spec section 6):
//!
//! - **biological fidelity**: spike timing, somatic and dendritic membrane
//!   trajectories, adaptation, F-I curve, dendritic integration and
//!   perturbation response all within tolerance;
//! - **functional equivalence**: input/output spike behaviour only
//!   (coincidence and rate on synaptic drive). Passing it says nothing about
//!   membrane, dendrites or adaptation, and is never reported as mimicry.
//!
//! Verdicts are only issued on the held-out split; the optimiser receives
//! the scalar mismatch indices computed on the training split.
//!
//! Metrics:
//! - coincidence factor Gamma (Kistler, Gerstner and van Hemmen 1997, Neural
//!   Comput 9:1015), window +-2 ms, one-to-one matching;
//! - van Rossum distance (van Rossum 2001, Neural Comput 13:751), tau 10 ms,
//!   D^2 reported per reference spike;
//! - membrane RMSE with +-(2, 6) ms spike windows excised (soma) and over the
//!   whole trace (dendrites);
//! - adaptation index (mean of (ISI_k+1 - ISI_k)/(ISI_k+1 + ISI_k));
//! - F-I relative error with a 5 Hz floor;
//! - peak somatic/dendritic depolarisation for synchronous and asynchronous
//!   clustered input;
//! - perturbation response: spike advance after a 1 ms pulse, each
//!   implementation against its own unperturbed run.

use serde::{Deserialize, Serialize};

use crate::electrophysiology_model::Trace;
use crate::error::{AmesError, Result};
use crate::stimulus::{Protocol, Split, Suite};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceThresholds {
    pub coincidence_window_ms: f64,
    pub van_rossum_tau_ms: f64,
    pub bio_min_coincidence: f64,
    pub bio_max_van_rossum_per_spike: f64,
    pub bio_max_rate_rel_err: f64,
    pub bio_max_soma_rmse_mv: f64,
    pub bio_max_dendrite_rmse_mv: f64,
    pub bio_max_adaptation_err: f64,
    pub bio_max_fi_rel_err: f64,
    pub bio_max_dendritic_integration_rel_err: f64,
    pub bio_max_perturbation_err: f64,
    pub func_min_coincidence: f64,
    pub func_max_rate_rel_err: f64,
}

impl Default for AcceptanceThresholds {
    /// Defaults are deliberately strict for a deterministic reference (no
    /// intrinsic trial-to-trial variability to normalise by). Good published
    /// single-neuron models reach Gamma ~0.6-0.9 against noisy recordings
    /// (Jolivet et al. 2008, J Neurosci Methods 169:417). Owner-adjustable.
    fn default() -> Self {
        Self {
            coincidence_window_ms: 2.0,
            van_rossum_tau_ms: 10.0,
            bio_min_coincidence: 0.80,
            bio_max_van_rossum_per_spike: 0.30,
            bio_max_rate_rel_err: 0.10,
            bio_max_soma_rmse_mv: 2.0,
            bio_max_dendrite_rmse_mv: 2.0,
            bio_max_adaptation_err: 0.05,
            bio_max_fi_rel_err: 0.10,
            bio_max_dendritic_integration_rel_err: 0.15,
            bio_max_perturbation_err: 0.10,
            func_min_coincidence: 0.60,
            func_max_rate_rel_err: 0.20,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StimulusMetrics {
    pub stimulus: String,
    pub ref_spikes: usize,
    pub cand_spikes: usize,
    pub coincidence: Option<f64>,
    pub van_rossum_per_spike: Option<f64>,
    pub soma_rmse_mv: Option<f64>,
    pub dendrite_rmse_mv: Option<f64>,
    pub spike_time_mae_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Metrics {
    pub coincidence: f64,
    pub coincidence_min: f64,
    pub van_rossum_per_spike: f64,
    pub rate_rel_err: f64,
    pub soma_rmse_mv: f64,
    pub dendrite_rmse_mv: f64,
    pub adaptation_err: f64,
    pub fi_rel_err: f64,
    pub dendritic_integration_rel_err: f64,
    pub perturbation_err: f64,
    pub spike_time_mae_ms: f64,
    pub saturation_fraction: f64,
    pub per_stimulus: Vec<StimulusMetrics>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub pass: bool,
    pub failures: Vec<String>,
    pub split: Split,
    pub suite_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FidelityReport {
    pub metrics: Metrics,
    /// Worst normalised biological mismatch (max over metric / threshold;
    /// <= 1 means every biological metric is within tolerance). A maximum,
    /// not a weighted sum: no metric can buy slack for another.
    pub bio_mismatch: f64,
    /// Worst normalised functional (I/O) mismatch.
    pub functional_mismatch: f64,
    pub biological: Verdict,
    pub functional: Verdict,
}

/// One-to-one greedy matching in time order within +-window.
/// Returns (matches, mean |dt| of matched pairs).
pub fn match_spikes(r: &[f64], c: &[f64], window: f64) -> (usize, f64) {
    let mut used = vec![false; c.len()];
    let mut start = 0usize;
    let mut n = 0usize;
    let mut err = 0.0;
    for &t in r {
        while start < c.len() && c[start] < t - window {
            start += 1;
        }
        let mut best: Option<(usize, f64)> = None;
        let mut j = start;
        while j < c.len() && c[j] <= t + window {
            if !used[j] {
                let d = (c[j] - t).abs();
                if best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((j, d));
                }
            }
            j += 1;
        }
        if let Some((j, d)) = best {
            used[j] = true;
            n += 1;
            err += d;
        }
    }
    (n, if n > 0 { err / n as f64 } else { f64::NAN })
}

/// Coincidence factor Gamma (Kistler et al. 1997).
pub fn coincidence_factor(r: &[f64], c: &[f64], window: f64, duration_ms: f64) -> f64 {
    if r.is_empty() && c.is_empty() {
        return 1.0;
    }
    if r.is_empty() || c.is_empty() || duration_ms <= 0.0 {
        return 0.0;
    }
    let (n, _) = match_spikes(r, c, window);
    let nu = c.len() as f64 / duration_ms;
    let expected = 2.0 * nu * window * r.len() as f64;
    let norm = 1.0 - 2.0 * nu * window;
    if norm <= 1e-9 {
        return 0.0;
    }
    ((n as f64 - expected) / (0.5 * (r.len() + c.len()) as f64)) / norm
}

fn kernel_sum(a: &[f64], b: &[f64], tau: f64) -> f64 {
    let mut s = 0.0;
    let mut start = 0usize;
    let reach = 10.0 * tau;
    for &x in a {
        while start < b.len() && b[start] < x - reach {
            start += 1;
        }
        let mut j = start;
        while j < b.len() && b[j] <= x + reach {
            s += (-(x - b[j]).abs() / tau).exp();
            j += 1;
        }
    }
    s
}

/// van Rossum distance squared (exponential kernel, D^2 = 1/2 per unmatched
/// spike). Pairs further apart than 10 tau are ignored (< 5e-5 each).
pub fn van_rossum_sq(r: &[f64], c: &[f64], tau: f64) -> f64 {
    (0.5 * (kernel_sum(r, r, tau) + kernel_sum(c, c, tau) - 2.0 * kernel_sum(r, c, tau))).max(0.0)
}

/// Adaptation index; `None` with fewer than three ISIs.
pub fn adaptation_index(spikes: &[f64]) -> Option<f64> {
    let isi: Vec<f64> = spikes.windows(2).map(|w| w[1] - w[0]).collect();
    if isi.len() < 3 {
        return None;
    }
    let v: Vec<f64> = isi
        .windows(2)
        .map(|w| (w[1] - w[0]) / (w[1] + w[0]).max(1e-9))
        .collect();
    Some(v.iter().sum::<f64>() / v.len() as f64)
}

fn excised_rmse(r: &Trace, c: &Trace) -> Option<f64> {
    let n = r.soma_v.len().min(c.soma_v.len());
    if n == 0 {
        return None;
    }
    let dt = r.record_dt_ms;
    let mut mask = vec![true; n];
    for &t in r.spikes_ms.iter().chain(c.spikes_ms.iter()) {
        let lo = ((t - 2.0) / dt).floor().max(0.0) as usize;
        let hi = (((t + 6.0) / dt).ceil() as usize).min(n);
        for m in mask.iter_mut().take(hi).skip(lo) {
            *m = false;
        }
    }
    let (mut s, mut k) = (0.0, 0usize);
    for ((m, a), b) in mask.iter().zip(&r.soma_v).zip(&c.soma_v) {
        if *m {
            let d = f64::from(*a) - f64::from(*b);
            s += d * d;
            k += 1;
        }
    }
    (k > 0).then(|| (s / k as f64).sqrt())
}

fn dendrite_rmse(r: &Trace, c: &Trace) -> Option<f64> {
    if r.comp_v.is_empty() {
        return None;
    }
    if c.comp_v.len() != r.comp_v.len() {
        return Some(f64::MAX);
    }
    let (mut s, mut k) = (0.0, 0usize);
    for (a, b) in r.comp_v.iter().zip(&c.comp_v) {
        for (x, y) in a.iter().zip(b) {
            let d = f64::from(*x) - f64::from(*y);
            s += d * d;
            k += 1;
        }
    }
    (k > 0).then(|| (s / k as f64).sqrt())
}

fn peak_depolarisation(v: &[f32], rest: f64) -> f64 {
    v.iter().map(|x| f64::from(*x) - rest).fold(0.0, f64::max)
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn first_after(s: &[f64], t: f64) -> Option<f64> {
    s.iter().copied().find(|&x| x > t)
}

fn mean_isi(s: &[f64], from: f64) -> Option<f64> {
    let w: Vec<f64> = s.iter().copied().filter(|&x| x >= from).collect();
    (w.len() >= 2).then(|| (w[w.len() - 1] - w[0]) / (w.len() - 1) as f64)
}

/// What the evaluator needs to know about the reference structure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalContext {
    pub rest_mv: f64,
    /// Branch of each reference compartment.
    pub comp_branch: Vec<u32>,
}

impl EvalContext {
    pub fn of(spec: &crate::biological_reference::NeuronSpec) -> Self {
        Self {
            rest_mv: spec.rest_mv,
            comp_branch: spec.compartments.iter().map(|c| c.branch).collect(),
        }
    }
}

/// Compare candidate traces with reference traces on one suite.
pub fn evaluate(
    suite: &Suite,
    reference: &[Trace],
    candidate: &[Trace],
    ctx: &EvalContext,
    th: &AcceptanceThresholds,
) -> Result<FidelityReport> {
    let rest_mv = ctx.rest_mv;
    if reference.len() != suite.stimuli.len() || candidate.len() != suite.stimuli.len() {
        return Err(AmesError::invalid(format!(
            "trace count mismatch: suite {}, reference {}, candidate {}",
            suite.stimuli.len(),
            reference.len(),
            candidate.len()
        )));
    }
    let mut m = Metrics {
        coincidence_min: 1.0,
        ..Default::default()
    };
    let (mut gam, mut vr, mut rate, mut soma, mut dend, mut mae) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut adapt, mut fi, mut di, mut prc) = (vec![], vec![], vec![], vec![]);
    let mut sat = 0.0f64;
    for (i, st) in suite.stimuli.iter().enumerate() {
        let (r, c) = (&reference[i], &candidate[i]);
        sat = sat.max(c.saturation_fraction);
        let mut sm = StimulusMetrics {
            stimulus: st.id.clone(),
            ref_spikes: r.spikes_ms.len(),
            cand_spikes: c.spikes_ms.len(),
            ..Default::default()
        };
        match &st.protocol {
            Protocol::SynapticDrive { .. } => {
                let g = coincidence_factor(
                    &r.spikes_ms,
                    &c.spikes_ms,
                    th.coincidence_window_ms,
                    st.duration_ms,
                );
                let v = van_rossum_sq(&r.spikes_ms, &c.spikes_ms, th.van_rossum_tau_ms)
                    / (r.spikes_ms.len().max(1) as f64);
                let (_, e) = match_spikes(&r.spikes_ms, &c.spikes_ms, th.coincidence_window_ms);
                gam.push(g);
                m.coincidence_min = m.coincidence_min.min(g);
                vr.push(v);
                rate.push(
                    (r.spikes_ms.len() as f64 - c.spikes_ms.len() as f64).abs()
                        / (r.spikes_ms.len().max(1) as f64),
                );
                if e.is_finite() {
                    mae.push(e);
                }
                sm.coincidence = Some(g);
                sm.van_rossum_per_spike = Some(v);
                sm.spike_time_mae_ms = e.is_finite().then_some(e);
                if let Some(x) = excised_rmse(r, c) {
                    soma.push(x);
                    sm.soma_rmse_mv = Some(x);
                }
                if let Some(x) = dendrite_rmse(r, c) {
                    dend.push(x);
                    sm.dendrite_rmse_mv = Some(x);
                }
            }
            Protocol::CurrentStep { .. } => {
                let dur = st
                    .currents
                    .first()
                    .map(|p| p.end_ms - p.start_ms)
                    .unwrap_or(st.duration_ms)
                    / 1000.0;
                let fr = r.spikes_ms.len() as f64 / dur;
                let fc = c.spikes_ms.len() as f64 / dur;
                fi.push((fc - fr).abs() / fr.max(5.0));
                if let Some(ar) = adaptation_index(&r.spikes_ms) {
                    adapt.push(match adaptation_index(&c.spikes_ms) {
                        Some(ac) => (ac - ar).abs(),
                        None => 1.0,
                    });
                }
                let (_, e) = match_spikes(&r.spikes_ms, &c.spikes_ms, th.coincidence_window_ms);
                if e.is_finite() {
                    mae.push(e);
                }
            }
            Protocol::DendriticIntegration { branch, .. } => {
                let pr = peak_depolarisation(&r.soma_v, rest_mv);
                let pc = peak_depolarisation(&c.soma_v, rest_mv);
                di.push((pc - pr).abs() / pr.max(0.5));
                // Distal compartment of the stimulated branch.
                if let Some((idx, _)) = r
                    .comp_v
                    .iter()
                    .enumerate()
                    .rfind(|(k, _)| ctx.comp_branch.get(*k) == Some(branch))
                {
                    let dr = peak_depolarisation(&r.comp_v[idx], rest_mv);
                    let dc = c
                        .comp_v
                        .get(idx)
                        .map(|x| peak_depolarisation(x, rest_mv))
                        .unwrap_or(0.0);
                    di.push((dc - dr).abs() / dr.max(0.5));
                }
                if let Some(x) = excised_rmse(r, c) {
                    soma.push(x);
                    sm.soma_rmse_mv = Some(x);
                }
                if let Some(x) = dendrite_rmse(r, c) {
                    dend.push(x);
                    sm.dendrite_rmse_mv = Some(x);
                }
            }
            Protocol::Perturbation {
                tonic,
                phase: Some(_),
                ..
            } => {
                let Some(base) = suite.stimuli.iter().position(|s| {
                    matches!(&s.protocol, Protocol::Perturbation { tonic: t, phase: None, .. } if t == tonic)
                }) else {
                    continue;
                };
                let tp = st.currents.get(1).map(|p| p.start_ms).unwrap_or(0.0);
                let adv = |pert: &Trace, unp: &Trace| -> Option<f64> {
                    let t0 = first_after(&unp.spikes_ms, tp)?;
                    let t1 = first_after(&pert.spikes_ms, tp)?;
                    let period = mean_isi(&unp.spikes_ms, 200.0)?;
                    Some((t0 - t1) / period)
                };
                match (adv(r, &reference[base]), adv(c, &candidate[base])) {
                    (Some(a), Some(b)) => prc.push((a - b).abs()),
                    (Some(_), None) => prc.push(1.0),
                    _ => {}
                }
            }
            Protocol::Perturbation { phase: None, .. } => {}
        }
        m.per_stimulus.push(sm);
    }
    m.coincidence = mean(&gam);
    m.van_rossum_per_spike = mean(&vr);
    m.rate_rel_err = mean(&rate);
    m.soma_rmse_mv = mean(&soma);
    m.dendrite_rmse_mv = if dend.iter().any(|x| !x.is_finite()) {
        f64::MAX
    } else {
        mean(&dend)
    };
    m.adaptation_err = mean(&adapt);
    m.fi_rel_err = mean(&fi);
    m.dendritic_integration_rel_err = mean(&di);
    m.perturbation_err = mean(&prc);
    m.spike_time_mae_ms = if mae.is_empty() {
        th.coincidence_window_ms
    } else {
        mean(&mae)
    };
    m.saturation_fraction = sat;
    if gam.is_empty() {
        m.coincidence_min = 0.0;
    }

    let bio_terms = [
        (
            "coincidence",
            (1.0 - m.coincidence_min) / (1.0 - th.bio_min_coincidence).max(1e-9),
        ),
        (
            "van_rossum_per_spike",
            m.van_rossum_per_spike / th.bio_max_van_rossum_per_spike,
        ),
        ("rate_rel_err", m.rate_rel_err / th.bio_max_rate_rel_err),
        ("soma_rmse_mv", m.soma_rmse_mv / th.bio_max_soma_rmse_mv),
        (
            "dendrite_rmse_mv",
            m.dendrite_rmse_mv / th.bio_max_dendrite_rmse_mv,
        ),
        (
            "adaptation_err",
            m.adaptation_err / th.bio_max_adaptation_err,
        ),
        ("fi_rel_err", m.fi_rel_err / th.bio_max_fi_rel_err),
        (
            "dendritic_integration_rel_err",
            m.dendritic_integration_rel_err / th.bio_max_dendritic_integration_rel_err,
        ),
        (
            "perturbation_err",
            m.perturbation_err / th.bio_max_perturbation_err,
        ),
    ];
    let func_terms = [
        (
            "coincidence",
            (1.0 - m.coincidence_min) / (1.0 - th.func_min_coincidence).max(1e-9),
        ),
        ("rate_rel_err", m.rate_rel_err / th.func_max_rate_rel_err),
    ];
    let worst = |terms: &[(&str, f64)]| {
        terms
            .iter()
            .map(|(_, x)| if x.is_finite() { *x } else { 1e9 })
            .fold(0.0, f64::max)
    };
    let fails = |terms: &[(&str, f64)]| -> Vec<String> {
        terms
            .iter()
            .filter(|(_, x)| !(x.is_finite() && *x <= 1.0))
            .map(|(n, x)| format!("{n} at {x:.2}x tolerance"))
            .collect()
    };
    let verdict = |failures: Vec<String>| Verdict {
        pass: failures.is_empty(),
        failures,
        split: suite.split,
        suite_hash: suite.hash.clone(),
    };
    Ok(FidelityReport {
        bio_mismatch: worst(&bio_terms),
        functional_mismatch: worst(&func_terms),
        biological: verdict(fails(&bio_terms)),
        functional: verdict(fails(&func_terms)),
        metrics: m,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coincidence_identical_is_one_and_random_is_near_zero() {
        let a: Vec<f64> = (0..50).map(|i| 20.0 * i as f64 + 3.0).collect();
        assert!((coincidence_factor(&a, &a, 2.0, 1000.0) - 1.0).abs() < 1e-9);
        let b: Vec<f64> = a.iter().map(|t| t + 10.0).collect();
        assert!(coincidence_factor(&a, &b, 2.0, 1000.0) < 0.05);
        assert_eq!(coincidence_factor(&[], &[], 2.0, 100.0), 1.0);
        assert_eq!(coincidence_factor(&a, &[], 2.0, 100.0), 0.0);
    }

    #[test]
    fn van_rossum_half_per_missing_spike() {
        let a = vec![10.0, 200.0, 400.0];
        assert!(van_rossum_sq(&a, &a, 10.0) < 1e-12);
        let d = van_rossum_sq(&a, &a[..2], 10.0);
        assert!((d - 0.5).abs() < 1e-6, "{d}");
    }

    #[test]
    fn adaptation_index_sign() {
        let adapting = vec![0.0, 10.0, 25.0, 45.0, 70.0];
        assert!(adaptation_index(&adapting).unwrap() > 0.0);
        let regular = vec![0.0, 10.0, 20.0, 30.0, 40.0];
        assert!(adaptation_index(&regular).unwrap().abs() < 1e-12);
        assert!(adaptation_index(&[0.0, 1.0]).is_none());
    }
}
