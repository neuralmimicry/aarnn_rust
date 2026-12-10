// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What "working" means for each use of an AMES circuit or kernel design.
//!
//! AMES keeps every circuit it finds, failures included. Only working ones
//! may leave it for live use. The AMES hub applies these rules to what it
//! publishes, and a node applies them again to what it receives (defence in
//! depth): a stale, partial or hand-edited entry is refused on both sides.
//!
//! The rules use fields that already exist and add no verdict or threshold:
//!
//! - **Kernel designs** (`ames.kernel-digest/1` candidates). A use passes when
//!   the verdict it needs passes on every held-out device instance and the
//!   design breaks no design rule. A functional use needs the functional
//!   verdict, a bio-faithful use the biological verdict. A digest is always
//!   SIMULATED, so a design is never hardware-validated by itself.
//! - **Circuit provenance records** (the FPAA rhythm circuits, sine
//!   oscillators). Functional means the provenance log's own acceptance
//!   criteria still hold for the record: the layer was healthy, the measured
//!   frequency is within the record's tolerance, and the reward beats the
//!   previous best (or the undriven baseline) by the margin. A record carries
//!   no biological verdict: a sine oscillator reproduces a rhythm's frequency
//!   only, so it is never working for a bio-faithful use.
//! - **Physical FPAAs** additionally need the hardware-validated status the
//!   provenance log uses: substrate `fpaa_hardware` (measured on a chip).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::circuit::{CircuitRecord, Substrate};

/// What a consumer wants to do with a circuit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Use {
    /// Functional equivalence in a live network (input/output behaviour).
    Functional,
    /// A bio-faithful use: biological fidelity on every held-out instance.
    Biological,
    /// Functional, on physical FPAAs.
    Hardware,
    /// Bio-faithful, on physical FPAAs.
    HardwareBiological,
}

impl Use {
    pub const ALL: [Use; 4] = [
        Use::Functional,
        Use::Biological,
        Use::Hardware,
        Use::HardwareBiological,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Use::Functional => "functional",
            Use::Biological => "biological",
            Use::Hardware => "hardware",
            Use::HardwareBiological => "hardware_biological",
        }
    }

    /// `functional`, `biological` (or `bio`), `hardware` (or
    /// `hardware_functional`) and `hardware_biological`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "functional" => Some(Use::Functional),
            "biological" | "bio" => Some(Use::Biological),
            "hardware" | "hardware_functional" => Some(Use::Hardware),
            "hardware_biological" | "hardware_bio" => Some(Use::HardwareBiological),
            _ => None,
        }
    }

    /// Needs the biological verdict.
    pub fn biological(self) -> bool {
        matches!(self, Use::Biological | Use::HardwareBiological)
    }

    /// Needs the hardware-validated status.
    pub fn hardware(self) -> bool {
        matches!(self, Use::Hardware | Use::HardwareBiological)
    }
}

/// One kernel design's verdict counts, design-rule violations and status,
/// as a digest candidate reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignEvidence {
    /// Held-out device instances evaluated.
    pub devices: usize,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub violations: usize,
    /// Measured on a chip and recorded as an `fpaa_hardware` provenance
    /// record. A harness digest is always SIMULATED, so this is false for
    /// every design until such a record links to it.
    pub hardware_validated: bool,
}

/// Why a design is not working for `u` (empty: it is working).
pub fn design_refusals(e: &DesignEvidence, u: Use) -> Vec<String> {
    let mut out = Vec::new();
    if e.devices == 0 {
        out.push("no held-out device instance was evaluated".to_string());
    }
    if e.violations > 0 {
        out.push(format!("{} design-rule violation(s)", e.violations));
    }
    if e.devices > 0 {
        if u.biological() {
            if e.biological_pass < e.devices {
                out.push(format!(
                    "biological verdict on {}/{} held-out instances (a bio-faithful use needs all)",
                    e.biological_pass, e.devices
                ));
            }
        } else if e.functional_pass < e.devices {
            out.push(format!(
                "functional verdict on {}/{} held-out instances (a functional use needs all)",
                e.functional_pass, e.devices
            ));
        }
    }
    if u.hardware() && !e.hardware_validated {
        out.push(
            "SIMULATED only: physical FPAAs need a hardware-validated (fpaa_hardware) provenance \
             record"
                .to_string(),
        );
    }
    out
}

pub fn design_working(e: &DesignEvidence, u: Use) -> bool {
    design_refusals(e, u).is_empty()
}

/// Every use the design is working for.
pub fn design_uses(e: &DesignEvidence) -> Vec<Use> {
    Use::ALL
        .into_iter()
        .filter(|u| design_working(e, *u))
        .collect()
}

/// The fields of a circuit provenance record the provenance log's
/// acceptance rests on.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RecordEvidence {
    pub substrate: Substrate,
    /// The layer the circuit drove was healthy in the window that logged it.
    pub healthy: bool,
    pub measured_hz: f64,
    pub error_vs_requested_pct: f64,
    pub tolerance_pct: f64,
    pub reward: f64,
    /// The previous best logged for the context, else the undriven
    /// baseline: what the circuit had to beat.
    pub bar: Option<f64>,
    pub margin: f64,
}

impl RecordEvidence {
    pub fn of(r: &CircuitRecord) -> Self {
        Self {
            substrate: r.substrate,
            healthy: r.evidence.fitness.health.ok(),
            measured_hz: r.behaviour.measured_hz,
            error_vs_requested_pct: r.behaviour.error_vs_requested_pct,
            tolerance_pct: r.behaviour.tolerance_pct,
            reward: r.evidence.reward,
            bar: r.evidence.previous_best.or(r.evidence.baseline_reward),
            margin: r.evidence.margin,
        }
    }

    /// From the `evidence` object the hub publishes with a hardware circuit
    /// (`substrate`, `health`, `measured_hz`, `error_vs_requested_pct`,
    /// `tolerance_pct`, `reward`, `previous_best`, `baseline_reward`,
    /// `margin`). `None` when a field is missing or malformed.
    pub fn from_json(v: &Value) -> Option<Self> {
        let num = |k: &str| v.get(k).and_then(Value::as_f64);
        let substrate: Substrate = serde_json::from_value(v.get("substrate")?.clone()).ok()?;
        Some(Self {
            substrate,
            healthy: v.get("health")?.as_str()? == "healthy",
            measured_hz: num("measured_hz")?,
            error_vs_requested_pct: num("error_vs_requested_pct")?,
            tolerance_pct: num("tolerance_pct")?,
            reward: num("reward")?,
            bar: num("previous_best").or_else(|| num("baseline_reward")),
            margin: num("margin")?,
        })
    }

    /// The JSON [`RecordEvidence::from_json`] reads.
    pub fn to_json(r: &CircuitRecord) -> Value {
        serde_json::json!({
            "substrate": r.substrate,
            "health": r.evidence.fitness.health,
            "measured_hz": r.behaviour.measured_hz,
            "error_vs_requested_pct": r.behaviour.error_vs_requested_pct,
            "tolerance_pct": r.behaviour.tolerance_pct,
            "reward": r.evidence.reward,
            "previous_best": r.evidence.previous_best,
            "baseline_reward": r.evidence.baseline_reward,
            "margin": r.evidence.margin,
        })
    }
}

/// Why a circuit record is not working for `u` (empty: it is working).
pub fn record_refusals(e: &RecordEvidence, u: Use) -> Vec<String> {
    let mut out = Vec::new();
    if u.biological() {
        out.push(
            "no biological verdict: a sine oscillator reproduces a rhythm's frequency only \
             (fidelity not established)"
                .to_string(),
        );
    }
    if !(e.measured_hz.is_finite() && e.measured_hz > 0.0) {
        out.push("no valid frequency measurement".to_string());
    }
    if !e.healthy {
        out.push("the layer it drove was not healthy".to_string());
    }
    let within = e.error_vs_requested_pct.is_finite()
        && e.tolerance_pct.is_finite()
        && e.error_vs_requested_pct.abs() <= e.tolerance_pct;
    if !within {
        out.push(format!(
            "measured {:+.3} % from the requested frequency, outside its {} % tolerance",
            e.error_vs_requested_pct, e.tolerance_pct
        ));
    }
    match e.bar {
        None => out.push("nothing to be more optimal than (no previous best or baseline)".into()),
        Some(bar) => {
            if !(e.reward.is_finite() && e.margin.is_finite() && e.reward > bar + e.margin) {
                out.push(format!(
                    "reward {:.4} does not beat {bar:.4} by the margin {}",
                    e.reward, e.margin
                ));
            }
        }
    }
    if u.hardware() && e.substrate != Substrate::FpaaHardware {
        out.push(
            "simulated board: never evidence about hardware (physical FPAAs need fpaa_hardware)"
                .to_string(),
        );
    }
    out
}

pub fn record_working(r: &CircuitRecord, u: Use) -> bool {
    record_refusals(&RecordEvidence::of(r), u).is_empty()
}

/// Every use the record is working for.
pub fn record_uses(r: &CircuitRecord) -> Vec<Use> {
    let e = RecordEvidence::of(r);
    Use::ALL
        .into_iter()
        .filter(|u| record_refusals(&e, *u).is_empty())
        .collect()
}

// ---------------------------------------------------------------- consumer side

/// An entry a node refused, with why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub what: String,
    pub reasons: Vec<String>,
}

/// The entries of a `GET /api/ames/v1/discovery/best` response a node may
/// use for one purpose, checked again on the node.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BestKnown {
    pub kernels: Vec<Value>,
    pub hardware: Vec<Value>,
    pub refused: Vec<Refusal>,
}

fn count(v: &Value, k: &str) -> Option<usize> {
    v.get(k).and_then(Value::as_u64).map(|n| n as usize)
}

/// The design evidence the hub publishes with a kernel design entry
/// (`devices`, `functional_pass`, `biological_pass`, `violations`,
/// `hardware_validated`); `None` when the counts are missing.
pub fn design_evidence_from_json(v: &Value) -> Option<DesignEvidence> {
    Some(DesignEvidence {
        devices: count(v, "devices")?,
        functional_pass: count(v, "functional_pass")?,
        biological_pass: count(v, "biological_pass")?,
        violations: count(v, "violations")?,
        hardware_validated: v
            .get("hardware_validated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Keeps the entries of a best-known response that are working for `u`,
/// recomputed from their verdict counts and record evidence (never from
/// the hub's own labels), and lists the rest as refused.
pub fn accept_best_known(body: &Value, u: Use) -> BestKnown {
    let mut out = BestKnown::default();
    let name = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
    for k in body
        .get("kernels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let what = format!(
            "{} {} on {}: {}",
            name(k, "kernel"),
            name(k, "context"),
            name(k, "device"),
            name(k, "candidate")
        );
        let reasons = match design_evidence_from_json(k) {
            None => vec!["missing verdict counts".to_string()],
            Some(e) => {
                let mut r = design_refusals(&e, u);
                if k.get("status").and_then(Value::as_str) == Some("SIMULATED")
                    && e.hardware_validated
                {
                    r.push("claims hardware validation for a SIMULATED digest".into());
                }
                r
            }
        };
        if reasons.is_empty() {
            out.kernels.push(k.clone());
        } else {
            out.refused.push(Refusal { what, reasons });
        }
    }
    for h in body
        .get("hardware")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let what = format!("hardware circuit {}", name(h, "circuit"));
        let reasons = match h.get("evidence").and_then(RecordEvidence::from_json) {
            None => vec!["missing record evidence".to_string()],
            Some(e) => record_refusals(&e, u),
        };
        if reasons.is_empty() {
            out.hardware.push(h.clone());
        } else {
            out.refused.push(Refusal { what, reasons });
        }
    }
    out
}

/// Fetches the hub's best-known designs for `u` and keeps only the working
/// ones (blocking: call it from a worker thread, never the simulation's).
pub fn fetch_best_known(
    hub_url: &str,
    token: Option<&str>,
    u: Use,
    timeout: Duration,
) -> Result<BestKnown, String> {
    let url = format!(
        "{}/api/ames/v1/discovery/best?use={}",
        hub_url.trim_end_matches('/'),
        u.name()
    );
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("the hub URL must be http[s]://".into());
    }
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .timeout(timeout)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut req = http.get(&url);
    if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let res = req.send().map_err(|e| format!("GET {url}: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("GET {url}: HTTP {}", res.status()));
    }
    let bytes = res.bytes().map_err(|e| format!("GET {url}: {e}"))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("best-known response larger than 4 MiB".into());
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| format!("not JSON: {e}"))?;
    Ok(accept_best_known(&body, u))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn design(f: usize, b: usize, v: usize) -> DesignEvidence {
        DesignEvidence {
            devices: 8,
            functional_pass: f,
            biological_pass: b,
            violations: v,
            hardware_validated: false,
        }
    }

    #[test]
    fn designs_need_the_verdict_their_use_needs_everywhere() {
        let full = design(8, 8, 0);
        assert_eq!(design_uses(&full), vec![Use::Functional, Use::Biological]);
        let func = design(8, 3, 0);
        assert_eq!(design_uses(&func), vec![Use::Functional]);
        assert!(design_refusals(&func, Use::Biological)[0].contains("3/8"));
        // Biologically faithful, not equivalent to the engine's form.
        let bio = design(0, 8, 0);
        assert_eq!(design_uses(&bio), vec![Use::Biological]);
        // Partial: one instance short.
        assert!(design_uses(&design(7, 7, 0)).is_empty());
        // Any violation refuses every use.
        assert!(design_uses(&design(8, 8, 1)).is_empty());
        assert!(design_refusals(&design(8, 8, 2), Use::Functional)[0].contains("violation"));
        // No instance evaluated.
        let none = DesignEvidence {
            devices: 0,
            ..design(0, 0, 0)
        };
        assert!(design_uses(&none).is_empty());
        // Physical FPAAs need hardware validation: a digest never has it.
        assert!(!design_working(&full, Use::Hardware));
        let hw = DesignEvidence {
            hardware_validated: true,
            ..full
        };
        assert!(design_working(&hw, Use::Hardware));
        assert!(design_working(&hw, Use::HardwareBiological));
    }

    fn record(sub: Substrate) -> RecordEvidence {
        RecordEvidence {
            substrate: sub,
            healthy: true,
            measured_hz: 27.1,
            error_vs_requested_pct: -0.5,
            tolerance_pct: 2.0,
            reward: 0.76,
            bar: Some(0.28),
            margin: 0.02,
        }
    }

    #[test]
    fn records_follow_the_provenance_log_acceptance() {
        let hw = record(Substrate::FpaaHardware);
        assert!(record_refusals(&hw, Use::Functional).is_empty());
        assert!(record_refusals(&hw, Use::Hardware).is_empty());
        assert!(
            !record_refusals(&hw, Use::Biological).is_empty(),
            "no bio verdict"
        );
        let sim = record(Substrate::FpaaSimulated);
        assert!(record_refusals(&sim, Use::Functional).is_empty());
        assert!(record_refusals(&sim, Use::Hardware)[0].contains("simulated board"));
        for (bad, why) in [
            (
                RecordEvidence {
                    healthy: false,
                    ..hw
                },
                "healthy",
            ),
            (
                RecordEvidence {
                    error_vs_requested_pct: 2.5,
                    ..hw
                },
                "tolerance",
            ),
            (
                RecordEvidence {
                    error_vs_requested_pct: f64::NAN,
                    ..hw
                },
                "tolerance",
            ),
            (RecordEvidence { reward: 0.29, ..hw }, "margin"),
            (
                RecordEvidence { bar: None, ..hw },
                "nothing to be more optimal",
            ),
            (
                RecordEvidence {
                    measured_hz: 0.0,
                    ..hw
                },
                "measurement",
            ),
        ] {
            let r = record_refusals(&bad, Use::Hardware);
            assert!(r.iter().any(|x| x.contains(why)), "{why}: {r:?}");
        }
    }

    #[test]
    fn a_node_rechecks_best_known_from_the_counts() {
        let body = json!({
            "kernels": [
                {"kernel": "stp", "context": "c", "device": "d", "candidate": "good", "status": "SIMULATED",
                 "devices": 8, "functional_pass": 8, "biological_pass": 8, "violations": 0},
                // The hub's label says biological; the counts say partial.
                {"kernel": "stp", "context": "c2", "device": "d", "candidate": "stale", "verdict": "biological",
                 "devices": 8, "functional_pass": 7, "biological_pass": 8, "violations": 0},
                {"kernel": "stp", "context": "c3", "device": "d", "candidate": "rule", "devices": 8,
                 "functional_pass": 8, "biological_pass": 8, "violations": 1},
                {"kernel": "stp", "context": "c4", "device": "d", "candidate": "edited"},
                {"kernel": "stp", "context": "c5", "device": "d", "candidate": "forged", "status": "SIMULATED",
                 "devices": 8, "functional_pass": 8, "biological_pass": 8, "violations": 0, "hardware_validated": true},
            ],
            "hardware": [
                {"circuit": "ok", "evidence": {"substrate": "fpaa_hardware", "health": "healthy", "measured_hz": 27.1,
                  "error_vs_requested_pct": -0.5, "tolerance_pct": 2.0, "reward": 0.76, "previous_best": 0.28,
                  "baseline_reward": null, "margin": 0.02}},
                {"circuit": "off", "evidence": {"substrate": "fpaa_hardware", "health": "healthy", "measured_hz": 27.1,
                  "error_vs_requested_pct": 4.0, "tolerance_pct": 2.0, "reward": 0.76, "previous_best": 0.28,
                  "baseline_reward": null, "margin": 0.02}},
                {"circuit": "sim", "evidence": {"substrate": "fpaa_simulated", "health": "healthy", "measured_hz": 27.1,
                  "error_vs_requested_pct": 0.1, "tolerance_pct": 2.0, "reward": 0.76, "previous_best": 0.28,
                  "baseline_reward": null, "margin": 0.02}},
                {"circuit": "bare"},
            ],
        });
        let f = accept_best_known(&body, Use::Functional);
        let names: Vec<&str> = f
            .kernels
            .iter()
            .map(|k| k["candidate"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["good"]);
        let hw: Vec<&str> = f
            .hardware
            .iter()
            .map(|k| k["circuit"].as_str().unwrap())
            .collect();
        assert_eq!(hw, vec!["ok", "sim"]);
        assert_eq!(f.refused.len(), 6, "{:#?}", f.refused);
        assert!(
            f.refused
                .iter()
                .any(|r| r.what.contains("forged") && r.reasons[0].contains("SIMULATED"))
        );
        let h = accept_best_known(&body, Use::Hardware);
        assert!(h.kernels.is_empty(), "no design is hardware-validated");
        let hw: Vec<&str> = h
            .hardware
            .iter()
            .map(|k| k["circuit"].as_str().unwrap())
            .collect();
        assert_eq!(hw, vec!["ok"]);
        let b = accept_best_known(&body, Use::Biological);
        let names: Vec<&str> = b
            .kernels
            .iter()
            .map(|k| k["candidate"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["good", "stale"]);
        assert!(b.hardware.is_empty(), "rhythm circuits have no bio verdict");
    }

    #[test]
    fn uses_parse() {
        for u in Use::ALL {
            assert_eq!(Use::parse(u.name()), Some(u));
        }
        assert_eq!(
            Use::parse("hardware-biological"),
            Some(Use::HardwareBiological)
        );
        assert_eq!(Use::parse("Bio"), Some(Use::Biological));
        assert_eq!(Use::parse("quantum"), None);
    }
}
