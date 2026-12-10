// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The kernel registry (which harnesses discovery may run, their parameters
//! with biological bounds, the devices), the harness digest (contract
//! `ames.kernel-digest/1`, written by `ames kernel ... --out D` as
//! `D/digest.json`) and the ranking: functional-first, the biological and
//! functional verdicts kept apart, Pareto fronts instead of a weighted
//! score.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const REGISTRY_JSON: &str = include_str!("../../assets/kernel-registry.json");
pub const DIGEST_SCHEMA: &str = "ames.kernel-digest/1";

/// Parameter name -> values (a scalar is a one-element list).
pub type Params = BTreeMap<String, Vec<f64>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub description: String,
    /// `measured` or `datasheet`: a measured device is searched first.
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    pub flag: String,
    pub labels: Vec<String>,
    pub default: Vec<f64>,
    pub min: Vec<f64>,
    pub max: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hil {
    pub possible: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub requires: Option<String>,
    #[serde(default)]
    pub blocker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelSpec {
    pub id: String,
    pub harness: String,
    /// The orchestrator catalogue kernels (demand reports) it serves.
    pub catalogue: Vec<String>,
    pub description: String,
    pub params: Vec<ParamSpec>,
    /// Contexts studied so far (partial parameter sets; the rest default).
    pub contexts: Vec<Params>,
    pub hil: Hil,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub schema: String,
    #[serde(default)]
    pub note: String,
    pub devices: Vec<Device>,
    pub kernels: Vec<KernelSpec>,
    /// Catalogue kernels nodes want that have no harness, with why.
    #[serde(default)]
    pub without_harness: BTreeMap<String, String>,
}

fn simple_name(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A number as the CLI and context keys write it (shortest round trip).
pub fn num(x: f64) -> String {
    format!("{x}")
}

impl Registry {
    pub fn builtin() -> Self {
        let r: Registry =
            serde_json::from_str(REGISTRY_JSON).expect("the built-in kernel registry parses");
        r.validate().expect("the built-in kernel registry is valid");
        r
    }

    /// The built-in registry, or a replacement file.
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self::builtin());
        };
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if bytes.len() > 1024 * 1024 {
            return Err(format!("{}: larger than 1 MiB", path.display()));
        }
        let r: Registry =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        r.validate()?;
        Ok(r)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema != "ames.kernel-registry/1" {
            return Err(format!("registry schema {} is not supported", self.schema));
        }
        if self.devices.is_empty() {
            return Err("registry lists no device".into());
        }
        for d in &self.devices {
            if !simple_name(&d.id, 64) {
                return Err(format!("device id {:?} is not a simple name", d.id));
            }
        }
        for k in &self.kernels {
            if !simple_name(&k.id, 64) || !simple_name(&k.harness, 64) {
                return Err(format!(
                    "kernel {:?}: id and harness are simple names",
                    k.id
                ));
            }
            for p in &k.params {
                let n = p.labels.len();
                let flag_ok = p.flag.starts_with("--") && simple_name(&p.flag[2..], 64);
                if !simple_name(&p.name, 64)
                    || !flag_ok
                    || n == 0
                    || p.default.len() != n
                    || p.min.len() != n
                    || p.max.len() != n
                {
                    return Err(format!(
                        "kernel {}: parameter {:?} is malformed",
                        k.id, p.name
                    ));
                }
                for i in 0..n {
                    let (lo, d, hi) = (p.min[i], p.default[i], p.max[i]);
                    if !(lo.is_finite() && d.is_finite() && hi.is_finite() && lo <= d && d <= hi) {
                        return Err(format!(
                            "kernel {}: parameter {} needs min <= default <= max",
                            k.id, p.name
                        ));
                    }
                }
            }
            for c in &k.contexts {
                k.complete(c)?;
            }
        }
        Ok(())
    }

    pub fn kernel(&self, id: &str) -> Option<&KernelSpec> {
        self.kernels.iter().find(|k| k.id == id)
    }

    pub fn device(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// Devices, measured first.
    pub fn devices_ordered(&self) -> Vec<&Device> {
        let mut d: Vec<&Device> = self.devices.iter().collect();
        d.sort_by_key(|d| (d.status != "measured", d.id.clone()));
        d
    }
}

impl KernelSpec {
    /// `partial` with every parameter filled in, checked against the
    /// bounds; unknown names, wrong lengths and out-of-range values are
    /// refused.
    pub fn complete(&self, partial: &Params) -> Result<Params, String> {
        for name in partial.keys() {
            if !self.params.iter().any(|p| &p.name == name) {
                return Err(format!("kernel {}: no parameter {name:?}", self.id));
            }
        }
        let mut out = Params::new();
        for p in &self.params {
            let v = partial.get(&p.name).cloned().unwrap_or(p.default.clone());
            if v.len() != p.labels.len() {
                return Err(format!(
                    "kernel {}: {} takes {} value(s)",
                    self.id,
                    p.name,
                    p.labels.len()
                ));
            }
            for (i, x) in v.iter().enumerate() {
                if !(x.is_finite() && *x >= p.min[i] && *x <= p.max[i]) {
                    return Err(format!(
                        "kernel {}: {} {} = {x} is outside [{}, {}]",
                        self.id, p.name, p.labels[i], p.min[i], p.max[i]
                    ));
                }
            }
            out.insert(p.name.clone(), v);
        }
        Ok(out)
    }

    /// The harness arguments for complete parameters.
    pub fn args(&self, params: &Params) -> Vec<String> {
        let mut a = Vec::new();
        for p in &self.params {
            if let Some(v) = params.get(&p.name) {
                a.push(p.flag.clone());
                a.push(v.iter().map(|x| num(*x)).collect::<Vec<_>>().join(","));
            }
        }
        a
    }

    pub fn is_default(&self, params: &Params) -> bool {
        self.params
            .iter()
            .all(|p| params.get(&p.name) == Some(&p.default))
    }
}

/// A canonical key for complete parameters:
/// `name=v1,v2;name=v` in name order.
pub fn context_key(params: &Params) -> String {
    params
        .iter()
        .map(|(k, v)| {
            format!(
                "{k}={}",
                v.iter().map(|x| num(*x)).collect::<Vec<_>>().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

// ---------------------------------------------------------------- digests

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDigest {
    pub name: String,
    pub description: String,
    pub devices: usize,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub worst_ratio_max: f64,
    pub worst_ratio_median: f64,
    pub violations: usize,
    pub opamps: u32,
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Digest {
    pub schema: String,
    pub kernel: String,
    pub harness: String,
    pub status: String,
    pub device: String,
    pub device_profile: String,
    pub seed: u64,
    pub params: Params,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub verdict_reference: String,
    pub candidates: Vec<CandidateDigest>,
}

fn short(s: &str, max: usize) -> bool {
    s.len() <= max && !s.chars().any(|c| c.is_control() && c != '\n')
}

/// A digest from a job's output, checked: the contract, `SIMULATED` status
/// (a harness never measures hardware), bounded sizes, finite numbers and
/// pass counts within the instances.
pub fn parse_digest(bytes: &[u8]) -> Result<Digest, String> {
    if bytes.len() > 512 * 1024 {
        return Err("digest larger than 512 KiB".into());
    }
    let d: Digest = serde_json::from_slice(bytes).map_err(|e| format!("not a digest: {e}"))?;
    if d.schema != DIGEST_SCHEMA {
        return Err(format!("digest schema {} is not supported", d.schema));
    }
    if d.status != "SIMULATED" {
        return Err(format!(
            "a harness digest must be SIMULATED, not {:?}",
            d.status
        ));
    }
    if !simple_name(&d.kernel, 64) || !simple_name(&d.harness, 64) {
        return Err("digest kernel and harness must be simple names".into());
    }
    if d.candidates.is_empty() || d.candidates.len() > 64 {
        return Err("digest needs 1 to 64 candidates".into());
    }
    for s in [
        &d.device,
        &d.device_profile,
        &d.train_suite_hash,
        &d.heldout_suite_hash,
        &d.verdict_reference,
    ] {
        if !short(s, 512) {
            return Err("digest text fields are at most 512 bytes".into());
        }
    }
    if d.params.len() > 16
        || d.params
            .values()
            .any(|v| v.len() > 8 || v.iter().any(|x| !x.is_finite()))
    {
        return Err("digest params are at most 16 finite lists of 8".into());
    }
    for c in &d.candidates {
        if !short(&c.name, 256)
            || !short(&c.description, 2048)
            || !short(&c.limited_by, 256)
            || c.notes.len() > 8
            || c.notes.iter().any(|n| !short(n, 2048))
        {
            return Err(format!("candidate {:?}: text too long", c.name));
        }
        if c.devices == 0
            || c.devices > 64
            || c.functional_pass > c.devices
            || c.biological_pass > c.devices
        {
            return Err(format!("candidate {:?}: pass counts", c.name));
        }
        if !(c.worst_ratio_max.is_finite()
            && c.worst_ratio_median.is_finite()
            && c.worst_ratio_max >= 0.0
            && c.worst_ratio_median >= 0.0)
        {
            return Err(format!("candidate {:?}: ratios must be finite", c.name));
        }
    }
    Ok(d)
}

/// The two verdicts over all held-out instances, never merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Functional and biological verdicts pass on every instance.
    Biological,
    /// Functional on every instance; not biological mimicry.
    FunctionalOnly,
    /// Fails the functional verdict on some instance.
    Fails,
    /// Breaks a design rule.
    Invalid,
}

impl Verdict {
    pub fn of(c: &CandidateDigest) -> Self {
        if c.violations > 0 || c.devices == 0 {
            Verdict::Invalid
        } else if c.functional_pass < c.devices {
            Verdict::Fails
        } else if c.biological_pass == c.devices {
            Verdict::Biological
        } else {
            Verdict::FunctionalOnly
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Verdict::Biological => {
                "biological fidelity and functional equivalence (every held-out instance)"
            }
            Verdict::FunctionalOnly => "functionally equivalent only: not biological mimicry",
            Verdict::Fails => "fails the functional verdict",
            Verdict::Invalid => "breaks a design rule",
        }
    }

    pub fn passes_functional(self) -> bool {
        matches!(self, Verdict::Biological | Verdict::FunctionalOnly)
    }
}

/// Uncertain: some but not all instances pass the functional verdict (or,
/// for a functional design, the biological one), so another seed is
/// informative.
pub fn borderline(c: &CandidateDigest) -> bool {
    let partial = |p: usize| p > 0 && p < c.devices;
    partial(c.functional_pass) || (c.functional_pass == c.devices && partial(c.biological_pass))
}

/// One candidate of one result, ranked.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ranked {
    pub result_id: String,
    pub seed: u64,
    pub device_profile: String,
    pub candidate: CandidateDigest,
    pub verdict: Verdict,
    pub verdict_label: &'static str,
    /// Rank within its group, 1 = best.
    pub rank: usize,
    /// Non-dominated among the candidates passing the functional verdict.
    pub functional_front: bool,
    /// Non-dominated among the candidates passing the biological verdict.
    pub biological_front: bool,
}

/// The harnesses' order: a candidate that fails the functional verdict
/// ranks after every one that passes; then the worst metric-to-threshold
/// ratio over both verdicts (so biological designs come first among the
/// functional ones), then packing (more per chip), then host traffic.
pub fn rank_key(c: &CandidateDigest) -> (u8, u8, f64, i64, u32, String) {
    let v = Verdict::of(c);
    (
        u8::from(v == Verdict::Invalid),
        u8::from(!v.passes_functional()),
        c.worst_ratio_max,
        -i64::from(c.per_chip),
        c.host_writes_per_step + c.host_reads_per_step,
        c.name.clone(),
    )
}

fn cmp_key(a: &CandidateDigest, b: &CandidateDigest) -> std::cmp::Ordering {
    let (ka, kb) = (rank_key(a), rank_key(b));
    ka.0.cmp(&kb.0)
        .then(ka.1.cmp(&kb.1))
        .then(ka.2.total_cmp(&kb.2))
        .then(ka.3.cmp(&kb.3))
        .then(ka.4.cmp(&kb.4))
        .then(ka.5.cmp(&kb.5))
}

/// `a` dominates `b` on (worst ratio, per chip, host traffic): no worse on
/// all and better on one.
fn dominates(a: &CandidateDigest, b: &CandidateDigest) -> bool {
    let io = |c: &CandidateDigest| c.host_writes_per_step + c.host_reads_per_step;
    let no_worse =
        a.worst_ratio_max <= b.worst_ratio_max && a.per_chip >= b.per_chip && io(a) <= io(b);
    let better = a.worst_ratio_max < b.worst_ratio_max || a.per_chip > b.per_chip || io(a) < io(b);
    no_worse && better
}

/// Ranks candidates (any number of results of one kernel, context and
/// device) and marks the two Pareto fronts.
pub fn rank(items: Vec<(String, u64, String, CandidateDigest)>) -> Vec<Ranked> {
    let mut items = items;
    items.sort_by(|a, b| cmp_key(&a.3, &b.3).then(a.0.cmp(&b.0)));
    let front = |pred: &dyn Fn(Verdict) -> bool, c: &CandidateDigest| {
        pred(Verdict::of(c))
            && !items
                .iter()
                .any(|o| pred(Verdict::of(&o.3)) && dominates(&o.3, c))
    };
    let func = |v: Verdict| v.passes_functional();
    let bio = |v: Verdict| v == Verdict::Biological;
    items
        .iter()
        .enumerate()
        .map(|(i, (rid, seed, dev, c))| {
            let v = Verdict::of(c);
            Ranked {
                result_id: rid.clone(),
                seed: *seed,
                device_profile: dev.clone(),
                candidate: c.clone(),
                verdict: v,
                verdict_label: v.label(),
                rank: i + 1,
                functional_front: front(&func, c),
                biological_front: front(&bio, c),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn cand(
        name: &str,
        f: usize,
        b: usize,
        ratio: f64,
        per_chip: u32,
    ) -> CandidateDigest {
        CandidateDigest {
            name: name.into(),
            description: "d".into(),
            devices: 8,
            functional_pass: f,
            biological_pass: b,
            worst_ratio_max: ratio,
            worst_ratio_median: ratio,
            violations: 0,
            opamps: 2,
            per_chip,
            limited_by: "opamps".into(),
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            notes: vec![],
        }
    }

    #[test]
    fn builtin_registry_is_valid_and_complete() {
        let r = Registry::builtin();
        assert!(r.kernel("synaptic_filter").is_some());
        assert_eq!(r.devices_ordered()[0].id, "pika-measured");
        let k = r.kernel("synaptic_filter").unwrap();
        let p = k
            .complete(&Params::from([("tau_ms".into(), vec![5.0, 300.0, 10.0])]))
            .unwrap();
        assert_eq!(context_key(&p), "nmda_sensitivity=0.04;tau_ms=5,300,10");
        assert_eq!(
            k.args(&p),
            vec!["--tau-ms", "5,300,10", "--nmda-sensitivity", "0.04"]
        );
        assert!(
            k.complete(&Params::from([("tau_ms".into(), vec![5.0, 900.0, 10.0])]))
                .is_err()
        );
        assert!(
            k.complete(&Params::from([("bogus".into(), vec![1.0])]))
                .is_err()
        );
        assert!(
            k.complete(&Params::from([("tau_ms".into(), vec![5.0])]))
                .is_err()
        );
        assert!(!k.is_default(&p));
        assert!(k.is_default(&k.complete(&Params::new()).unwrap()));
    }

    #[test]
    fn functional_only_is_never_biological_and_ranks_after_it() {
        let ranked = rank(vec![
            (
                "r".into(),
                1,
                "pika-measured".into(),
                cand("func", 8, 3, 2.0, 4),
            ),
            (
                "r".into(),
                1,
                "pika-measured".into(),
                cand("bio", 8, 8, 0.8, 1),
            ),
            (
                "r".into(),
                1,
                "pika-measured".into(),
                cand("fail", 5, 0, 0.1, 9),
            ),
            (
                "r".into(),
                1,
                "pika-measured".into(),
                cand("bio2", 8, 8, 0.9, 2),
            ),
        ]);
        let names: Vec<&str> = ranked.iter().map(|r| r.candidate.name.as_str()).collect();
        assert_eq!(names, vec!["bio", "bio2", "func", "fail"]);
        let get = |n: &str| ranked.iter().find(|r| r.candidate.name == n).unwrap();
        assert_eq!(get("func").verdict, Verdict::FunctionalOnly);
        assert!(get("func").verdict_label.contains("not biological"));
        assert!(!get("func").biological_front);
        // bio2 packs more per chip: both on the biological front.
        assert!(get("bio").biological_front && get("bio2").biological_front);
        // func packs most: on the functional front.
        assert!(get("func").functional_front);
        assert!(!get("fail").functional_front && !get("fail").biological_front);
        assert!(borderline(&cand("x", 5, 0, 1.0, 1)));
        assert!(borderline(&cand("x", 8, 3, 1.0, 1)));
        assert!(!borderline(&cand("x", 8, 8, 1.0, 1)));
        assert!(!borderline(&cand("x", 0, 0, 1.0, 1)));
    }

    #[test]
    fn digests_are_checked() {
        let d = Digest {
            schema: DIGEST_SCHEMA.into(),
            kernel: "stp".into(),
            harness: "stp".into(),
            status: "SIMULATED".into(),
            device: "AN231E04".into(),
            device_profile: "pika-measured".into(),
            seed: 1,
            params: Params::from([("tau_ms".into(), vec![200.0, 800.0])]),
            train_suite_hash: "a".into(),
            heldout_suite_hash: "b".into(),
            verdict_reference: "engine".into(),
            candidates: vec![cand("c", 8, 8, 0.5, 2)],
        };
        assert!(parse_digest(&serde_json::to_vec(&d).unwrap()).is_ok());
        let mut hw = d.clone();
        hw.status = "MEASURED".into();
        assert!(parse_digest(&serde_json::to_vec(&hw).unwrap()).is_err());
        let mut bad = d.clone();
        bad.candidates[0].functional_pass = 9;
        assert!(parse_digest(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = d;
        bad.kernel = "../x".into();
        assert!(parse_digest(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
}
