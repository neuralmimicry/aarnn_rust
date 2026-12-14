// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAA against software for one circuit, honestly: today's FPAA kernel is
//! a physical oscillator whose measured frequency drives the layer; the
//! Runner evaluates the sine either way, so there is no CPU saving. Rewards
//! are compared with what the same layer achieved in software when the
//! decision log that logged the circuit knows it, else with the record's
//! undriven baseline; the loop experiments add same-seed arm comparisons.

use std::sync::Arc;

use aarnn_fpaa_orchestrator::catalogue::{
    FPAA_RHYTHM_MAX_ERR_PCT, FPAA_RHYTHM_MEAN_ERR_PCT, FPAA_RHYTHM_WRITE_US, RHYTHM_CPU_NS_PER_TICK,
};
use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, Substrate};
use serde_json::{Value, json};

use crate::experiments::{DecisionSummary, Experiment, arm_comparisons};
use crate::store::{CircuitEntry, substrate_name};

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// The three tests of the functional verdict, from the record alone:
/// `(within, healthy, improved)`. Within: the measured frequency is inside
/// the record's tolerance of the requested one. Healthy: the layer it
/// served was healthy. Improved: the reward beat the previous best (or the
/// undriven baseline) by at least the margin.
pub fn functional_tests(r: &CircuitRecord) -> (bool, bool, bool) {
    let health = serde_json::to_value(r.evidence.fitness.health)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let reference = r.evidence.previous_best.or(r.evidence.baseline_reward);
    (
        r.behaviour.error_vs_requested_pct.abs() <= r.behaviour.tolerance_pct,
        health == "healthy",
        reference.is_some_and(|x| r.evidence.reward - x >= r.evidence.margin),
    )
}

/// Why the record fails the functional verdict (empty when it passes).
pub fn functional_failures(r: &CircuitRecord) -> Vec<&'static str> {
    let (within, healthy, improved) = functional_tests(r);
    let mut why = Vec::new();
    if !within {
        why.push("frequency outside tolerance");
    }
    if !healthy {
        why.push("layer not healthy");
    }
    if !improved {
        why.push("no improvement beyond the margin");
    }
    why
}

pub fn compare(
    entry: &CircuitEntry,
    decisions: &[Arc<DecisionSummary>],
    experiments: &[Arc<Experiment>],
) -> Value {
    let r = &entry.record;
    let hardware = r.substrate == Substrate::FpaaHardware;
    let health = serde_json::to_value(r.evidence.fitness.health)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    // Software reward for this layer from the log that recorded the circuit.
    let log = decisions.iter().find(|d| {
        d.circuits_logged
            .iter()
            .any(|c| c == &r.id || c == &entry.id)
    });
    let sw_windows = log.and_then(|d| {
        let l = d.layers.get(&r.aarnn.layer)?;
        Some((
            *l.mean_primary_by_kernel.get("software_rhythm")?,
            *l.windows_by_kernel.get("software_rhythm")?,
            d.name.clone(),
        ))
    });
    let (sw_reward, sw_source) = match (&sw_windows, r.evidence.baseline_reward) {
        (Some((mean, n, name)), _) => (
            Some(*mean),
            format!(
                "decision log '{name}': mean primary of {n} software-rhythm window(s) on layer {}",
                r.aarnn.layer
            ),
        ),
        (None, Some(b)) => (
            Some(b),
            "record evidence: the layer's undriven baseline (no software-rhythm windows known for \
             this circuit's run)"
                .to_string(),
        ),
        (None, None) => (None, "unknown".to_string()),
    };
    let reward_delta = sw_reward.map(|s| r.evidence.reward - s);
    let (within, healthy, improved) = functional_tests(r);
    let arms = arm_comparisons(experiments);

    let mut observations = vec![
        "Frequency only: both rhythms are computed from a frequency. The Runner adds \
         amplitude * sin(2 pi f t + phase) * dt to the layer's membranes on either path; the FPAA \
         supplies a physical, measured, drifting oscillator's frequency, not CPU savings."
            .to_string(),
        format!(
            "CPU per tick is the same on both paths (catalogue estimate about {RHYTHM_CPU_NS_PER_TICK:.0} ns \
             per layer for the sine and multiply-add); the FPAA path adds capacitor-only writes of \
             about {FPAA_RHYTHM_WRITE_US:.0} us (53-107 us measured on crowpi2) on the orchestrator's \
             worker thread, off the Runner's step."
        ),
        format!(
            "Measured {:.4} Hz +/- {:.4} Hz (1 sd) for a requested {:.4} Hz: {:+.3} % ({} the {:.1} % \
             tolerance). Open-loop rhythm generation on the Pi.Ka: {FPAA_RHYTHM_MEAN_ERR_PCT} % mean, \
             {FPAA_RHYTHM_MAX_ERR_PCT} % worst error on held-out bands.",
            r.behaviour.measured_hz,
            r.behaviour.uncertainty_hz,
            r.behaviour.requested_hz,
            r.behaviour.error_vs_requested_pct,
            if within { "within" } else { "outside" },
            r.behaviour.tolerance_pct
        ),
    ];
    if !hardware {
        observations.insert(
            0,
            "SIMULATED BOARD: this record comes from the simulated FPAA board, a model; it is \
             never evidence about hardware."
                .into(),
        );
    }
    match (sw_reward, reward_delta) {
        (Some(s), Some(d)) => observations.push(format!(
            "Reward {:.3} against {:.3} ({}): {:+.3}. One accepted evaluation window, judged \
             against the parent beyond noise; not a controlled replicate.",
            r.evidence.reward, s, sw_source, d
        )),
        _ => observations.push("No software reward known for this layer.".into()),
    }
    if let Some(c) = &r.spice_check {
        match (c.simulated_hz, c.error_vs_measured_pct) {
            (Some(hz), Some(e)) => observations.push(format!(
                "The PCB equivalent simulates at {hz:.4} Hz ({e:+.3} % against the chip's measured \
                 frequency; {}). Its amplitude and distortion are the PCB limiter's, not the chip's.",
                if c.ok { "within 3 %" } else { "outside 3 %" }
            )),
            _ => observations.push(format!("SPICE check did not measure a frequency: {}", c.detail)),
        }
    }
    let cpu_pairs: Vec<&Value> = arms
        .iter()
        .filter(|a| a["mean_step_us"]["delta_pct"].is_number())
        .collect();
    if !cpu_pairs.is_empty() {
        let parts: Vec<String> = cpu_pairs
            .iter()
            .map(|a| {
                format!(
                    "{} vs {} {:+.1} %",
                    a["fpaa"].as_str().unwrap_or(""),
                    a["software"].as_str().unwrap_or(""),
                    a["mean_step_us"]["delta_pct"].as_f64().unwrap_or(0.0)
                )
            })
            .collect();
        let spread = cpu_pairs
            .iter()
            .filter_map(|a| a["mean_step_us"]["repeat_spread_pct"].as_f64())
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map_or(x, |a| a.max(x)))
            });
        observations.push(format!(
            "Measured Runner step time, same seed and configuration: {}{}. Differences of this \
             size are run-to-run noise, consistent with no CPU saving.",
            parts.join("; "),
            spread
                .map(|s| format!(" (repeats of one arm differ by up to {s:.1} %)"))
                .unwrap_or_default()
        ));
    }

    let functional = if within && healthy && improved {
        format!(
            "PASS{}: oscillates within {:.1} % of the requested frequency, the layer was healthy, \
             and the reward beat the reference by at least the {:.2} margin",
            if hardware {
                " (hardware)"
            } else {
                " on the simulated board only"
            },
            r.behaviour.tolerance_pct,
            r.evidence.margin
        )
    } else {
        format!("FAIL: {}", functional_failures(r).join(", "))
    };

    json!({
        "circuit": entry.id,
        "substrate": substrate_name(r.substrate),
        "fpaa": {
            "measured_hz": r.behaviour.measured_hz,
            "uncertainty_hz": r.behaviour.uncertainty_hz,
            "requested_hz": r.behaviour.requested_hz,
            "error_vs_requested_pct": r.behaviour.error_vs_requested_pct,
            "tolerance_pct": r.behaviour.tolerance_pct,
            "write_us": FPAA_RHYTHM_WRITE_US,
            "write_us_source": "catalogue: capacitor-only update frame on the bus, 53-107 us measured on crowpi2 (not per circuit)",
            "reward": r.evidence.reward,
            "substrate": substrate_name(r.substrate),
            "cpu_ns_per_tick": RHYTHM_CPU_NS_PER_TICK,
            "health": health,
        },
        "software": {
            "reward": sw_reward,
            "reward_source": sw_source,
            "cpu_ns_per_tick": RHYTHM_CPU_NS_PER_TICK,
            "cpu_source": "catalogue estimate: one sin and a multiply-add per layer per tick",
        },
        "deltas": {
            "reward": reward_delta.map(r3),
            "cpu": 0.0,
            "cpu_note": "the Runner computes the rhythm on both paths",
        },
        "reference": {
            "previous_best": r.evidence.previous_best,
            "baseline_reward": r.evidence.baseline_reward,
            "margin": r.evidence.margin,
            "event": r.evidence.event,
        },
        "spice": r.spice_check,
        "observations": observations,
        "verdicts": {
            "functional": functional,
            "bio_fidelity": "NOT ESTABLISHED: the circuit reproduces a rhythm frequency for the layer's field drive; no biological reference (oscillation mechanism, phase response, amplitude dynamics) was compared",
        },
        "arm_comparisons": arms,
    })
}
