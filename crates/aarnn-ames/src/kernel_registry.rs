// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The kernel harness registry and the digest every `ames kernel` run writes
//! (`digest.json`, contract `ames.kernel-digest/1`).
//!
//! The AMES hub (`aarnn-ames-web`) runs these harnesses as discovery jobs and
//! ranks their results without linking this crate (and so the engine): it
//! reads the digest. The digest keeps the two verdicts apart for every
//! candidate (functional equivalence and biological fidelity, each as passes
//! over the held-out device instances), the worst metric-to-threshold ratio
//! over both verdicts (E_bio), and the resources that decide packing.
//!
//! The hub's registry of harnesses, parameters and devices is the JSON file
//! `crates/aarnn-ames-web/assets/kernel-registry.json`; a test here checks
//! that it names exactly the harnesses [`HARNESSES`] lists. A new kernel
//! plugs in by adding its harness here and its entry there; a new device by
//! adding its `--device` profile there.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    kernel_active_dendrite as ad, kernel_adaptive_threshold as at, kernel_gap_junction as gj,
    kernel_nmda_gate as ng, kernel_stp as stp, kernel_synaptic_filter as sf, kernel_triplet as tp,
};

pub const DIGEST_SCHEMA: &str = "ames.kernel-digest/1";

/// `(registry id, harness subcommand)` for every kernel harness.
pub const HARNESSES: &[(&str, &str)] = &[
    ("synaptic_filter", "synaptic-filter"),
    ("active_dendrite", "active-dendrite"),
    ("adaptive_threshold", "adaptive-threshold"),
    ("stp", "stp"),
    ("nmda_gate", "nmda-gate"),
    ("gap_junction_field", "gap-junction-field"),
    ("triplet_scaling_dale_hybrid", "triplet-scaling-dale"),
];

/// One candidate design, as the hub ranks it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDigest {
    pub name: String,
    pub description: String,
    /// Held-out device instances evaluated.
    pub devices: usize,
    /// Instances passing the functional verdict (input/output behaviour).
    pub functional_pass: usize,
    /// Instances passing the biological verdict against `verdict_reference`.
    pub biological_pass: usize,
    /// The worst metric-to-threshold ratio over both verdicts, worst
    /// instance (at most 1 when both verdicts pass everywhere).
    pub worst_ratio_max: f64,
    /// The same, median instance.
    pub worst_ratio_median: f64,
    /// Design rule violations (a design with any is never ranked).
    pub violations: usize,
    pub opamps: u32,
    /// Instances one chip holds, and the resource that limits it.
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelDigest {
    pub schema: String,
    /// Registry id (`HARNESSES`).
    pub kernel: String,
    pub harness: String,
    /// Always `SIMULATED` for a harness: no hardware was measured.
    pub status: String,
    pub device: String,
    /// The `--device` profile.
    pub device_profile: String,
    pub seed: u64,
    /// The effective kernel parameters (after any overrides).
    pub params: std::collections::BTreeMap<String, Vec<f64>>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    /// What the biological verdict compares against.
    pub verdict_reference: String,
    pub candidates: Vec<CandidateDigest>,
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return f64::INFINITY;
    }
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// A JSON-safe ratio (infinite and NaN become a large finite number, so the
/// digest stays valid JSON and still ranks last).
fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { 1.0e9 }
}

macro_rules! candidate {
    ($c:expr, $th:expr, $heldout:expr, $bio_pass:expr, $notes:expr) => {{
        let c = $c;
        let ratios: Vec<f64> = $heldout.iter().map(|m| m.worst_ratio($th)).collect();
        let r = &c.design.resources;
        CandidateDigest {
            name: c.name.clone(),
            description: c.description.clone(),
            devices: $heldout.len(),
            functional_pass: c.functional_pass,
            biological_pass: $bio_pass,
            worst_ratio_max: finite(ratios.iter().cloned().fold(0.0, f64::max)),
            worst_ratio_median: finite(median(ratios)),
            violations: c.design.violations.len(),
            opamps: r.opamps,
            per_chip: r.per_chip,
            limited_by: r.limited_by.clone(),
            host_writes_per_step: r.host_writes_per_step,
            host_reads_per_step: r.host_reads_per_step,
            notes: $notes,
        }
    }};
}

#[allow(clippy::too_many_arguments)]
fn digest(
    kernel: &str,
    device: &str,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
    train: &str,
    heldout: &str,
    verdict_reference: &str,
    candidates: Vec<CandidateDigest>,
) -> KernelDigest {
    KernelDigest {
        schema: DIGEST_SCHEMA.into(),
        kernel: kernel.into(),
        harness: HARNESSES
            .iter()
            .find(|(k, _)| *k == kernel)
            .map_or(kernel, |(_, h)| h)
            .into(),
        status: "SIMULATED".into(),
        device: device.into(),
        device_profile: device_profile.into(),
        seed,
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        train_suite_hash: train.into(),
        heldout_suite_hash: heldout.into(),
        verdict_reference: verdict_reference.into(),
        candidates,
    }
}

pub fn synaptic_filter(
    rep: &sf::SfReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| candidate!(c, th, c.heldout, c.biological_pass, Vec::new()))
        .collect();
    digest(
        "synaptic_filter",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the engine's synaptic filter (aarnn::dynamics::apply_synaptic_filter)",
        cands,
    )
}

pub fn active_dendrite(
    rep: &ad::AdReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| candidate!(c, th, c.heldout, c.biological_pass, Vec::new()))
        .collect();
    digest(
        "active_dendrite",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the engine's active dendritic compartment (aarnn::dynamics::apply_active_dendritic_compartment)",
        cands,
    )
}

pub fn adaptive_threshold(
    rep: &at::AtReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| candidate!(c, th, c.heldout, c.biological_pass, Vec::new()))
        .collect();
    digest(
        "adaptive_threshold",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the Runner's adaptive threshold and rate homeostasis (decay, izh_transition, record)",
        cands,
    )
}

pub fn stp(
    rep: &stp::StpReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| {
            let mut notes = Vec::new();
            if let (Some(f), Some(b)) = (c.reduced_functional_pass, c.reduced_biological_pass) {
                notes.push(format!(
                    "against the reduced (depression-only) kernel it realises: functional \
                     {f}/{n}, biological {b}/{n}; the verdicts above are against the full \
                     Tsodyks-Markram kernel",
                    n = c.heldout.len()
                ));
            }
            candidate!(c, th, c.heldout, c.biological_pass, notes)
        })
        .collect();
    digest(
        "stp",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the engine's short-term plasticity (aarnn::plasticity::stp_step, Tsodyks-Markram)",
        cands,
    )
}

/// The NMDA gate's biological verdict is against the Mg2+ block of real
/// neurons (`heldout_biology`), not against the engine's gate: a design that
/// reproduces the engine's gate exactly is functionally equivalent to it and
/// still departs from biology.
pub fn nmda_gate(
    rep: &ng::NgReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| {
            let notes = vec![format!(
                "target {:?}; functional against that target, biological against the Mg2+ \
                 block (Jahr-Stevens); against its own target: biological {}/{}",
                c.target,
                c.biological_pass,
                c.heldout.len()
            )];
            candidate!(c, th, c.heldout_biology, c.biology_pass, notes)
        })
        .collect();
    digest(
        "nmda_gate",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the Mg2+ block of real neurons (Jahr-Stevens), g B(V) (E - V)",
        cands,
    )
}

/// A candidate scored twice from the same simulations: functional against
/// the engine, biological against a literature reference. The worst ratio
/// per instance is the larger of the functional ratio (against the engine)
/// and the biological ratio (against the biology).
#[allow(clippy::too_many_arguments)]
fn two_verdict_candidate(
    name: &str,
    description: &str,
    functional_pass: usize,
    biological_pass: usize,
    ratios: Vec<f64>,
    violations: usize,
    opamps: u32,
    per_chip: u32,
    limited_by: &str,
    host_writes_per_step: u32,
    host_reads_per_step: u32,
    notes: Vec<String>,
) -> CandidateDigest {
    CandidateDigest {
        name: name.into(),
        description: description.into(),
        devices: ratios.len(),
        functional_pass,
        biological_pass,
        worst_ratio_max: finite(ratios.iter().cloned().fold(0.0, f64::max)),
        worst_ratio_median: finite(median(ratios)),
        violations,
        opamps,
        per_chip,
        limited_by: limited_by.into(),
        host_writes_per_step,
        host_reads_per_step,
        notes,
    }
}

/// Gap junctions and the volume-transmission field: functional against the
/// engine's coupling and field, biological against ohmic reciprocal
/// junctions and a cleared field.
pub fn gap_junction_field(
    rep: &gj::GjReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| {
            let ratios = c
                .heldout_engine
                .iter()
                .zip(&c.heldout_biology)
                .map(|(e, b)| e.functional_ratio(th).max(b.biological_ratio(th)))
                .collect();
            let r = &c.design.resources;
            let notes = vec![format!(
                "realises the {:?} form; functional against its own form: {}/{}",
                c.design.genome.form,
                c.own_form_functional_pass,
                c.heldout_engine.len()
            )];
            two_verdict_candidate(
                &c.name,
                &c.description,
                c.functional_pass,
                c.biological_pass,
                ratios,
                c.design.violations.len(),
                r.opamps,
                r.per_chip,
                &r.limited_by,
                r.host_writes_per_step,
                r.host_reads_per_step,
                notes,
            )
        })
        .collect();
    digest(
        "gap_junction_field",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "ohmic reciprocal gap junctions, I_j = sum_i G_ij (V_i - V_j), and a volume-transmission field cleared by first-order uptake",
        cands,
    )
}

/// Triplet metaplasticity, scaling and Dale: functional against the
/// engine's weights, biological against the minimal triplet rule (Pfister &
/// Gerstner 2006), scaling over hours and a strict Dale's principle.
pub fn triplet_scaling_dale_hybrid(
    rep: &tp::TpReport,
    device_profile: &str,
    seed: u64,
    params: &[(&str, Vec<f64>)],
) -> KernelDigest {
    let th = &rep.thresholds;
    let cands = rep
        .candidates
        .iter()
        .map(|c| {
            let ratios = c
                .heldout_engine
                .iter()
                .zip(&c.heldout_biology)
                .map(|(e, b)| e.functional_ratio(th).max(b.biological_ratio(th)))
                .collect();
            let r = &c.design.resources;
            let notes = vec![format!(
                "realises the {:?} form; functional against its own form: {}/{}; the weights, \
                 the network gain, the scaling and the Dale blend stay on the host",
                c.design.genome.form,
                c.own_form_functional_pass,
                c.heldout_engine.len()
            )];
            two_verdict_candidate(
                &c.name,
                &c.description,
                c.functional_pass,
                c.biological_pass,
                ratios,
                c.design.violations.len(),
                r.opamps,
                r.per_chip,
                &r.limited_by,
                r.host_writes_per_step,
                r.host_reads_per_step,
                notes,
            )
        })
        .collect();
    digest(
        "triplet_scaling_dale_hybrid",
        &rep.device,
        device_profile,
        seed,
        params,
        &rep.train_suite_hash,
        &rep.heldout_suite_hash,
        "the minimal triplet STDP rule (Pfister & Gerstner 2006, visual cortex), synaptic scaling over hours and a strict Dale's principle",
        cands,
    )
}

/// The registry file the hub reads, parsed (for tests and tools).
pub fn registry_kernel_ids(registry: &Value) -> Vec<(String, String)> {
    registry["kernels"]
        .as_array()
        .map(|ks| {
            ks.iter()
                .map(|k| {
                    (
                        k["id"].as_str().unwrap_or_default().to_string(),
                        k["harness"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hub_registry_names_exactly_these_harnesses() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../aarnn-ames-web/assets/kernel-registry.json");
        let reg: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut theirs = registry_kernel_ids(&reg);
        theirs.sort();
        let mut ours: Vec<(String, String)> = HARNESSES
            .iter()
            .map(|(k, h)| (k.to_string(), h.to_string()))
            .collect();
        ours.sort();
        assert_eq!(theirs, ours);
    }

    #[test]
    fn digests_are_valid_json_with_separate_verdicts() {
        let c = CandidateDigest {
            name: "x".into(),
            description: "d".into(),
            devices: 8,
            functional_pass: 8,
            biological_pass: 0,
            worst_ratio_max: finite(f64::INFINITY),
            worst_ratio_median: finite(median(vec![2.0, 1.0, 3.0])),
            violations: 0,
            opamps: 3,
            per_chip: 2,
            limited_by: "opamps".into(),
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            notes: vec![],
        };
        assert_eq!(c.worst_ratio_median, 2.0);
        let d = digest(
            "stp",
            "AN231E04",
            "pika-measured",
            1,
            &[("tau_ms", vec![200.0, 800.0])],
            "a",
            "b",
            "ref",
            vec![c],
        );
        assert_eq!(d.harness, "stp");
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["schema"], DIGEST_SCHEMA);
        assert_eq!(v["candidates"][0]["functional_pass"], 8);
        assert_eq!(v["candidates"][0]["biological_pass"], 0);
        assert_eq!(v["candidates"][0]["worst_ratio_max"], 1.0e9);
    }
}
