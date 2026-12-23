// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Interwoven merging: every few hours the discovery loop looks for working
//! circuits of the same kind that would be better as one board, with every
//! member selected by nothing but the physics of the stimulus arriving on
//! one shared input.
//!
//! A pass (blocking, on a worker thread):
//!
//! 1. **Candidates**: records that pass the functional verdict, carry a
//!    PCB equivalent whose own SPICE check passed, are the one in use for
//!    their context (the newest, as capacity planning picks it), are not a
//!    combined board themselves and have a circuit the merger can rewrite.
//!    Every exclusion is listed with its reason.
//! 2. **Groups**: same kernel, substrate, circuit class and supplies; at
//!    most `max_members` per group (a larger set is split by frequency,
//!    strided, so each group is as widely spaced as it can be). A group
//!    whose membership (and knobs) was already decided is skipped until it
//!    changes; at most `max_groups` are evaluated per pass.
//! 3. **Selection physics** ([`physics`]): a typed stimulus signature per
//!    member and a passive selector (resonant capture through one resistor
//!    or capacitor into the member's own loop), with explicit margins; a
//!    group that cannot be told apart is "not separable".
//! 4. **Synthesis** ([`synth`]): one netlist in the store's conventions,
//!    member cores intact, op-amp sections packed across members.
//! 5. **Benefit** ([`benefit`]): parts, area, cost and power against the
//!    separate boards, through the hub's own BOM and place-and-route.
//! 6. **Verification** ([`verify`], run mode only): ngspice, member by
//!    member, with the numbers kept.
//! 7. **Record**: an accepted board becomes a new circuit of kind
//!    `interwoven`; its members are never touched.
//!
//! Plan mode stops after the benefit and publishes the proposal; run mode
//! measures, verifies and ingests.

pub mod benefit;
pub mod physics;
pub mod synth;
pub mod verify;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aarnn_fpaa_orchestrator::circuit::{
    AarnnPortion, CircuitRecord, Evidence, FpaaReproduction, SCHEMA, SpiceCheck,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Mode, State, emit, lock, pos, var};
use crate::App;
use crate::store::{CircuitEntry, now_unix, substrate_name, valid_id};
use benefit::Benefit;
use physics::{Class, Coupling, DesignParams, GroupDesign, MemberPhysics, OscTopology};
use verify::{Tolerances, Verification};

/// Version of the grouping, selection and verification rules: part of
/// every membership hash, so a new version re-evaluates every group.
pub const ALGORITHM: &str = "ames.interweave/1";
/// Schema of the `interwoven` section of a combined record.
pub const SECTION_SCHEMA: &str = "ames.interwoven/1";
/// Kernel name of a combined record.
pub const KIND: &str = "interwoven";
const MAX_EVALUATIONS: usize = 100;
const MAX_SEEN: usize = 2000;
const MAX_EXCLUSIONS_SHOWN: usize = 200;
const MAX_SECTION_BYTES: usize = 2 * 1024 * 1024;
const MAX_MEMBERS_CAP: usize = 6;

// ---------------------------------------------------------------- config

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SumPolicy {
    /// A summed output when every member drives the same runner target.
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterweaveConfig {
    /// `AMES_INTERWEAVE`: absent follows the discovery mode; a value is
    /// capped at it (interweaving never runs when discovery only plans).
    pub mode: Option<Mode>,
    pub every: Duration,
    pub max_members: usize,
    pub max_groups: usize,
    pub crosstalk_max: f64,
    pub min_benefit_pct: f64,
    pub amplitude_tol: f64,
    pub level_spread: f64,
    pub margin_min: f64,
    pub stimulus_v: f64,
    pub source_ohms: f64,
    pub spice_timeout: Duration,
    pub max_sim_s: f64,
    pub layout_timeout: Duration,
    pub max_attempts: u32,
    pub sum: SumPolicy,
}

impl Default for InterweaveConfig {
    fn default() -> Self {
        Self {
            mode: None,
            every: Duration::from_secs(6 * 3600),
            max_members: 3,
            max_groups: 2,
            crosstalk_max: 0.05,
            min_benefit_pct: 15.0,
            amplitude_tol: 0.30,
            level_spread: 1.1,
            margin_min: 1.25,
            stimulus_v: 1.0,
            source_ohms: 1000.0,
            spice_timeout: Duration::from_secs(60),
            max_sim_s: 60.0,
            layout_timeout: Duration::from_secs(120),
            max_attempts: 3,
            sum: SumPolicy::Auto,
        }
    }
}

pub fn parse_mode(v: &str) -> Result<Mode, String> {
    match v.to_ascii_lowercase().as_str() {
        "off" | "0" => Ok(Mode::Off),
        "plan" => Ok(Mode::Plan),
        "run" => Ok(Mode::Run),
        other => Err(format!("AMES_INTERWEAVE={other}: use off, plan or run")),
    }
}

fn rank(m: Mode) -> u8 {
    match m {
        Mode::Off => 0,
        Mode::Plan => 1,
        Mode::Run => 2,
    }
}

impl InterweaveConfig {
    pub fn from_env() -> Result<Self, String> {
        let d = Self::default();
        Ok(Self {
            mode: var("AMES_INTERWEAVE").map(|v| parse_mode(&v)).transpose()?,
            every: Duration::from_secs_f64(
                pos("AMES_INTERWEAVE_EVERY_S", d.every.as_secs_f64())?.max(60.0),
            ),
            max_members: (pos("AMES_INTERWEAVE_MAX_MEMBERS", d.max_members as f64)? as usize)
                .clamp(2, MAX_MEMBERS_CAP),
            max_groups: (pos("AMES_INTERWEAVE_MAX_GROUPS", d.max_groups as f64)? as usize)
                .clamp(1, 8),
            crosstalk_max: pos("AMES_INTERWEAVE_CROSSTALK_MAX", d.crosstalk_max)?.min(0.5),
            min_benefit_pct: pos("AMES_INTERWEAVE_MIN_BENEFIT_PCT", d.min_benefit_pct)?.min(90.0),
            amplitude_tol: pos("AMES_INTERWEAVE_AMPLITUDE_TOL", d.amplitude_tol)?.min(1.0),
            level_spread: pos("AMES_INTERWEAVE_LEVEL_SPREAD", d.level_spread)?.clamp(1.0, 2.0),
            margin_min: pos("AMES_INTERWEAVE_MARGIN", d.margin_min)?.clamp(1.0, 10.0),
            stimulus_v: pos("AMES_INTERWEAVE_STIMULUS_V", d.stimulus_v)?.min(4.0),
            source_ohms: pos("AMES_INTERWEAVE_SOURCE_OHMS", d.source_ohms)?.min(1e6),
            spice_timeout: Duration::from_secs_f64(
                pos(
                    "AMES_INTERWEAVE_SPICE_TIMEOUT_S",
                    d.spice_timeout.as_secs_f64(),
                )?
                .min(600.0),
            ),
            max_sim_s: pos("AMES_INTERWEAVE_MAX_SIM_S", d.max_sim_s)?.min(300.0),
            layout_timeout: Duration::from_secs_f64(
                pos(
                    "AMES_INTERWEAVE_LAYOUT_TIMEOUT_S",
                    d.layout_timeout.as_secs_f64(),
                )?
                .min(900.0),
            ),
            max_attempts: (pos("AMES_INTERWEAVE_MAX_ATTEMPTS", f64::from(d.max_attempts))? as u32)
                .clamp(1, 10),
            sum: match var("AMES_INTERWEAVE_SUM").as_deref() {
                None | Some("auto") => SumPolicy::Auto,
                Some("on" | "1") => SumPolicy::On,
                Some("off" | "0") => SumPolicy::Off,
                Some(v) => return Err(format!("AMES_INTERWEAVE_SUM={v}: use auto, on or off")),
            },
        })
    }

    /// The mode interweaving runs in under a discovery mode.
    pub fn effective_mode(&self, discovery: Mode) -> Mode {
        let want = self.mode.unwrap_or(discovery);
        if rank(want) <= rank(discovery) {
            want
        } else {
            discovery
        }
    }

    pub fn design_params(&self) -> DesignParams {
        DesignParams {
            crosstalk_max: self.crosstalk_max,
            level_spread: self.level_spread,
            margin_min: self.margin_min,
            amplitude_tol: self.amplitude_tol,
            stimulus_v: self.stimulus_v,
        }
    }

    pub fn tolerances(&self) -> Tolerances {
        Tolerances::new(self.crosstalk_max, self.amplitude_tol)
    }

    /// The knobs a decision depends on (part of the membership hash).
    pub fn knobs(&self) -> Value {
        json!({
            "max_members": self.max_members,
            "crosstalk_max": self.crosstalk_max,
            "min_benefit_pct": self.min_benefit_pct,
            "amplitude_tol": self.amplitude_tol,
            "level_spread": self.level_spread,
            "margin_min": self.margin_min,
            "stimulus_v": self.stimulus_v,
            "source_ohms": self.source_ohms,
            "max_sim_s": self.max_sim_s,
            "layout_timeout_s": self.layout_timeout.as_secs_f64(),
            "sum": self.sum,
        })
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Plan mode: separable and beneficial, published for review.
    Proposed,
    /// Verified, beneficial and ingested as a new record.
    Merged,
    /// A combined record with this membership is already in the store.
    AlreadyMerged,
    NotSeparable,
    NotBeneficial,
    VerificationFailed,
    LayoutFailed,
    Unsupported,
    /// Something failed to run (a timeout, a missing simulator): retried.
    Error,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Merged => "merged",
            Self::AlreadyMerged => "already_merged",
            Self::NotSeparable => "not_separable",
            Self::NotBeneficial => "not_beneficial",
            Self::VerificationFailed => "verification_failed",
            Self::LayoutFailed => "layout_failed",
            Self::Unsupported => "unsupported",
            Self::Error => "error",
        }
    }

    pub const ALL: [Verdict; 9] = [
        Self::Proposed,
        Self::Merged,
        Self::AlreadyMerged,
        Self::NotSeparable,
        Self::NotBeneficial,
        Self::VerificationFailed,
        Self::LayoutFailed,
        Self::Unsupported,
        Self::Error,
    ];
}

/// The last decision about one membership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub verdict: Verdict,
    /// The mode it was decided in (plan when nothing could be verified).
    pub mode: Mode,
    pub attempts: u32,
    pub unix_s: f64,
    pub evaluation: String,
    pub group: String,
}

/// Should a membership seen before be evaluated again?
pub fn needs_evaluation(seen: Option<&Seen>, mode: Mode, max_attempts: u32) -> bool {
    match seen {
        None => true,
        Some(s) => match s.verdict {
            // A plan-mode proposal is verified once run mode can.
            Verdict::Proposed => s.mode != mode,
            Verdict::Error => s.attempts < max_attempts,
            _ => false,
        },
    }
}

/// Is a pass due?
pub fn due(last_pass_unix_s: f64, now: f64, every: Duration) -> bool {
    now - last_pass_unix_s >= every.as_secs_f64()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberBrief {
    pub id: String,
    pub record_id: String,
    pub substrate: String,
    pub layer: u32,
    pub kernel: String,
    pub context: String,
    pub f_pcb_hz: f64,
    pub measured_hz: f64,
    pub reward: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evaluation {
    pub id: String,
    pub unix_s: f64,
    pub mode: Mode,
    pub group: String,
    pub membership_hash: String,
    pub members: Vec<MemberBrief>,
    pub verdict: Verdict,
    pub summary: String,
    pub reasons: Vec<String>,
    pub design: Option<GroupDesign>,
    pub benefit: Option<Benefit>,
    pub verification: Option<Verification>,
    /// The combined board's netlist (a proposal is published with it).
    pub netlist: Option<String>,
    /// The combined record's id once ingested.
    pub record: Option<String>,
    pub wall_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exclusion {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupBrief {
    pub key: String,
    pub membership_hash: String,
    pub members: Vec<String>,
    /// `evaluated`, `skipped (<verdict>)`, `deferred`, `cancelled` or
    /// `single`.
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PassSummary {
    pub unix_s: f64,
    pub mode: Option<Mode>,
    pub verifying: bool,
    pub candidates: usize,
    pub excluded: usize,
    pub exclusions: Vec<Exclusion>,
    pub groups: Vec<GroupBrief>,
    pub evaluated: usize,
    pub skipped: usize,
    pub deferred: usize,
    /// The hub began shutting down during the pass: groups it did not
    /// finish are `cancelled` or `deferred`, and the pass does not count
    /// towards the interval, so the next start runs it again.
    #[serde(default)]
    pub cancelled: bool,
    pub wall_s: f64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InterweaveState {
    pub passes: u64,
    pub last_pass_unix_s: f64,
    pub last_pass: Option<PassSummary>,
    pub evaluations: VecDeque<Evaluation>,
    /// Membership hash -> the last decision.
    pub seen: BTreeMap<String, Seen>,
    pub merged_total: u64,
    pub seq: u64,
}

impl InterweaveState {
    fn trim(&mut self) {
        while self.evaluations.len() > MAX_EVALUATIONS {
            self.evaluations.pop_front();
        }
        if self.seen.len() > MAX_SEEN {
            let mut by_age: Vec<(f64, String)> = self
                .seen
                .iter()
                .map(|(k, v)| (v.unix_s, k.clone()))
                .collect();
            by_age.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, k) in by_age.into_iter().take(self.seen.len() - MAX_SEEN) {
                self.seen.remove(&k);
            }
        }
    }
}

/// Loads the interweave part of the discovery state without ever failing
/// the rest of it: an unreadable part starts empty.
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<InterweaveState, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

// ---------------------------------------------------------------- candidates and groups

/// A record that may join a combined board.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub entry: Arc<CircuitEntry>,
    pub topology: OscTopology,
    pub f_hz: f64,
    pub supply: String,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub key: String,
    pub members: Vec<Candidate>,
    pub hash: String,
}

fn context_key(r: &CircuitRecord) -> String {
    crate::experiments::record_context_key(&r.aarnn.context)
        .unwrap_or_else(|| r.aarnn.context.clone())
}

fn is_interwoven(r: &CircuitRecord) -> bool {
    r.interwoven.is_some() || r.aarnn.kernel == KIND
}

/// The circuit lines without comments, for spotting the same board twice.
fn circuit_text(netlist: &str) -> String {
    netlist
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('*') && !l.starts_with('.'))
        .collect::<Vec<_>>()
        .join("\n")
}

fn supply_of(r: &CircuitRecord) -> Result<String, String> {
    let spice = r.spice.as_ref().ok_or("no netlist")?;
    let mut supply: Option<String> = None;
    for c in spice
        .components
        .iter()
        .filter(|c| c.kind.to_ascii_lowercase().contains("op-amp"))
    {
        let pin = |n: &str| {
            c.pins
                .iter()
                .find(|(p, _)| p.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let s = format!("{}/{}", pin("V+"), pin("V-"));
        match &supply {
            None => supply = Some(s),
            Some(prev) if *prev != s => {
                return Err(format!("op-amps on two supplies ({prev} and {s})"));
            }
            _ => {}
        }
    }
    Ok(supply.unwrap_or_else(|| "none".into()))
}

/// Which records may be combined, and why every other one may not.
pub fn select(entries: &[Arc<CircuitEntry>]) -> (Vec<Candidate>, Vec<Exclusion>) {
    let mut excluded = Vec::new();
    let mut working: Vec<&Arc<CircuitEntry>> = Vec::new();
    for e in entries {
        let r = &e.record;
        let reason = if is_interwoven(r) {
            Some("a combined board itself (never a member)".to_string())
        } else if !crate::comparison::functional_failures(r).is_empty() {
            Some(format!(
                "fails the functional verdict: {}",
                crate::comparison::functional_failures(r).join(", ")
            ))
        } else if r.spice.is_none() {
            Some("no PCB equivalent (SPICE netlist)".into())
        } else if !r.spice_check.as_ref().is_some_and(|c| c.ok) {
            Some("its PCB equivalent has no passing SPICE check".into())
        } else {
            None
        };
        match reason {
            Some(reason) => excluded.push(Exclusion {
                id: e.id.clone(),
                reason,
            }),
            None => working.push(e),
        }
    }
    // The one in use per substrate and context: the newest.
    let mut newest: BTreeMap<(String, String), &Arc<CircuitEntry>> = BTreeMap::new();
    for e in &working {
        let key = (
            substrate_name(e.record.substrate).to_string(),
            context_key(&e.record),
        );
        let replace = newest.get(&key).is_none_or(|cur| {
            e.record
                .logged_unix_s
                .total_cmp(&cur.record.logged_unix_s)
                .then(e.id.cmp(&cur.id))
                .is_gt()
        });
        if replace {
            newest.insert(key, e);
        }
    }
    let mut in_use: Vec<&Arc<CircuitEntry>> = Vec::new();
    for e in working {
        let key = (
            substrate_name(e.record.substrate).to_string(),
            context_key(&e.record),
        );
        let keep = newest[&key];
        if keep.id == e.id {
            in_use.push(e);
        } else {
            excluded.push(Exclusion {
                id: e.id.clone(),
                reason: format!(
                    "superseded by {} (the newest {} record for context {}: the one in use)",
                    keep.id, key.0, key.1
                ),
            });
        }
    }
    in_use.sort_by(|a, b| a.id.cmp(&b.id));
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();
    for e in in_use {
        let r = &e.record;
        let spice = r.spice.as_ref().expect("checked above");
        let text = circuit_text(&spice.netlist);
        if let Some(first) = texts.get(&text) {
            excluded.push(Exclusion {
                id: e.id.clone(),
                reason: format!("the same PCB circuit as {first}"),
            });
            continue;
        }
        texts.insert(text, e.id.clone());
        let supply = match supply_of(r) {
            Ok(s) => s,
            Err(why) => {
                excluded.push(Exclusion {
                    id: e.id.clone(),
                    reason: why,
                });
                continue;
            }
        };
        match physics::classify(spice) {
            Class::Oscillator(topology) => {
                let f_hz = r
                    .spice_check
                    .as_ref()
                    .and_then(|c| c.simulated_hz)
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .unwrap_or(spice.predicted_hz);
                out.push(Candidate {
                    entry: e.clone(),
                    topology,
                    f_hz,
                    supply,
                });
            }
            Class::Driven { band_hz, why } => excluded.push(Exclusion {
                id: e.id.clone(),
                reason: format!(
                    "{why}{}: driven circuits respond to every stimulus in their passband, so \
                     nested passbands cannot be told apart by the stimulus alone (not separable)",
                    band_hz
                        .map(|b| format!(" (0 to {:.3} Hz)", b[1]))
                        .unwrap_or_default()
                ),
            }),
            Class::Unsupported { why } => excluded.push(Exclusion {
                id: e.id.clone(),
                reason: format!("not a circuit the merger can rewrite: {why}"),
            }),
        }
    }
    (out, excluded)
}

/// Kernel, substrate, circuit class and supplies.
pub fn group_key(c: &Candidate) -> String {
    format!(
        "{}|{}|oscillator|{}",
        c.entry.record.aarnn.kernel,
        substrate_name(c.entry.record.substrate),
        c.supply
    )
}

/// What one membership was decided on.
pub fn membership_hash(members: &[Candidate], cfg: &InterweaveConfig) -> String {
    let mut bodies: Vec<&str> = members.iter().map(|c| c.entry.body.as_str()).collect();
    bodies.sort_unstable();
    let doc = json!({"algorithm": ALGORITHM, "members": bodies, "knobs": cfg.knobs()});
    hex::encode(Sha256::digest(doc.to_string().as_bytes()))
}

/// The members a combined board actually carries, as one key: their
/// sorted body hashes. Two boards with the same key are the same merge,
/// whatever group they came from or which knobs were in force.
pub fn members_key<'a>(bodies: impl IntoIterator<Item = &'a str>) -> String {
    let mut v: Vec<&str> = bodies.into_iter().collect();
    v.sort_unstable();
    v.dedup();
    v.join(",")
}

/// The members key of a combined record, from `interwoven.members[].body_hash`.
pub fn record_members_key(r: &CircuitRecord) -> Option<String> {
    let members = r.interwoven.as_ref()?.get("members")?.as_array()?;
    let bodies = members
        .iter()
        .map(|m| m.get("body_hash")?.as_str())
        .collect::<Option<Vec<&str>>>()?;
    (!bodies.is_empty()).then(|| members_key(bodies))
}

/// Groups of compatible candidates, each at most `max_members` large: a
/// larger set is ordered by frequency and dealt out in turn, so every
/// group is as widely spaced in frequency as the set allows.
pub fn groups(candidates: Vec<Candidate>, cfg: &InterweaveConfig) -> Vec<Group> {
    let mut by_key: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for c in candidates {
        by_key.entry(group_key(&c)).or_default().push(c);
    }
    let max = cfg.max_members.max(2);
    let mut out = Vec::new();
    for (key, mut set) in by_key {
        set.sort_by(|a, b| a.f_hz.total_cmp(&b.f_hz).then(a.entry.id.cmp(&b.entry.id)));
        let k = set.len().div_ceil(max).max(1);
        let mut parts: Vec<Vec<Candidate>> = vec![Vec::new(); k];
        for (i, c) in set.into_iter().enumerate() {
            parts[i % k].push(c);
        }
        for (j, members) in parts.into_iter().enumerate() {
            let key = if k > 1 {
                format!("{key}#{}/{k}", j + 1)
            } else {
                key.clone()
            };
            let hash = membership_hash(&members, cfg);
            out.push(Group { key, members, hash });
        }
    }
    out
}

// ---------------------------------------------------------------- the combined record

/// One member, as the combined record keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionMember {
    pub id: String,
    pub record_id: String,
    pub content_hash: String,
    pub body_hash: String,
    pub substrate: String,
    pub title: String,
    pub layer: u32,
    pub kernel: String,
    pub context: String,
    pub demand: String,
    pub measured_hz: f64,
    pub requested_hz: f64,
    pub tolerance_pct: f64,
    pub reward: f64,
    /// The member's AARNN kernel portion and runner interface, verbatim.
    pub kernel_portion: String,
    pub runner_interface: String,
    /// Where its parts went on the board.
    pub map: synth::MemberMap,
}

/// The `interwoven` section of a combined record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub schema: String,
    pub algorithm: String,
    pub membership_hash: String,
    pub group: String,
    pub selection: String,
    pub members: Vec<SectionMember>,
    pub selections: Vec<physics::Selection>,
    pub pairs: Vec<physics::PairCheck>,
    pub shared: Vec<String>,
    pub packages: usize,
    pub sum_output: bool,
    pub design: DesignParams,
    pub verification: Verification,
    pub benefit: Benefit,
}

fn printable(s: &str, max: usize) -> bool {
    s.len() <= max && s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
}

/// Validate a record's `interwoven` section (called from ingest).
pub fn validate_section(v: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(v).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_SECTION_BYTES {
        return Err(format!("interwoven: larger than {MAX_SECTION_BYTES} bytes"));
    }
    let s: Section = serde_json::from_value(v.clone()).map_err(|e| format!("interwoven: {e}"))?;
    if s.schema != SECTION_SCHEMA {
        return Err(format!(
            "interwoven.schema {} is not {SECTION_SCHEMA}",
            s.schema
        ));
    }
    if s.membership_hash.len() != 64 || !s.membership_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("interwoven.membership_hash: 64 hex digits".into());
    }
    if !(2..=8).contains(&s.members.len()) {
        return Err("interwoven.members: 2 to 8 members".into());
    }
    if s.selections.len() != s.members.len() {
        return Err("interwoven.selections: one per member".into());
    }
    for m in &s.members {
        if !valid_id(&m.id) || !valid_id(&m.record_id) {
            return Err(format!("interwoven.members: bad id '{}'", m.id));
        }
        for (name, text, max) in [
            ("title", &m.title, 512),
            ("kernel", &m.kernel, 128),
            ("context", &m.context, 512),
            ("demand", &m.demand, 128),
            ("kernel_portion", &m.kernel_portion, 4096),
            ("runner_interface", &m.runner_interface, 4096),
        ] {
            if !printable(text, max) {
                return Err(format!(
                    "interwoven.members.{name}: at most {max} bytes of printable text"
                ));
            }
        }
        if !s.selections.iter().any(|x| x.member == m.id) {
            return Err(format!("interwoven: no selection for member {}", m.id));
        }
    }
    for x in &s.selections {
        if !x.passive || x.mechanism != "resonant_capture" {
            return Err(format!(
                "interwoven: member {} must be selected by passive stimulus physics",
                x.member
            ));
        }
        if !(x.inject_value_si.is_finite() && x.inject_value_si > 0.0) {
            return Err(format!(
                "interwoven: member {} has no selector value",
                x.member
            ));
        }
    }
    if !s.verification.passed {
        return Err("interwoven: only a verified board is a record".into());
    }
    Ok(())
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

fn id_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn build_record(
    group: &Group,
    kept: &[&Candidate],
    design: &GroupDesign,
    merged: &synth::Merged,
    verification: Verification,
    benefit: Benefit,
    params: DesignParams,
    now: f64,
) -> Result<CircuitRecord, String> {
    let lowest = kept
        .iter()
        .min_by(|a, b| a.f_hz.total_cmp(&b.f_hz))
        .ok_or("no members")?;
    let weakest = kept
        .iter()
        .min_by(|a, b| {
            a.entry
                .record
                .evidence
                .reward
                .total_cmp(&b.entry.record.evidence.reward)
        })
        .ok_or("no members")?;
    let lr = &lowest.entry.record;
    let kernel = lr.aarnn.kernel.clone();
    let id = format!("interwoven-{}-{}", id_safe(&kernel), &group.hash[..16]);
    let freqs: Vec<String> = kept.iter().map(|c| format!("{:.2} Hz", c.f_hz)).collect();
    let title = clip(
        &format!(
            "Interwoven board: {} {} oscillators selected by stimulus frequency on one input",
            freqs.join(" + "),
            kernel
        ),
        512,
    );
    let members: Vec<SectionMember> = kept
        .iter()
        .zip(&merged.members)
        .map(|(c, map)| {
            let r = &c.entry.record;
            SectionMember {
                id: c.entry.id.clone(),
                record_id: r.id.clone(),
                content_hash: c.entry.hash.clone(),
                body_hash: c.entry.body.clone(),
                substrate: substrate_name(r.substrate).into(),
                title: clip(&r.title, 512),
                layer: r.aarnn.layer,
                kernel: r.aarnn.kernel.clone(),
                context: clip(&r.aarnn.context, 512),
                demand: clip(&r.aarnn.demand, 128),
                measured_hz: r.behaviour.measured_hz,
                requested_hz: r.behaviour.requested_hz,
                tolerance_pct: r.behaviour.tolerance_pct,
                reward: r.evidence.reward,
                kernel_portion: clip(&r.aarnn.portion, 4096),
                runner_interface: clip(&r.aarnn.runner_interface, 4096),
                map: map.clone(),
            }
        })
        .collect();
    let mut lines = vec![format!(
        "{} validated {} circuits on one board, sharing one stimulus input IN. Each member is \
         selected only by the physics of the incoming stimulus: a stimulus inside a member's \
         lock range captures that member (phase lock through one passive resistor or capacitor \
         into its own loop); every other member keeps running at its own frequency. No switch, \
         multiplexer or controller. With IN undriven every member runs as it was validated.",
        kept.len(),
        kernel
    )];
    for (sel, m) in design.selections.iter().zip(&members) {
        lines.push(format!(
            "{} ({}, layer {}, {}): {}",
            m.map.prefix, m.id, m.layer, m.demand, sel.description
        ));
    }
    lines.push(format!(
        "Verified in ngspice (SIMULATED, never built): {} runs, worst crosstalk {:.2} % (bound \
         {:.1} %). Against {} separate boards it saves {:.1} % of the area, {:.1} % of the \
         parts, {:.1} % of the cost and {:.1} % of the supply power.",
        verification.runs.len(),
        100.0 * verification.worst_crosstalk,
        100.0 * verification.tolerances.crosstalk_max,
        benefit.separate_total.boards,
        benefit.area_saved_pct,
        benefit.parts_saved_pct,
        benefit.cost_saved_pct,
        benefit.power_saved_pct
    ));
    lines.push(
        "The members' records are kept unchanged; behaviour and evidence here are the \
         lowest-frequency and the weakest member's, so the combined board never claims more \
         than its members."
            .into(),
    );
    let description = clip(&lines.join("\n"), 16_384);
    let portion = clip(
        &format!(
            "Interwoven board carrying {} AARNN kernel portions, each selected by stimulus \
             physics (see interwoven.members[].kernel_portion): {}",
            members.len(),
            members
                .iter()
                .map(|m| format!(
                    "{} layer {} {} ({})",
                    m.map.prefix, m.layer, m.demand, m.kernel
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        4096,
    );
    let runner = clip(
        &members
            .iter()
            .map(|m| format!("{}: {}", m.map.prefix, m.runner_interface))
            .collect::<Vec<_>>()
            .join("\n"),
        4096,
    );
    let context = clip(
        &format!(
            "interwoven {}: {}",
            &group.hash[..16],
            members
                .iter()
                .map(|m| m.context.as_str())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        512,
    );
    let idle_low = verification
        .members
        .iter()
        .find(|m| m.member == lowest.entry.id)
        .and_then(|m| m.f_idle_hz);
    let section = Section {
        schema: SECTION_SCHEMA.into(),
        algorithm: ALGORITHM.into(),
        membership_hash: group.hash.clone(),
        group: group.key.clone(),
        selection: "stimulus physics only: resonant capture of each member's own loop through \
                    one passive part from the shared input"
            .into(),
        members,
        selections: design.selections.clone(),
        pairs: design.pairs.clone(),
        shared: merged.shared.clone(),
        packages: merged.packages,
        sum_output: merged.sum_output,
        design: params,
        verification: verification.clone(),
        benefit,
    };
    let mut evidence: Evidence = weakest.entry.record.evidence.clone();
    evidence.event = "interwoven_merge".into();
    let record = CircuitRecord {
        schema: SCHEMA,
        id,
        substrate: aarnn_fpaa_orchestrator::circuit::Substrate::FpaaSimulated,
        board: format!(
            "AMES interwoven PCB (SPICE only, never built): {} members on one shared input",
            kept.len()
        ),
        logged_unix_s: now,
        title,
        description,
        fpaa: FpaaReproduction {
            device: "none: PCB-only combined board (each member keeps its own FPAA reproduction \
                     in its record)"
                .into(),
            chip: 0,
            cab: 0,
            primary: None,
            caps: [0; 8],
            sys_code: None,
            clock0_code: None,
            aclk_hz: 0.0,
            f_cab_hz: None,
            blocks: Vec::new(),
            board_id: None,
            host: None,
        },
        behaviour: lr.behaviour.clone(),
        aarnn: AarnnPortion {
            layer: lr.aarnn.layer,
            kernel: KIND.into(),
            portion,
            runner_interface: runner,
            demand: KIND.into(),
            context,
            amplitude: 0.0,
            phase_rad: 0.0,
            log2_ratio: 0.0,
        },
        evidence,
        spice: Some(merged.spice.clone()),
        spice_check: Some(SpiceCheck {
            simulator: verification.simulator.clone(),
            simulated_hz: idle_low,
            error_vs_measured_pct: idle_low.map(|f| 100.0 * (f / lr.behaviour.measured_hz - 1.0)),
            ok: verification.passed,
            detail: clip(
                &format!(
                    "interweave verification: {} ngspice runs, every member reproduced alone \
                     and captured only by its own stimulus; worst crosstalk {:.2} %",
                    verification.runs.len(),
                    100.0 * verification.worst_crosstalk
                ),
                1024,
            ),
        }),
        origin: None,
        interwoven: Some(serde_json::to_value(&section).map_err(|e| e.to_string())?),
    };
    crate::store::validate_record(&record)?;
    Ok(record)
}

// ---------------------------------------------------------------- evaluation

/// What an evaluation runs with.
pub struct EvalContext<'a> {
    pub cfg: &'a InterweaveConfig,
    /// Plan (propose) or Run (verify); run without a simulator plans.
    pub mode: Mode,
    pub spice: Option<&'a str>,
    pub cancel: &'a AtomicBool,
    pub now: f64,
    /// Combined records already in the store, by [`members_key`].
    pub existing: &'a BTreeMap<String, String>,
}

pub struct Outcome {
    pub evaluation: Evaluation,
    pub record: Option<CircuitRecord>,
}

fn brief(c: &Candidate) -> MemberBrief {
    let r = &c.entry.record;
    MemberBrief {
        id: c.entry.id.clone(),
        record_id: r.id.clone(),
        substrate: substrate_name(r.substrate).into(),
        layer: r.aarnn.layer,
        kernel: r.aarnn.kernel.clone(),
        context: r.aarnn.context.clone(),
        f_pcb_hz: c.f_hz,
        measured_hz: r.behaviour.measured_hz,
        reward: r.evidence.reward,
    }
}

/// Evaluate one group (blocking: SPICE and place-and-route).
pub fn evaluate(group: &Group, ctx: &EvalContext<'_>) -> Outcome {
    let started = Instant::now();
    let verifying = ctx.mode == Mode::Run && ctx.spice.is_some();
    let mut ev = Evaluation {
        id: String::new(),
        unix_s: ctx.now,
        mode: if verifying { Mode::Run } else { Mode::Plan },
        group: group.key.clone(),
        membership_hash: group.hash.clone(),
        members: group.members.iter().map(brief).collect(),
        verdict: Verdict::Error,
        summary: String::new(),
        reasons: Vec::new(),
        design: None,
        benefit: None,
        verification: None,
        netlist: None,
        record: None,
        wall_s: 0.0,
    };
    let record = evaluate_into(group, ctx, verifying, &mut ev);
    ev.wall_s = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    Outcome {
        evaluation: ev,
        record,
    }
}

fn finish(ev: &mut Evaluation, verdict: Verdict, summary: String, reasons: Vec<String>) {
    ev.verdict = verdict;
    ev.summary = summary;
    ev.reasons = reasons;
}

/// Never lay out, verify or store the same merge twice: are these members
/// already on one combined record (by [`members_key`])?
fn already_combined(ev: &mut Evaluation, ctx: &EvalContext<'_>, members: &[&Candidate]) -> bool {
    let key = members_key(members.iter().map(|c| c.entry.body.as_str()));
    let Some(id) = ctx.existing.get(&key) else {
        return false;
    };
    finish(
        ev,
        Verdict::AlreadyMerged,
        format!(
            "{} already share a combined board: {id}",
            members
                .iter()
                .map(|c| c.entry.id.as_str())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        vec![format!("a combined record with these members exists: {id}")],
    );
    ev.record = Some(id.clone());
    true
}

fn evaluate_into(
    group: &Group,
    ctx: &EvalContext<'_>,
    verifying: bool,
    ev: &mut Evaluation,
) -> Option<CircuitRecord> {
    let cfg = ctx.cfg;
    let params = cfg.design_params();
    let names: Vec<&str> = group.members.iter().map(|c| c.entry.id.as_str()).collect();
    // The whole group may share a board already (made under other knobs):
    // checked before any SPICE.
    if already_combined(ev, ctx, &group.members.iter().collect::<Vec<_>>()) {
        return None;
    }
    let mut phys = Vec::new();
    for c in &group.members {
        match MemberPhysics::from_record(&c.entry.id, &c.entry.record, c.topology.clone()) {
            Some(m) => phys.push(m),
            None => {
                finish(
                    ev,
                    Verdict::Unsupported,
                    format!("{}: no usable frequency in its record", c.entry.id),
                    vec![],
                );
                return None;
            }
        }
    }
    let vcfg = verify::VerifyConfig {
        binary: ctx.spice.unwrap_or("ngspice"),
        timeout: cfg.spice_timeout,
        cancel: ctx.cancel,
        source_ohms: cfg.source_ohms,
        max_sim_s: cfg.max_sim_s,
        stimulus_v: cfg.stimulus_v,
        level_spread: cfg.level_spread,
        tolerances: cfg.tolerances(),
    };
    // Run mode measures every member alone first: its frequency and the
    // amplitude the selector is sized from.
    let mut baselines: BTreeMap<String, verify::Baseline> = BTreeMap::new();
    if verifying {
        for (m, c) in phys.iter_mut().zip(&group.members) {
            match verify::baseline(&c.entry.id, &c.entry.record, &c.topology, &vcfg) {
                Ok(b) => {
                    m.amplitude_v = b.inject_v;
                    m.amplitude_source = "spice".into();
                    m.f_pcb_hz = b.f_hz;
                    baselines.insert(c.entry.id.clone(), b);
                }
                Err(e) => {
                    finish(
                        ev,
                        Verdict::Error,
                        format!("{}: SPICE of the member alone failed", c.entry.id),
                        vec![e],
                    );
                    return None;
                }
            }
        }
    }
    let design = physics::design(&phys, &params);
    ev.design = Some(design.clone());
    if !design.separable {
        finish(
            ev,
            Verdict::NotSeparable,
            format!(
                "{} cannot share one input: no passive stimulus physics tells them apart \
                 within the margins",
                names.join(" + ")
            ),
            design.reasons.clone(),
        );
        return None;
    }
    let kept: Vec<&Candidate> = design
        .selections
        .iter()
        .filter_map(|s| group.members.iter().find(|c| c.entry.id == s.member))
        .collect();
    // The members the design keeps may share a board already, from a
    // group that differed only in members the design drops.
    if already_combined(ev, ctx, &kept) {
        return None;
    }
    let mut notes: Vec<String> = design
        .dropped
        .iter()
        .map(|(id, why)| format!("dropped {id}: {why}"))
        .collect();
    for p in design.pairs.iter().filter_map(|p| p.harmonic.as_ref()) {
        notes.push(p.clone());
    }
    let inputs: Vec<synth::MemberInput<'_>> = kept
        .iter()
        .zip(&design.selections)
        .map(|(c, s)| synth::MemberInput {
            id: &c.entry.id,
            record: &c.entry.record,
            topology: &c.topology,
            coupling: s.coupling,
            value_si: s.inject_value_si,
        })
        .collect();
    let sum = match cfg.sum {
        SumPolicy::On => true,
        SumPolicy::Off => false,
        SumPolicy::Auto => kept.windows(2).all(|w| {
            w[0].entry.record.aarnn.runner_interface == w[1].entry.record.aarnn.runner_interface
        }),
    };
    let title = format!(
        "AMES interwoven board: {}",
        kept.iter()
            .map(|c| format!("{:.2} Hz", c.f_hz))
            .collect::<Vec<_>>()
            .join(" + ")
    );
    let merged = match synth::synthesise(&inputs, &title, sum) {
        Ok(m) => m,
        Err(e) => {
            finish(
                ev,
                Verdict::Unsupported,
                "the members could not be combined into one netlist".into(),
                vec![e],
            );
            return None;
        }
    };
    ev.netlist = Some(merged.spice.netlist.clone());
    // Benefit: every board laid out and priced.
    // A layout that runs out of time or is cancelled is an error (retried
    // up to `max_attempts`); only a board that cannot be made is
    // `layout_failed`.
    let layout_error = |ev: &mut Evaluation, board: String, e: benefit::BoardError| {
        let (verdict, summary) = if e.retryable() {
            (
                Verdict::Error,
                format!("{board} was not laid out in time (retried)"),
            )
        } else {
            (
                Verdict::LayoutFailed,
                format!("{board} could not be laid out"),
            )
        };
        finish(ev, verdict, summary, vec![e.message().to_string()]);
    };
    let mut separate = Vec::new();
    for c in &kept {
        let spice = c.entry.record.spice.as_ref().expect("candidates have one");
        match benefit::board_stats(&c.entry.id, spice, false, cfg.layout_timeout, ctx.cancel) {
            Ok(b) => separate.push(b),
            Err(e) => {
                layout_error(ev, format!("{}'s own board", c.entry.id), e);
                return None;
            }
        }
    }
    let combined = match benefit::board_stats(
        "combined",
        &merged.spice,
        true,
        cfg.layout_timeout,
        ctx.cancel,
    ) {
        Ok(b) => b,
        Err(e) => {
            layout_error(ev, "the combined board".into(), e);
            return None;
        }
    };
    let b = benefit::assess(separate, combined, cfg.min_benefit_pct);
    ev.benefit = Some(b.clone());
    if !b.combined.routes_cleanly() {
        finish(
            ev,
            Verdict::LayoutFailed,
            "the combined board does not route cleanly".into(),
            b.reasons.clone(),
        );
        return None;
    }
    if !b.beneficial {
        let mut reasons = b.reasons.clone();
        reasons.extend(notes);
        finish(
            ev,
            Verdict::NotBeneficial,
            format!(
                "separable, but one board is not worth it: {:.1} % area, {:.1} % parts, {:.1} % \
                 cost, {:.1} % power saved",
                b.area_saved_pct, b.parts_saved_pct, b.cost_saved_pct, b.power_saved_pct
            ),
            reasons,
        );
        return None;
    }
    if !verifying {
        let mut reasons = b.reasons.clone();
        reasons.push(if ctx.mode == Mode::Run {
            "run mode needs a SPICE binary (AMES_SPICE) to verify: proposed only".into()
        } else {
            "plan mode: run mode verifies it in ngspice and ingests it".into()
        });
        reasons.extend(notes);
        finish(
            ev,
            Verdict::Proposed,
            format!(
                "{} could share one board selected by stimulus frequency (saves {:.1} % area, \
                 {:.1} % parts; not yet verified in SPICE)",
                kept.iter()
                    .map(|c| c.entry.id.as_str())
                    .collect::<Vec<_>>()
                    .join(" + "),
                b.area_saved_pct,
                b.parts_saved_pct
            ),
            reasons,
        );
        return None;
    }
    // Verification: every member alone, on the board idle, captured, loud
    // and in pairs.
    let vmembers: Vec<verify::VMember<'_>> = design
        .selections
        .iter()
        .zip(&merged.members)
        .zip(&kept)
        .map(|((s, map), c)| {
            let m = phys
                .iter()
                .find(|m| m.id == s.member)
                .expect("selections come from members");
            verify::VMember {
                id: &c.entry.id,
                f_req_hz: m.f_req_hz,
                tol: m.tol,
                f_chip_hz: m.f_chip_hz,
                lambda_required: s.lambdas.required,
                lambda_design: s.lambdas.design,
                primary: map.primary.clone(),
                quadrature: map.quadrature.clone(),
                baseline: baselines[&c.entry.id].clone(),
            }
        })
        .collect();
    // The source sees the termination in parallel with every resistor into
    // a virtual ground (capacitors are megohms at these frequencies).
    let g: f64 = 1.0 / synth::TERMINATION_OHMS
        + design
            .selections
            .iter()
            .filter(|s| s.coupling == Coupling::Resistor)
            .map(|s| 1.0 / s.inject_value_si)
            .sum::<f64>();
    let v = match verify::verify(&merged.spice.netlist, &vmembers, 1.0 / g, &vcfg) {
        Ok(v) => v,
        Err(e) => {
            finish(
                ev,
                Verdict::Error,
                "the ngspice verification did not complete".into(),
                vec![e],
            );
            return None;
        }
    };
    ev.verification = Some(v.clone());
    if !v.passed {
        let mut reasons: Vec<String> = v.failures.iter().take(24).cloned().collect();
        if v.failures.len() > 24 {
            reasons.push(format!("... and {} more", v.failures.len() - 24));
        }
        finish(
            ev,
            Verdict::VerificationFailed,
            format!(
                "separable and beneficial on paper, but ngspice does not confirm it ({} \
                 failure(s), worst crosstalk {:.2} %)",
                v.failures.len(),
                100.0 * v.worst_crosstalk
            ),
            reasons,
        );
        return None;
    }
    match build_record(
        group,
        &kept,
        &design,
        &merged,
        v.clone(),
        b.clone(),
        params,
        ctx.now,
    ) {
        Ok(record) => {
            let mut reasons = b.reasons.clone();
            reasons.push(format!(
                "verified: {} ngspice runs, worst crosstalk {:.2} % (bound {:.1} %)",
                v.runs.len(),
                100.0 * v.worst_crosstalk,
                100.0 * cfg.crosstalk_max
            ));
            reasons.extend(notes);
            finish(
                ev,
                Verdict::Merged,
                format!(
                    "combined {} on one board (saves {:.1} % area, {:.1} % parts), verified",
                    kept.iter()
                        .map(|c| c.entry.id.as_str())
                        .collect::<Vec<_>>()
                        .join(" + "),
                    b.area_saved_pct,
                    b.parts_saved_pct
                ),
                reasons,
            );
            ev.record = Some(record.id.clone());
            Some(record)
        }
        Err(e) => {
            finish(
                ev,
                Verdict::Error,
                "the combined record failed validation".into(),
                vec![e],
            );
            None
        }
    }
}

// ---------------------------------------------------------------- the pass

/// The combined records in the store, each under its group's membership
/// hash and under the members it actually carries ([`members_key`]).
#[derive(Debug, Default)]
pub struct InStore {
    pub by_membership: BTreeMap<String, String>,
    pub by_members: BTreeMap<String, String>,
}

impl InStore {
    /// The combined record this one would duplicate, if any.
    pub fn duplicate_of(&self, r: &CircuitRecord) -> Option<String> {
        let by_hash = r
            .interwoven
            .as_ref()
            .and_then(|v| v.get("membership_hash")?.as_str())
            .and_then(|h| self.by_membership.get(h));
        by_hash
            .or_else(|| {
                record_members_key(r)
                    .as_ref()
                    .and_then(|k| self.by_members.get(k))
            })
            .cloned()
    }
}

pub fn merged_in_store(entries: &[Arc<CircuitEntry>]) -> InStore {
    let mut out = InStore::default();
    for e in entries {
        let Some(sec) = e.record.interwoven.as_ref() else {
            continue;
        };
        if let Some(h) = sec.get("membership_hash").and_then(Value::as_str) {
            out.by_membership.insert(h.to_string(), e.id.clone());
        }
        if let Some(k) = record_members_key(&e.record) {
            out.by_members.insert(k, e.id.clone());
        }
    }
    out
}

/// One pass over the store (blocking).
pub fn run_pass(app: &App, mode: Mode) -> (PassSummary, Vec<Outcome>) {
    let started = Instant::now();
    let cfg = &app.discovery.cfg.interweave;
    let verifying = mode == Mode::Run && app.cfg.spice.is_some();
    let eff = if verifying { Mode::Run } else { Mode::Plan };
    let now = now_unix();
    let entries = app.store.all();
    let (candidates, exclusions) = select(&entries);
    let n_candidates = candidates.len();
    let all = groups(candidates, cfg);
    let seen = lock(&app.discovery.state).interweave.seen.clone();
    let in_store = merged_in_store(&entries);
    let mut summary = PassSummary {
        unix_s: now,
        mode: Some(eff),
        verifying,
        candidates: n_candidates,
        excluded: exclusions.len(),
        exclusions: exclusions.into_iter().take(MAX_EXCLUSIONS_SHOWN).collect(),
        note: (mode == Mode::Run && !verifying)
            .then(|| "run mode without a SPICE binary: proposals only".to_string()),
        ..PassSummary::default()
    };
    let mut outcomes = Vec::new();
    let ctx = EvalContext {
        cfg,
        mode: eff,
        spice: app.cfg.spice.as_deref(),
        cancel: &app.pool.cancel,
        now,
        existing: &in_store.by_members,
    };
    for g in &all {
        let members: Vec<String> = g.members.iter().map(|c| c.entry.id.clone()).collect();
        let status = if g.members.len() < 2 {
            "single".to_string()
        } else if let Some(id) = in_store.by_membership.get(&g.hash) {
            summary.skipped += 1;
            format!("skipped (already combined as {id})")
        } else if !needs_evaluation(seen.get(&g.hash), eff, cfg.max_attempts) {
            summary.skipped += 1;
            format!(
                "skipped ({} before; re-evaluated when its membership changes)",
                seen[&g.hash].verdict.name()
            )
        } else if summary.evaluated >= cfg.max_groups {
            summary.deferred += 1;
            "deferred (max groups per pass)".to_string()
        } else if app.pool.cancel.load(Ordering::Relaxed) {
            summary.deferred += 1;
            summary.cancelled = true;
            "deferred (shutting down)".to_string()
        } else {
            let out = evaluate(g, &ctx);
            if app.pool.cancel.load(Ordering::Relaxed) {
                // Cut short by the shutdown: nothing is decided, so nothing
                // is recorded; the group is evaluated again next pass.
                summary.deferred += 1;
                summary.cancelled = true;
                "cancelled (shutting down; evaluated again next pass)".to_string()
            } else {
                summary.evaluated += 1;
                outcomes.push(out);
                "evaluated".to_string()
            }
        };
        summary.groups.push(GroupBrief {
            key: g.key.clone(),
            membership_hash: g.hash.clone(),
            members,
            status,
        });
    }
    summary.wall_s = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    (summary, outcomes)
}

/// Clears the in-flight flag however the pass ends.
struct InFlight(Arc<App>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0
            .discovery
            .interweave_in_flight
            .store(false, Ordering::Release);
    }
}

/// Called from every discovery tick: starts a pass in the background when
/// one is due and none is running. Handlers never wait for it.
pub fn maybe_start(app: &Arc<App>) {
    let d = &app.discovery;
    let mode = d.cfg.interweave.effective_mode(d.cfg.mode);
    if mode == Mode::Off {
        return;
    }
    let last = lock(&d.state).interweave.last_pass_unix_s;
    if !due(last, now_unix(), d.cfg.interweave.every) {
        return;
    }
    if d.interweave_in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    let a = app.clone();
    tokio::spawn(async move {
        let _guard = InFlight(a.clone());
        pass(&a, mode).await;
    });
}

/// One pass: evaluate on a worker thread, ingest accepted boards under the
/// store's ingest lock, record every decision.
pub async fn pass(app: &Arc<App>, mode: Mode) -> Option<PassSummary> {
    let a = app.clone();
    let (summary, outcomes) = match tokio::task::spawn_blocking(move || run_pass(&a, mode)).await {
        Ok(x) => x,
        Err(e) => {
            eprintln!("ames-web: interweave pass: {e}");
            let mut s = lock(&app.discovery.state);
            s.interweave.last_pass_unix_s = now_unix();
            app.discovery.touch();
            return None;
        }
    };
    let mut finished = Vec::new();
    for mut out in outcomes {
        if let Some(record) = out.record.take() {
            let _g = app.store.ingest_lock.lock().await;
            let a = app.clone();
            let res = tokio::task::spawn_blocking(move || {
                if let Some(id) = merged_in_store(&a.store.all()).duplicate_of(&record) {
                    return Ok((id, false));
                }
                a.store.ingest(record).map(|(e, new)| (e.id.clone(), new))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            match res {
                Ok((id, true)) => {
                    out.evaluation.record = Some(id.clone());
                    if let Some(e) = app.store.get(&id) {
                        let _ = app
                            .events
                            .send(crate::events::Event::circuit(json!(e.summary())));
                    }
                }
                Ok((id, false)) => {
                    out.evaluation.verdict = Verdict::AlreadyMerged;
                    out.evaluation.record = Some(id.clone());
                    out.evaluation
                        .reasons
                        .push(format!("a combined record with these members exists: {id}"));
                }
                Err(e) => {
                    out.evaluation.verdict = Verdict::Error;
                    out.evaluation.summary = "the verified board could not be stored".into();
                    out.evaluation.reasons.push(e);
                    out.evaluation.record = None;
                }
            }
        }
        finished.push(out.evaluation);
    }
    {
        let d = &app.discovery;
        let mut s = lock(&d.state);
        record_pass(&mut s, &summary, &mut finished);
        d.touch();
    }
    for ev in &finished {
        emit(
            app,
            if ev.verdict == Verdict::Merged {
                "interweave_merged"
            } else {
                "interweave_evaluation"
            },
            json!({
                "evaluation": ev.id, "verdict": ev.verdict, "group": ev.group,
                "members": ev.members.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
                "summary": ev.summary, "record": ev.record,
            }),
        );
    }
    emit(
        app,
        "interweave_pass",
        json!({
            "mode": summary.mode, "candidates": summary.candidates, "groups": summary.groups.len(),
            "evaluated": summary.evaluated, "skipped": summary.skipped, "deferred": summary.deferred,
        }),
    );
    let a = app.clone();
    let _ = tokio::task::spawn_blocking(move || a.discovery.save_if_dirty()).await;
    Some(summary)
}

/// Fold a pass into the discovery state: evaluations, the membership map
/// and one decision per evaluation. Each evaluation gets its id here, in
/// place, so the events sent afterwards carry it. A pass cut short by a
/// shutdown does not count towards the interval: the next start runs it
/// again (finished groups are skipped then by the membership map).
pub fn record_pass(s: &mut State, summary: &PassSummary, evaluations: &mut [Evaluation]) {
    s.interweave.passes += 1;
    if !summary.cancelled {
        s.interweave.last_pass_unix_s = summary.unix_s;
    }
    s.interweave.last_pass = Some(summary.clone());
    for ev in evaluations.iter_mut() {
        s.interweave.seq += 1;
        ev.id = format!("iw-{}", s.interweave.seq);
        let attempts = match s.interweave.seen.get(&ev.membership_hash) {
            Some(prev) if prev.verdict == Verdict::Error && ev.verdict == Verdict::Error => {
                prev.attempts + 1
            }
            _ => 1,
        };
        s.interweave.seen.insert(
            ev.membership_hash.clone(),
            Seen {
                verdict: ev.verdict,
                mode: ev.mode,
                attempts,
                unix_s: ev.unix_s,
                evaluation: ev.id.clone(),
                group: ev.group.clone(),
            },
        );
        if ev.verdict == Verdict::Merged {
            s.interweave.merged_total += 1;
        }
        let kernel = ev.members.first().map(|m| m.kernel.clone());
        s.decide(
            "interweave",
            kernel.as_deref(),
            None,
            format!("{}: {} ({})", ev.id, ev.summary, ev.verdict.name()),
            ev.reasons.iter().take(12).cloned().collect(),
        );
        s.interweave.evaluations.push_back(ev.clone());
    }
    s.interweave.trim();
}

// ---------------------------------------------------------------- views

fn verdict_counts(s: &InterweaveState) -> BTreeMap<&'static str, usize> {
    let mut counts: BTreeMap<&'static str, usize> =
        Verdict::ALL.iter().map(|v| (v.name(), 0)).collect();
    for x in s.seen.values() {
        *counts.entry(x.verdict.name()).or_default() += 1;
    }
    counts
}

fn evaluation_brief(ev: &Evaluation) -> Value {
    json!({
        "id": ev.id, "unix_s": ev.unix_s, "mode": ev.mode, "group": ev.group,
        "membership_hash": ev.membership_hash,
        "members": ev.members, "verdict": ev.verdict, "summary": ev.summary,
        "reasons": ev.reasons, "record": ev.record, "wall_s": ev.wall_s,
        "area_saved_pct": ev.benefit.as_ref().map(|b| b.area_saved_pct),
        "parts_saved_pct": ev.benefit.as_ref().map(|b| b.parts_saved_pct),
        "worst_crosstalk": ev.verification.as_ref().map(|v| v.worst_crosstalk),
    })
}

/// The overview's section (the caller holds the state lock).
pub fn overview_section(app: &App, s: &State) -> Value {
    let d = &app.discovery;
    let c = &d.cfg.interweave;
    let mode = c.effective_mode(d.cfg.mode);
    let st = &s.interweave;
    json!({
        "mode": mode,
        "verifying": mode == Mode::Run && app.cfg.spice.is_some(),
        "every_s": c.every.as_secs_f64(),
        "in_flight": d.interweave_in_flight.load(Ordering::Relaxed),
        "passes": st.passes,
        "last_pass_unix_s": st.last_pass_unix_s,
        "next_pass_unix_s": if mode == Mode::Off { Value::Null } else { json!(st.last_pass_unix_s + c.every.as_secs_f64()) },
        "merged_total": st.merged_total,
        "verdicts": verdict_counts(st),
        "recent": st.evaluations.iter().rev().take(10).map(evaluation_brief).collect::<Vec<_>>(),
    })
}

pub const LIMITS: &[&str] = &[
    "Free-running oscillators only: they are selected by resonant capture of their own loop (a stimulus inside a member's lock range pulls it into phase lock; elsewhere it keeps its own frequency with a small forced response). Nothing switches a member on or off: that would change what it is.",
    "Driven circuits (low passes) are not separable: each responds to every stimulus in its passband, and their passbands are nested.",
    "Passive LC band selection is not used: at the oscillators' 5-30 Hz it would need inductors of about a hundred henries; RC sections alone are too weak (Q at most 0.5). The members' own loops are the resonators.",
    "Selection is by frequency band; amplitude, polarity, DC level and duration are given per member as the window a stimulus must keep, not used to select.",
    "Verified in ngspice with ideal op-amps (gain 1e6) and the records' own limiter models; never built or measured. PCB amplitude is the limiter's, not the chip's.",
    "Members' records are never changed or deleted; the combined record carries the weakest member's evidence and is ranked with its members.",
];

/// `GET /api/ames/v1/discovery/interweave`.
pub fn view(app: &App) -> Value {
    let d = &app.discovery;
    let c = &d.cfg.interweave;
    let mode = c.effective_mode(d.cfg.mode);
    let s = lock(&d.state);
    let st = &s.interweave;
    let merged: Vec<Value> = app
        .store
        .all()
        .into_iter()
        .filter_map(|e| {
            let sec = e.record.interwoven.as_ref()?;
            Some(json!({
                "id": e.id,
                "title": e.record.title,
                "membership_hash": sec.get("membership_hash"),
                "members": sec.get("members").and_then(|m| m.as_array()).map(|ms| ms.iter().map(|m| json!({"id": m.get("id"), "prefix": m.pointer("/map/prefix"), "measured_hz": m.get("measured_hz"), "layer": m.get("layer")})).collect::<Vec<_>>()),
                "area_saved_pct": sec.pointer("/benefit/area_saved_pct"),
                "parts_saved_pct": sec.pointer("/benefit/parts_saved_pct"),
                "worst_crosstalk": sec.pointer("/verification/worst_crosstalk"),
                "logged_unix_s": e.record.logged_unix_s,
            }))
        })
        .collect();
    json!({
        "mode": mode,
        "configured_mode": c.mode,
        "discovery_mode": d.cfg.mode,
        "verifying": mode == Mode::Run && app.cfg.spice.is_some(),
        "simulator": app.cfg.spice,
        "config": c,
        "in_flight": d.interweave_in_flight.load(Ordering::Relaxed),
        "passes": st.passes,
        "last_pass_unix_s": st.last_pass_unix_s,
        "next_pass_unix_s": if mode == Mode::Off { Value::Null } else { json!(st.last_pass_unix_s + c.every.as_secs_f64()) },
        "last_pass": st.last_pass,
        "merged_total": st.merged_total,
        "verdicts": verdict_counts(st),
        "evaluations": st.evaluations.iter().rev().take(50).collect::<Vec<_>>(),
        "merged": merged,
        "selection": "stimulus physics only: one passive resistor or capacitor per member from the shared input into its own loop; no switch, multiplexer or controller",
        "limits": LIMITS,
    })
}

/// Prometheus lines (the caller holds the state lock).
pub fn metrics(app: &App, s: &State, out: &mut String) {
    let st = &s.interweave;
    let d = &app.discovery;
    out.push_str("# HELP ames_interweave_passes_total Interweave passes run.\n# TYPE ames_interweave_passes_total counter\n");
    out.push_str(&format!("ames_interweave_passes_total {}\n", st.passes));
    out.push_str("# HELP ames_interweave_last_pass_unix_s When the last interweave pass ran.\n# TYPE ames_interweave_last_pass_unix_s gauge\n");
    out.push_str(&format!(
        "ames_interweave_last_pass_unix_s {}\n",
        st.last_pass_unix_s
    ));
    out.push_str("# HELP ames_interweave_in_flight An interweave pass is running.\n# TYPE ames_interweave_in_flight gauge\n");
    out.push_str(&format!(
        "ames_interweave_in_flight {}\n",
        u8::from(d.interweave_in_flight.load(Ordering::Relaxed))
    ));
    out.push_str("# HELP ames_interweave_memberships Group memberships by their last verdict.\n# TYPE ames_interweave_memberships gauge\n");
    for (v, n) in verdict_counts(st) {
        out.push_str(&format!(
            "ames_interweave_memberships{{verdict=\"{v}\"}} {n}\n"
        ));
    }
    out.push_str("# HELP ames_interweave_merged_total Combined boards verified and ingested.\n# TYPE ames_interweave_merged_total counter\n");
    out.push_str(&format!(
        "ames_interweave_merged_total {}\n",
        st.merged_total
    ));
    if let Some(p) = &st.last_pass {
        out.push_str("# HELP ames_interweave_candidates Records that may join a combined board (last pass).\n# TYPE ames_interweave_candidates gauge\n");
        out.push_str(&format!("ames_interweave_candidates {}\n", p.candidates));
        out.push_str("# HELP ames_interweave_groups Compatible groups found (last pass).\n# TYPE ames_interweave_groups gauge\n");
        out.push_str(&format!("ames_interweave_groups {}\n", p.groups.len()));
    }
}

#[cfg(test)]
mod tests;
