// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAA calibration (AMES module `fpaa-calibration`).
//!
//! Calibration turns a device instance's measured non-idealities into
//! [`CalibrationParam`]s on the circuit (offset trims, gain corrections) and
//! records them in the phenotype registry.
//!
//! Phase 1: [`SimulatedCalibrator`] measures each analogue integrator's
//! resting output on a simulated device instance with no input and reports
//! the offset it would trim. Real hardware calibration
//! ([`HardwareCalibrator`]) needs an analogue measurement path the Pi.Ka
//! does not provide (only two digital lines per chip reach the Pi) and
//! returns `NotYetSupported`.
//!
//! Phase 2: [`calibrate_tonic`] trims a device instance's soma. Capacitor
//! mismatch of 0.1 % moves the Izhikevich soma's rheobase by a fraction of
//! a unit (its terms of about 170, 325 and 140 cancel near rest), which
//! shifts spike counts and the phase response. A hardware calibration
//! counts the neuron's spikes under known drive and trims a constant current
//! into the soma (one more reference capacitor on the soma integrator). The
//! trim found on the training split is applied by the simulator through the
//! circuit's [`CalibrationParam`]s (name [`TONIC_TRIM`]). On a board this
//! needs a way to drive the neuron, which the Pi.Ka lacks (see above).

use serde::{Deserialize, Serialize};

use crate::biological_reference::NeuronSpec;
use crate::circuit_ir::{CalibrationParam, Circuit, Primitive};
use crate::circuit_simulator::{CircuitSimConfig, simulate};
use crate::electrophysiology_model::Trace;
use crate::error::{AmesError, Result};
use crate::fidelity_evaluator::{AcceptanceThresholds, EvalContext, evaluate};
use crate::stimulus::{Protocol, Split, Stimulus, Suite};

/// Name of the calibration parameter the simulator adds to a block's
/// constant input (units of the block per ms).
pub const TONIC_TRIM: &str = "tonic-trim";

/// Search grid of [`calibrate_tonic`] (current units per ms, the
/// Izhikevich soma's units).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TonicTrim {
    /// Trims searched: [-range, range].
    pub range: f64,
    pub coarse_step: f64,
    /// Refined around the best coarse trim (+- coarse_step / 2).
    pub fine_step: f64,
}

impl Default for TonicTrim {
    fn default() -> Self {
        Self {
            range: 1.0,
            coarse_step: 0.25,
            fine_step: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TonicTrimResult {
    pub trim: f64,
    /// Calibration objective at the chosen trim and at no trim: summed
    /// |spike-count error| over the calibration stimuli.
    pub objective: f64,
    pub untrimmed_objective: f64,
    pub evaluations: usize,
    pub calibration_split: Split,
    pub param: CalibrationParam,
}

impl TonicTrimResult {
    /// Program the trim into `circuit`, replacing an earlier one.
    pub fn apply(&self, circuit: &mut Circuit) {
        circuit
            .calibration
            .retain(|p| !(p.block == self.param.block && p.name == self.param.name));
        circuit.calibration.push(self.param.clone());
    }
}

/// Calibrate one device instance (`cfg`'s mismatch seed) of `circuit`: the
/// soma tonic trim that best matches the reference's spike counts on
/// `suite` (the training split), coarse grid then fine grid. The smallest
/// trim with the fewest count errors wins, so an instance whose counts
/// already match is left alone. (A first version broke ties by spike-time
/// error; it moved instances whose counts already matched, and on 1 of 8
/// that flipped the held-out phase response.) Spike counts are what a board
/// can measure from its spike output.
#[allow(clippy::too_many_arguments)]
pub fn calibrate_tonic(
    circuit: &Circuit,
    spec: &NeuronSpec,
    suite: &Suite,
    refs: &[Trace],
    cfg: &CircuitSimConfig,
    ctx: &EvalContext,
    th: &AcceptanceThresholds,
    grid: &TonicTrim,
) -> Result<TonicTrimResult> {
    if !(grid.range > 0.0 && grid.coarse_step > 0.0 && grid.fine_step > 0.0) {
        return Err(AmesError::invalid("tonic trim grid must be positive"));
    }
    let block = circuit.probes.soma_v;
    let param = |trim: f64| CalibrationParam {
        block,
        name: TONIC_TRIM.into(),
        value: trim,
        unit: "per-ms".into(),
    };
    let score = |trim: f64| -> Result<f64> {
        let mut c = circuit.clone();
        c.calibration
            .retain(|p| !(p.block == block && p.name == TONIC_TRIM));
        if trim != 0.0 {
            c.calibration.push(param(trim));
        }
        let t: Vec<Trace> = suite
            .stimuli
            .iter()
            .map(|s| simulate(&c, spec, s, cfg))
            .collect::<Result<_>>()?;
        let rep = evaluate(suite, refs, &t, ctx, th)?;
        Ok(rep
            .metrics
            .per_stimulus
            .iter()
            .map(|m| m.cand_spikes.abs_diff(m.ref_spikes) as f64)
            .sum())
    };
    // Each trim simulates the whole suite: score the grid in parallel.
    let run = |trims: &[f64]| -> Result<Vec<(f64, f64)>> {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(trims.len())
            .max(1);
        let mut out = Vec::with_capacity(trims.len());
        for chunk in trims.chunks(workers) {
            let scored: Vec<Result<(f64, f64)>> = std::thread::scope(|s| {
                let hs: Vec<_> = chunk
                    .iter()
                    .map(|&t| s.spawn(move || score(t).map(|o| (t, o))))
                    .collect();
                hs.into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(AmesError::invalid("calibration worker panicked"))
                        })
                    })
                    .collect()
            });
            for r in scored {
                out.push(r?);
            }
        }
        Ok(out)
    };
    let grid_of = |lo: f64, hi: f64, step: f64| -> Vec<f64> {
        let n = ((hi - lo) / step).round() as i64;
        (0..=n)
            .map(|k| ((lo + k as f64 * step) * 1e6).round() / 1e6)
            .collect()
    };
    let best = |scored: &[(f64, f64)]| -> (f64, f64) {
        scored
            .iter()
            .copied()
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.abs().total_cmp(&b.0.abs())))
            .expect("non-empty grid")
    };
    let mut scored = run(&grid_of(-grid.range, grid.range, grid.coarse_step))?;
    let (c0, _) = best(&scored);
    let half = grid.coarse_step / 2.0;
    let fine: Vec<f64> = grid_of(
        (c0 - half).max(-grid.range),
        (c0 + half).min(grid.range),
        grid.fine_step,
    )
    .into_iter()
    .filter(|t| !scored.iter().any(|(s, _)| (s - t).abs() < 1e-9))
    .collect();
    scored.extend(run(&fine)?);
    let (trim, objective) = best(&scored);
    let untrimmed_objective = match scored.iter().find(|(t, _)| t.abs() < 1e-12) {
        Some(&(_, o)) => o,
        None => score(0.0)?,
    };
    Ok(TonicTrimResult {
        trim,
        objective,
        untrimmed_objective,
        evaluations: scored.len(),
        calibration_split: suite.split,
        param: param(trim),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationResult {
    pub calibrator: String,
    pub simulated: bool,
    pub params: Vec<CalibrationParam>,
    /// Somatic resting-potential error before trimming (mV).
    pub soma_rest_error_mv: f64,
}

pub trait Calibrator {
    fn name(&self) -> &'static str;
    fn calibrate(&self, circuit: &Circuit, spec: &NeuronSpec) -> Result<CalibrationResult>;
}

pub struct SimulatedCalibrator {
    pub sim: CircuitSimConfig,
}

impl Calibrator for SimulatedCalibrator {
    fn name(&self) -> &'static str {
        "simulated-offset-trim"
    }

    fn calibrate(&self, circuit: &Circuit, spec: &NeuronSpec) -> Result<CalibrationResult> {
        let quiet = Stimulus {
            id: "calibration-quiet".into(),
            split: Split::Train,
            protocol: Protocol::CurrentStep { amplitude: 0.0 },
            duration_ms: 400.0,
            spikes: Vec::new(),
            currents: Vec::new(),
        };
        let tr = simulate(circuit, spec, &quiet, &self.sim)?;
        let last = |v: &[f32]| v.last().map(|x| f64::from(*x)).unwrap_or(f64::NAN);
        let soma_err = last(&tr.soma_v) - spec.rest_mv;
        let mut params = vec![CalibrationParam {
            block: circuit.probes.soma_v,
            name: "offset-trim".into(),
            value: -soma_err,
            unit: "mV".into(),
        }];
        for (k, p) in circuit.probes.compartments.iter().enumerate() {
            if let Some(b) = p
                && matches!(circuit.blocks[*b].prim, Primitive::Integrator { .. })
                && !params.iter().any(|x| x.block == *b)
            {
                let err = last(&tr.comp_v[k]) - spec.rest_mv;
                params.push(CalibrationParam {
                    block: *b,
                    name: "offset-trim".into(),
                    value: -err,
                    unit: "mV".into(),
                });
            }
        }
        Ok(CalibrationResult {
            calibrator: self.name().into(),
            simulated: true,
            params,
            soma_rest_error_mv: soma_err,
        })
    }
}

/// Calibration against a physical board. Scaffold only.
pub struct HardwareCalibrator {
    pub board: String,
}

impl Calibrator for HardwareCalibrator {
    fn name(&self) -> &'static str {
        "hardware"
    }

    fn calibrate(&self, _: &Circuit, _: &NeuronSpec) -> Result<CalibrationResult> {
        Err(AmesError::unsupported(
            "fpaa-calibration",
            format!(
                "hardware calibration of {} needs an analogue measurement path (external ADC on the \
                 Type-1 output cells) and a programmed device; the Pi.Ka exposes only two digital \
                 lines per chip to the Pi",
                self.board
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};
    use crate::circuit_generator::{GeneratorOptions, Genome, generate};
    use crate::electrophysiology_model::{SimConfig, simulate as ref_sim};
    use crate::fpaa_resource_model::{An231e04, FpaaDevice};
    use crate::stimulus::{SuiteSize, build_suite};

    #[test]
    fn a_tonic_trim_moves_the_soma_and_is_replaced_not_stacked() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let dev = An231e04::default();
        let mut c = generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap();
        let cfg = CircuitSimConfig::switched_capacitor(dev.model().clone(), 5);
        let quiet = Stimulus {
            id: "quiet".into(),
            split: Split::Train,
            protocol: Protocol::CurrentStep { amplitude: 0.0 },
            duration_ms: 300.0,
            spikes: Vec::new(),
            currents: Vec::new(),
        };
        let rest = |c: &Circuit| {
            let t = simulate(c, &r.spec, &quiet, &cfg).unwrap();
            f64::from(*t.soma_v.last().unwrap())
        };
        let v0 = rest(&c);
        let soma = c.probes.soma_v;
        let trim = |x: f64| TonicTrimResult {
            trim: x,
            objective: 0.0,
            untrimmed_objective: 0.0,
            evaluations: 0,
            calibration_split: Split::Train,
            param: CalibrationParam {
                block: soma,
                name: TONIC_TRIM.into(),
                value: x,
                unit: "per-ms".into(),
            },
        };
        trim(0.5).apply(&mut c);
        let v1 = rest(&c);
        // Small at rest (the dendritic load and the recovery variable
        // shunt it), but it moves rheobase and so the spike counts.
        assert!(v1 > v0 + 0.01, "a positive trim depolarises: {v0} -> {v1}");
        trim(0.5).apply(&mut c);
        assert_eq!(c.calibration.len(), 1, "a new trim replaces the old one");
        assert_eq!(rest(&c), v1);
    }

    #[test]
    fn calibration_never_worsens_its_objective_and_stays_in_range() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let suite = build_suite(&r.spec, Split::Train, SuiteSize::Small, 3).unwrap();
        let refs: Vec<Trace> = suite
            .stimuli
            .iter()
            .map(|s| ref_sim(&r.spec, s, &SimConfig::reference()))
            .collect::<Result<_>>()
            .unwrap();
        let dev = An231e04::default();
        let c = generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap();
        let cfg = CircuitSimConfig::switched_capacitor(dev.model().clone(), 3);
        let grid = TonicTrim {
            range: 0.5,
            coarse_step: 0.25,
            fine_step: 0.125,
        };
        let res = calibrate_tonic(
            &c,
            &r.spec,
            &suite,
            &refs,
            &cfg,
            &EvalContext::of(&r.spec),
            &AcceptanceThresholds::default(),
            &grid,
        )
        .unwrap();
        assert!(res.objective <= res.untrimmed_objective);
        assert!(res.trim.abs() <= grid.range + 1e-12);
        assert_eq!(res.param.block, c.probes.soma_v);
        assert_eq!(res.param.name, TONIC_TRIM);
        // 5 coarse points, then at most 2 new fine points.
        assert!((5..=7).contains(&res.evaluations), "{}", res.evaluations);
        assert!(c.calibration.is_empty(), "the input circuit is untouched");
    }
}
