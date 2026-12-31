// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Circuit provenance log: every circuit configured on the FPAA that is
//! viable (the board accepted it), validated (its output was measured
//! within tolerance), functional (the AARNN layer it serves was healthy)
//! and more optimal (it beat the best already logged for its context, or
//! the undriven baseline) is written down so it can be rebuilt:
//!
//! - on the FPAA, from the exact configuration bytes and clock codes;
//! - on a dedicated PCB, from a continuous-time SPICE netlist with a
//!   component and connection (net) list.
//!
//! Each record also says what the circuit is, and which AARNN kernel
//! portion it implements, with the evidence that made it worth keeping.
//!
//! The AN231E04 oscillator is a switched-capacitor two-integrator loop:
//! `f = f_CAB/(2 pi) * sqrt(C3*C6 / ((C0+C1)*(C4+C5)))` (decoded on the
//! Pi.Ka, crates/aarnn-an231). A switched capacitor C clocked at f_CAB
//! behaves as a resistor `R = 1/(f_CAB*C)`, so the continuous equivalent
//! keeps every capacitor ratio and the CAB clock and therefore the
//! frequency, while the absolute values are chosen for practical parts.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::board::CabConfig;
use crate::evolution::Fitness;

pub const SCHEMA: u32 = 1;

/// The Pi.Ka's analogue clock.
pub const PIKA_ACLK_HZ: f64 = 16_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Substrate {
    /// Configured on a physical FPAA and measured there.
    FpaaHardware,
    /// From the simulated board: a model, never evidence about hardware.
    FpaaSimulated,
}

/// Bytes written to the chip, with what they mean.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockBytes {
    pub bank: u8,
    pub byte: u8,
    pub data: Vec<u8>,
    pub meaning: String,
}

/// Everything needed to put the circuit back on the FPAA.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FpaaReproduction {
    pub device: String,
    pub chip: usize,
    pub cab: u8,
    /// Fingerprint of the primary design these bytes update (the
    /// oscillator lives in that design's CAB; routing comes from it).
    pub primary: Option<String>,
    pub caps: [u8; 8],
    pub sys_code: Option<u8>,
    pub clock0_code: Option<u8>,
    pub aclk_hz: f64,
    pub f_cab_hz: Option<f64>,
    pub blocks: Vec<BlockBytes>,
    /// The board the circuit was configured on (a pool spans boards on
    /// several hosts; `chip` is that board's own chip index). Absent in
    /// records from before distributed FPAA access.
    #[serde(default)]
    pub board_id: Option<String>,
    /// The host the board is attached to.
    #[serde(default)]
    pub host: Option<String>,
}

/// Requested, predicted and measured behaviour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Behaviour {
    pub requested_hz: f64,
    /// The oscillator formula applied to the codes and the CAB clock.
    pub predicted_hz: Option<f64>,
    pub measured_hz: f64,
    pub uncertainty_hz: f64,
    pub error_vs_requested_pct: f64,
    pub tolerance_pct: f64,
}

/// The part of AARNN this circuit implements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AarnnPortion {
    pub layer: u32,
    pub kernel: String,
    /// What the circuit does for the network, in words.
    pub portion: String,
    /// The runner state and field kinds the circuit's output drives.
    pub runner_interface: String,
    pub demand: String,
    pub context: String,
    /// Drive amplitude in the runner's membrane units per ms.
    pub amplitude: f64,
    pub phase_rad: f64,
    /// log2(drive frequency / demanded base frequency).
    pub log2_ratio: f64,
}

/// Why this circuit was worth keeping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// `accepted_mutant` (evolution judged it better than its parent beyond
    /// noise) or `validated_parent` (a re-measured incumbent).
    pub event: String,
    pub tick: u64,
    pub fitness: Fitness,
    /// Reward (primary minus one when unhealthy) the circuit achieved.
    pub reward: f64,
    /// Best reward logged before in this context, or the undriven
    /// baseline's when nothing was logged yet.
    pub previous_best: Option<f64>,
    pub baseline_reward: Option<f64>,
    pub margin: f64,
}

/// One part on the reconstruction board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Component {
    pub reference: String,
    pub kind: String,
    pub value: String,
    pub value_si: Option<f64>,
    /// (pin, net)
    pub pins: Vec<(String, String)>,
    pub part: String,
}

/// The continuous-time equivalent for a PCB, as SPICE and as connections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpiceCircuit {
    pub title: String,
    pub netlist: String,
    pub components: Vec<Component>,
    /// net -> component pins on it
    pub nets: BTreeMap<String, Vec<String>>,
    /// Frequency of the ideal equivalent (exact ratios, before rounding).
    pub ideal_hz: f64,
    /// Frequency with the standard (E96/E12) values chosen.
    pub predicted_hz: f64,
    pub notes: Vec<String>,
}

/// Result of simulating the netlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpiceCheck {
    pub simulator: String,
    pub simulated_hz: Option<f64>,
    pub error_vs_measured_pct: Option<f64>,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitRecord {
    pub schema: u32,
    pub id: String,
    pub substrate: Substrate,
    pub board: String,
    pub logged_unix_s: f64,
    pub title: String,
    pub description: String,
    pub fpaa: FpaaReproduction,
    pub behaviour: Behaviour,
    pub aarnn: AarnnPortion,
    pub evidence: Evidence,
    pub spice: Option<SpiceCircuit>,
    pub spice_check: Option<SpiceCheck>,
    /// Who logged the record, and the configuration id the orchestrator
    /// gave it (its decision log names that id). Absent in records from
    /// before records were pushed to the hub; never serialised when absent,
    /// so their content hashes do not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<RecordOrigin>,
    /// For a board that AMES combined from several logged circuits (an
    /// interwoven merge): the members, how the physics of the stimulus
    /// selects each one, the verification report and the benefit. The AMES
    /// hub defines and validates the shape (`aarnn-ames-web`
    /// `discovery::interweave::Section`). Absent on every circuit configured
    /// on an FPAA; never serialised when absent, so their content hashes do
    /// not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interwoven: Option<serde_json::Value>,
}

/// Where a record was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordOrigin {
    /// The AARNN node (`AARNN_FPAA_NODE_ID`, else the distributed runtime's
    /// node id); `None` for a record logged before nodes named themselves.
    #[serde(default)]
    pub node_id: Option<String>,
    /// The host whose circuit directory held the record.
    #[serde(default)]
    pub host: Option<String>,
    /// The orchestrator's own id for the configuration (board, chip, CAB,
    /// codes, clocks): the same configuration logged twice, or on two
    /// nodes, has the same local id and different global ids.
    pub local_id: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// SHA-256 of the record's content without its identity (`id` and
/// `origin`): two copies of one logged event hash the same whatever ids
/// they were given, so the hub can store an event once even when it
/// arrives under a legacy id and again under its global id.
pub fn body_hash(record: &CircuitRecord) -> String {
    let mut r = record.clone();
    r.id = String::new();
    r.origin = None;
    sha256_hex(&serde_json::to_vec(&r).unwrap_or_default())
}

/// Longest node or host prefix kept in a global id.
const ID_PREFIX_MAX: usize = 32;
/// Hex digits of the body hash in a global id (48 bits).
const ID_HASH_HEX: usize = 12;
/// Longest id the hub accepts.
pub const ID_MAX: usize = 128;

/// A globally unique record id: `<node or host>-<local id>-<body hash>`.
///
/// The node (or, for a legacy record without one, the host) keeps two
/// nodes that log the same configuration apart; the body hash (which
/// includes the logging time and the evidence) keeps two events of one
/// configuration on one node apart; and the same event always gets the
/// same id, so sending it twice is idempotent. At most [`ID_MAX`]
/// characters of `[A-Za-z0-9._-]`.
pub fn global_id(prefix: &str, local_id: &str, body_hash: &str) -> String {
    let mut prefix = id_safe(prefix);
    prefix.truncate(ID_PREFIX_MAX);
    let prefix = prefix.trim_start_matches('.');
    let prefix = if prefix.is_empty() { "node" } else { prefix };
    let hash: String = body_hash.chars().take(ID_HASH_HEX).collect();
    let room = ID_MAX - prefix.len() - hash.len() - 2;
    let local: String = local_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(room)
        .collect();
    format!("{prefix}-{local}-{hash}")
}

/// Gives `record` its global id and origin, once: a record that already
/// has an origin is left as it is. The node names the record when it is
/// known, else the host.
pub fn assign_global_id(record: &mut CircuitRecord, node_id: Option<&str>, host: Option<&str>) {
    if record.origin.is_some() {
        return;
    }
    let node_id = node_id.map(str::trim).filter(|n| !n.is_empty());
    let host = host.map(str::trim).filter(|h| !h.is_empty());
    let Some(prefix) = node_id.or(host) else {
        return;
    };
    let local_id = record.id.clone();
    let hash = body_hash(record);
    record.id = global_id(prefix, &local_id, &hash);
    record.origin = Some(RecordOrigin {
        node_id: node_id.map(str::to_string),
        host: host.map(str::to_string),
        local_id,
    });
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// `raw` reduced to the characters a record id may hold
/// (`[A-Za-z0-9._-]`), at most 48 of them.
pub fn id_safe(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

/// Stable identity of a configuration (chip, CAB, codes, clocks).
pub fn config_id(chip: usize, cab: u8, cfg: &CabConfig) -> String {
    let mut bytes = vec![chip as u8, cab];
    bytes.extend_from_slice(&cfg.caps);
    bytes.push(cfg.sys_code.unwrap_or(0xFF));
    bytes.push(cfg.clock0_code.unwrap_or(0xFF));
    format!("osc-c{chip}-cab{cab}-{:016x}", fnv1a64(&bytes))
}

/// The oscillator formula on the codes.
pub fn predicted_hz(caps: &[u8; 8], f_cab_hz: f64) -> Option<f64> {
    let c = caps.map(f64::from);
    let (i1, i2) = (c[0] + c[1], c[4] + c[5]);
    if i1 <= 0.0 || i2 <= 0.0 || c[3] <= 0.0 || c[6] <= 0.0 || f_cab_hz.is_nan() || f_cab_hz <= 0.0
    {
        return None;
    }
    Some(f_cab_hz / std::f64::consts::TAU * (c[3] * c[6] / (i1 * i2)).sqrt())
}

/// The CAB's bank A (oscillator block), as `aarnn_an231::cam::cab_bank_a`.
pub fn cab_bank_a(cab: u8) -> Option<u8> {
    aarnn_an231::cam::cab_bank_a(cab).ok()
}

/// What the configuration bytes are, for the FPAA reproduction section.
pub fn reproduction(
    chip: usize,
    cab: u8,
    cfg: &CabConfig,
    primary: Option<String>,
) -> FpaaReproduction {
    let mut blocks = Vec::new();
    if let Some(bank) = cab_bank_a(cab) {
        blocks.push(BlockBytes {
            bank,
            byte: 0,
            data: cfg.caps.to_vec(),
            meaning: "oscillator capacitor codes: 0+1 integrator A, 2 amplitude (damping) A, \
                      3 coupling into B, 4+5 integrator B, 6 coupling into A, 7 amplitude \
                      (regeneration) B"
                .into(),
        });
    }
    if let Some(c0) = cfg.clock0_code {
        blocks.push(BlockBytes {
            bank: aarnn_an231::cam::CLOCK0_BANK,
            byte: aarnn_an231::cam::CLOCK0_BYTE,
            data: vec![c0],
            meaning: "Clock0 divisor: f_CAB = ACLK / (sys divisor * 2 * code)".into(),
        });
    }
    if let Some(sys) = cfg.sys_code {
        blocks.push(BlockBytes {
            bank: aarnn_an231::cam::CLOCK0_BANK,
            byte: aarnn_an231::cam::SYS_PRESCALER_BYTE,
            data: vec![sys],
            meaning: "system clock prescaler (divisor 2*code, 0 = 1)".into(),
        });
    }
    FpaaReproduction {
        device: "Anadigm AN231E04 dpASP on an Okika Pi.Ka (ACLK 16 MHz)".into(),
        chip,
        cab,
        primary,
        caps: cfg.caps,
        sys_code: cfg.sys_code,
        clock0_code: cfg.clock0_code,
        aclk_hz: PIKA_ACLK_HZ,
        f_cab_hz: cfg.f_cab_hz,
        blocks,
        board_id: None,
        host: None,
    }
}

// ---------------------------------------------------------------------------
// Standard values
// ---------------------------------------------------------------------------

/// The E96 (1 %) resistor series, one decade.
pub const E96: [f64; 96] = [
    1.00, 1.02, 1.05, 1.07, 1.10, 1.13, 1.15, 1.18, 1.21, 1.24, 1.27, 1.30, 1.33, 1.37, 1.40, 1.43,
    1.47, 1.50, 1.54, 1.58, 1.62, 1.65, 1.69, 1.74, 1.78, 1.82, 1.87, 1.91, 1.96, 2.00, 2.05, 2.10,
    2.15, 2.21, 2.26, 2.32, 2.37, 2.43, 2.49, 2.55, 2.61, 2.67, 2.74, 2.80, 2.87, 2.94, 3.01, 3.09,
    3.16, 3.24, 3.32, 3.40, 3.48, 3.57, 3.65, 3.74, 3.83, 3.92, 4.02, 4.12, 4.22, 4.32, 4.42, 4.53,
    4.64, 4.75, 4.87, 4.99, 5.11, 5.23, 5.36, 5.49, 5.62, 5.76, 5.90, 6.04, 6.19, 6.34, 6.49, 6.65,
    6.81, 6.98, 7.15, 7.32, 7.50, 7.68, 7.87, 8.06, 8.25, 8.45, 8.66, 8.87, 9.09, 9.31, 9.53, 9.76,
];
const E12: [f64; 12] = [1.0, 1.2, 1.5, 1.8, 2.2, 2.7, 3.3, 3.9, 4.7, 5.6, 6.8, 8.2];

/// Nearest value of a standard series (log distance).
pub fn snap(value: f64, series: &[f64]) -> f64 {
    if !(value > 0.0 && value.is_finite()) {
        return value;
    }
    let decade = 10f64.powf(value.log10().floor());
    let mut best = value;
    let mut best_d = f64::INFINITY;
    for scale in [decade / 10.0, decade, decade * 10.0] {
        for m in series {
            let v = m * scale;
            let d = (v / value).ln().abs();
            if d < best_d {
                best_d = d;
                best = v;
            }
        }
    }
    best
}

/// A value with an engineering prefix (`36.5kOhm`, `150nF`).
pub fn eng(value: f64, unit: &str) -> String {
    let prefixes = [
        (1e-12, "p"),
        (1e-9, "n"),
        (1e-6, "u"),
        (1e-3, "m"),
        (1.0, ""),
        (1e3, "k"),
        (1e6, "M"),
    ];
    let mut chosen = (1.0, "");
    for (scale, p) in prefixes {
        if value.abs() >= scale * 0.999 {
            chosen = (scale, p);
        }
    }
    let v = value / chosen.0;
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}{}{unit}", chosen.1)
}

/// Pick an integrating capacitor (E12, 1 nF..1 uF) and the resistor (E96)
/// giving time constant `tau`, with the resistor nearest 47 kOhm.
fn rc_for(tau: f64) -> (f64, f64) {
    let mut best = (1e-9, tau / 1e-9);
    let mut best_d = f64::INFINITY;
    for exp in -9..=-7 {
        for m in E12 {
            let c = m * 10f64.powi(exp);
            let r = snap(tau / c, &E96);
            if !(1e3..=2e6).contains(&r) {
                continue;
            }
            let d = (r / 47e3).ln().abs();
            if d < best_d {
                best_d = d;
                best = (c, r);
            }
        }
    }
    if best_d.is_infinite() {
        // Very fast or very slow: keep 1 nF / 1 uF and let R go where it must.
        let c = if tau / 1e-9 < 1e3 { 1e-9 } else { 1e-6 };
        best = (c, snap(tau / c, &E96));
    }
    best
}

/// Standard parts for both integrators, chosen together so the product
/// `R3 Ci1 R6 Ci2` (which sets the frequency) matches `tau1 tau2` as
/// closely as E96/E12 allow, with each time constant within 5 % of its own
/// and resistors near 47 kOhm where possible.
fn loop_values(tau1: f64, tau2: f64) -> (f64, f64, f64, f64) {
    let caps: Vec<f64> = (-9..=-6)
        .flat_map(|exp| E12.iter().map(move |m| m * 10f64.powi(exp)))
        .filter(|c| (1e-9..=1e-6 + 1e-12).contains(c))
        .collect();
    let target = tau1 * tau2;
    let mut best: Option<(f64, (f64, f64, f64, f64))> = None;
    for &c1 in &caps {
        let r3 = snap(tau1 / c1, &E96);
        if !(1e3..=2e6).contains(&r3) || ((r3 * c1) / tau1).ln().abs() > 0.05 {
            continue;
        }
        for &c2 in &caps {
            let r6 = snap(target / (r3 * c1 * c2), &E96);
            if !(1e3..=2e6).contains(&r6) || ((r6 * c2) / tau2).ln().abs() > 0.05 {
                continue;
            }
            let freq_err = ((r3 * c1 * r6 * c2) / target).ln().abs();
            let r_pref = (r3 / 47e3).ln().abs() + (r6 / 47e3).ln().abs();
            let score = freq_err + 1e-3 * r_pref;
            if best.is_none_or(|(b, _)| score < b) {
                best = Some((score, (c1, r3, c2, r6)));
            }
        }
    }
    best.map(|(_, v)| v).unwrap_or_else(|| {
        let (c1, r3) = rc_for(tau1);
        let (c2, r6) = rc_for(tau2);
        (c1, r3, c2, r6)
    })
}

/// The continuous-time equivalent of the CAB oscillator, for a PCB.
///
/// Loop: integrator A (U1A, `Ci1` = integrator A, input `R3` from the
/// inverter output) -> integrator B (U1B, `Ci2`, input `R6` from A) ->
/// unity inverter (U1C) -> back to A. Then `v1'' = -w^2 v1` with
/// `w^2 = 1/(R3 Ci1 R6 Ci2)`, which is the chip's
/// `(2 pi f)^2 = f_CAB^2 C3 C6 / ((C0+C1)(C4+C5))` when
/// `R3 Ci1 = (C0+C1)/(f_CAB C3)` and `R6 Ci2 = (C4+C5)/(f_CAB C6)`.
/// A small regeneration resistor into B starts the oscillation and a
/// diode limiter across B's capacitor sets the amplitude (about 0.7 V).
pub fn oscillator_circuit(cfg: &CabConfig, f_cab_hz: f64, title: &str) -> Option<SpiceCircuit> {
    let c = cfg.caps.map(f64::from);
    let (i1, i2) = (c[0] + c[1], c[4] + c[5]);
    if i1 <= 0.0 || i2 <= 0.0 || c[3] <= 0.0 || c[6] <= 0.0 || f_cab_hz.is_nan() || f_cab_hz <= 0.0
    {
        return None;
    }
    let tau1 = i1 / (f_cab_hz * c[3]);
    let tau2 = i2 / (f_cab_hz * c[6]);
    let ideal_hz = 1.0 / (std::f64::consts::TAU * (tau1 * tau2).sqrt());
    let (ci1, r3, ci2, r6) = loop_values(tau1, tau2);
    let w = 1.0 / (r3 * ci1 * r6 * ci2).sqrt();
    let predicted_hz = w / std::f64::consts::TAU;
    // Negative damping 0.05 w through Rg into B; limiter branch 10x stronger.
    let rg = snap(1.0 / (0.05 * w * ci2), &E96);
    let rlim = snap(rg / 10.0, &E96);
    let rinv = 10e3;

    let comp =
        |reference: &str, kind: &str, value: f64, unit: &str, pins: &[(&str, &str)], part: &str| {
            Component {
                reference: reference.into(),
                kind: kind.into(),
                value: eng(value, unit),
                value_si: Some(value),
                pins: pins
                    .iter()
                    .map(|(p, n)| (p.to_string(), n.to_string()))
                    .collect(),
                part: part.into(),
            }
        };
    let mut components = vec![
        comp(
            "R3",
            "resistor",
            r3,
            "Ohm",
            &[("1", "V3"), ("2", "A_N")],
            "E96 1 % metal film",
        ),
        comp(
            "CI1",
            "capacitor",
            ci1,
            "F",
            &[("1", "A_N"), ("2", "V1")],
            "C0G/NP0 1-2 %",
        ),
        comp(
            "R6",
            "resistor",
            r6,
            "Ohm",
            &[("1", "V1"), ("2", "B_N")],
            "E96 1 % metal film",
        ),
        comp(
            "CI2",
            "capacitor",
            ci2,
            "F",
            &[("1", "B_N"), ("2", "V2")],
            "C0G/NP0 1-2 %",
        ),
        comp(
            "RIN",
            "resistor",
            rinv,
            "Ohm",
            &[("1", "V2"), ("2", "C_N")],
            "E96 1 % metal film",
        ),
        comp(
            "RF",
            "resistor",
            rinv,
            "Ohm",
            &[("1", "C_N"), ("2", "V3")],
            "E96 1 % metal film",
        ),
        comp(
            "RG",
            "resistor",
            rg,
            "Ohm",
            &[("1", "V3"), ("2", "B_N")],
            "E96 1 % (start-up regeneration)",
        ),
        comp(
            "RLIM",
            "resistor",
            rlim,
            "Ohm",
            &[("1", "V2"), ("2", "LIM")],
            "E96 1 % (amplitude limiter)",
        ),
    ];
    components.push(Component {
        reference: "D1".into(),
        kind: "diode".into(),
        value: "1N4148".into(),
        value_si: None,
        pins: vec![("A".into(), "LIM".into()), ("K".into(), "B_N".into())],
        part: "1N4148 small-signal".into(),
    });
    components.push(Component {
        reference: "D2".into(),
        kind: "diode".into(),
        value: "1N4148".into(),
        value_si: None,
        pins: vec![("A".into(), "B_N".into()), ("K".into(), "LIM".into())],
        part: "1N4148 small-signal".into(),
    });
    for (reference, inn, out) in [
        ("U1A", "A_N", "V1"),
        ("U1B", "B_N", "V2"),
        ("U1C", "C_N", "V3"),
    ] {
        components.push(Component {
            reference: reference.into(),
            kind: "op-amp section".into(),
            value: "unity-gain stable op-amp".into(),
            value_si: None,
            pins: vec![
                ("IN-".into(), inn.into()),
                ("IN+".into(), "0".into()),
                ("OUT".into(), out.into()),
                ("V+".into(), "VCC".into()),
                ("V-".into(), "VEE".into()),
            ],
            part: "one quad op-amp (e.g. OPA4171 or TL074), +/-5 V".into(),
        });
    }
    for (reference, net) in [("C_VCC", "VCC"), ("C_VEE", "VEE")] {
        components.push(Component {
            reference: reference.into(),
            kind: "capacitor".into(),
            value: "100nF".into(),
            value_si: Some(100e-9),
            pins: vec![("1".into(), net.into()), ("2".into(), "0".into())],
            part: "X7R decoupling at U1".into(),
        });
    }
    let mut nets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for comp in &components {
        for (pin, net) in &comp.pins {
            nets.entry(net.clone())
                .or_default()
                .push(format!("{}.{}", comp.reference, pin));
        }
    }

    let period = 1.0 / predicted_hz;
    let netlist = format!(
        "* {title}\n\
         * Continuous-time equivalent of an AN231E04 switched-capacitor oscillator.\n\
         * CAB codes {caps:?}, f_CAB = {f_cab_hz:.6} Hz; ideal {ideal_hz:.6} Hz, with these values {predicted_hz:.6} Hz.\n\
         * Outputs: V2 (sine), V1 (cosine, quadrature). Op-amps are ideal (gain 1e6) here;\n\
         * on the board use U1A..U1C of one quad op-amp at +/-5 V with 100 nF decoupling.\n\
         R3 V3 A_N {r3:.6e}\n\
         CI1 A_N V1 {ci1:.6e}\n\
         EU1A V1 0 0 A_N 1e6\n\
         R6 V1 B_N {r6:.6e}\n\
         CI2 B_N V2 {ci2:.6e}\n\
         EU1B V2 0 0 B_N 1e6\n\
         RIN V2 C_N {rinv:.6e}\n\
         RF C_N V3 {rinv:.6e}\n\
         EU1C V3 0 0 C_N 1e6\n\
         RG V3 B_N {rg:.6e}\n\
         RLIM V2 LIM {rlim:.6e}\n\
         D1 LIM B_N D1N4148\n\
         D2 B_N LIM D1N4148\n\
         .model D1N4148 D(IS=2.52n RS=0.568 N=1.752 CJO=4p M=0.4 TT=20n BV=100)\n\
         .ic v(V2)=0.2 v(V1)=0\n\
         .tran {tstep:.6e} {tstop:.6e} uic\n\
         .measure tran t_a when v(V1)=0 rise=20\n\
         .measure tran t_b when v(V1)=0 rise=30\n\
         .end\n",
        caps = cfg.caps,
        tstep = period / 400.0,
        tstop = period * 34.0,
    );
    let notes = vec![
        format!(
            "Switched capacitor C at f_CAB = {f_cab_hz:.3} Hz is equivalent to R = 1/(f_CAB*C); \
             integrator time constants tau_A = (C0+C1)/(f_CAB*C3) = {tau1:.6e} s and \
             tau_B = (C4+C5)/(f_CAB*C6) = {tau2:.6e} s are kept, so the frequency is the chip's."
        ),
        "Amplitude: on the chip, codes 2 (damping) and 7 (regeneration) with the CAB's op-amp \
         and switching set it; the PCB circuit uses a regeneration resistor RG (negative damping \
         0.05 w) and a 1N4148 limiter (about 0.7 V peak). Waveform amplitude and distortion are \
         therefore not the chip's; frequency and quadrature are."
            .into(),
        format!(
            "Standard values move the frequency by {:+.3} % from the ideal equivalent; trim R3 or \
             R6 for exact frequency.",
            100.0 * (predicted_hz / ideal_hz - 1.0)
        ),
    ];
    Some(SpiceCircuit {
        title: title.into(),
        netlist,
        components,
        nets,
        ideal_hz,
        predicted_hz,
        notes,
    })
}

/// The continuous-time equivalent of an AN231E04 FilterBilinear low-pass
/// section (aarnn_an231::routing::BilinearFilter, measured on the Pi.Ka on
/// 5 Dec 2026: docs/an231/routing.md), for a PCB: an inverting active low
/// pass, input resistor RIN, feedback RF parallel CF.
///
/// On the chip the input capacitor Cin, the integrating capacitor Cint and
/// the damping capacitor Cout give DC gain Cin/Cout and a corner
/// `f_clk/pi * atan(Cout/(2 Cint + Cout))`; a switched capacitor C behaves
/// as R = 1/(f_clk C). The PCB keeps the gain (RF/RIN = Cin/Cout) and the
/// chip's corner (RF CF = 1/(2 pi f_corner)), with standard values.
pub fn lowpass_circuit(
    filter: &aarnn_an231::routing::BilinearFilter,
    f_clk_hz: f64,
    title: &str,
) -> Option<SpiceCircuit> {
    if filter.cin == 0
        || filter.cint == 0
        || filter.cout == 0
        || f_clk_hz.is_nan()
        || f_clk_hz <= 0.0
    {
        return None;
    }
    let ideal_hz = filter.corner_hz(f_clk_hz);
    let gain = filter.gain();
    let (cf, rf) = rc_for(1.0 / (std::f64::consts::TAU * ideal_hz));
    let rin = snap(rf / gain, &E96);
    let predicted_hz = 1.0 / (std::f64::consts::TAU * rf * cf);
    let comp =
        |reference: &str, kind: &str, value: f64, unit: &str, pins: [(&str, &str); 2]| Component {
            reference: reference.into(),
            kind: kind.into(),
            value: eng(value, unit),
            value_si: Some(value),
            pins: pins
                .iter()
                .map(|(p, n)| (p.to_string(), n.to_string()))
                .collect(),
            part: if kind == "resistor" {
                "E96 1 % metal film".into()
            } else {
                "C0G/NP0 1-2 %".into()
            },
        };
    let mut components = vec![
        comp("RIN", "resistor", rin, "Ohm", [("1", "IN"), ("2", "N")]),
        comp("RF", "resistor", rf, "Ohm", [("1", "N"), ("2", "OUT")]),
        comp("CF", "capacitor", cf, "F", [("1", "N"), ("2", "OUT")]),
    ];
    components.push(Component {
        reference: "U1".into(),
        kind: "op-amp".into(),
        value: "unity-gain stable op-amp".into(),
        value_si: None,
        pins: vec![
            ("IN-".into(), "N".into()),
            ("IN+".into(), "0".into()),
            ("OUT".into(), "OUT".into()),
            ("V+".into(), "VCC".into()),
            ("V-".into(), "VEE".into()),
        ],
        part: "e.g. OPA171 or TL071, +/-5 V, 100 nF decoupling".into(),
    });
    let mut nets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in &components {
        for (pin, net) in &c.pins {
            nets.entry(net.clone())
                .or_default()
                .push(format!("{}.{}", c.reference, pin));
        }
    }
    let gain_db = 20.0 * gain.log10();
    let netlist = format!(
        "* {title}\n\
         * Continuous-time equivalent of an AN231E04 FilterBilinear low pass.\n\
         * Codes Cin {cin}, Cint {cint}, Cout {cout}; f_clk = {f_clk_hz:.6} Hz; gain {gain:.6} \
         (inverting); chip corner {ideal_hz:.6} Hz, with these values {predicted_hz:.6} Hz.\n\
         VIN IN 0 AC 1\n\
         RIN IN N {rin:.6e}\n\
         RF N OUT {rf:.6e}\n\
         CF N OUT {cf:.6e}\n\
         EU1 OUT 0 0 N 1e6\n\
         .save v(OUT)\n\
         .ac dec 200 {f_lo:.6e} {f_hi:.6e}\n\
         .measure ac f3db when vdb(OUT)={db3:.6} fall=1\n\
         .end\n",
        cin = filter.cin,
        cint = filter.cint,
        cout = filter.cout,
        f_lo = ideal_hz / 100.0,
        f_hi = ideal_hz * 100.0,
        db3 = gain_db - 3.0103,
    );
    let notes = vec![
        format!(
            "Switched capacitors at f_clk = {f_clk_hz:.3} Hz: input R = 1/(f_clk Cin), damping \
             R = 1/(f_clk Cout), integrating Cint; the prototype time constant is \
             (2 Cint + Cout)/(2 Cout f_clk) = {:.6e} s.",
            filter.tau_s(f_clk_hz)
        ),
        "The chip is a sampled-data filter (bilinear transform): its magnitude falls to zero at \
         f_clk/2 and its phase differs from the RC circuit's above about f_clk/20. The PCB keeps \
         the DC gain and the -3 dB corner."
            .into(),
        format!(
            "Standard values move the corner by {:+.3} % from the chip's.",
            100.0 * (predicted_hz / ideal_hz - 1.0)
        ),
    ];
    Some(SpiceCircuit {
        title: title.into(),
        netlist,
        components,
        nets,
        ideal_hz,
        predicted_hz,
        notes,
    })
}

/// Run `ngspice -b` on the netlist (when available) and compare its
/// frequency with the hardware measurement. Never panics; a missing or
/// failing simulator is reported, not fatal.
pub fn ngspice_check(
    spice: &SpiceCircuit,
    measured_hz: f64,
    binary: &str,
    work_dir: &Path,
    timeout: Duration,
) -> SpiceCheck {
    let fail = |detail: String| SpiceCheck {
        simulator: binary.into(),
        simulated_hz: None,
        error_vs_measured_pct: None,
        ok: false,
        detail,
    };
    if let Err(e) = std::fs::create_dir_all(work_dir) {
        return fail(format!("work dir: {e}"));
    }
    let path = work_dir.join(format!("check-{}.cir", std::process::id()));
    if let Err(e) = std::fs::write(&path, &spice.netlist) {
        return fail(format!("write netlist: {e}"));
    }
    let child = Command::new(binary)
        .arg("-b")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return fail(format!("cannot run {binary}: {e}"));
        }
    };
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(_) => break None,
        }
    };
    let output = child.wait_with_output().ok();
    let _ = std::fs::remove_file(&path);
    let Some(_status) = status else {
        return fail(format!("{binary} did not finish within {timeout:?}"));
    };
    let text = output
        .map(|o| {
            let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            t
        })
        .unwrap_or_default();
    let value = |name: &str| -> Option<f64> {
        text.lines().find_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix(name)?.trim_start();
            let rest = rest.strip_prefix('=')?.trim();
            rest.split_whitespace().next()?.parse::<f64>().ok()
        })
    };
    match (value("t_a"), value("t_b")) {
        (Some(a), Some(b)) if b > a => {
            let hz = 10.0 / (b - a);
            let err = 100.0 * (hz / measured_hz - 1.0);
            SpiceCheck {
                simulator: binary.into(),
                simulated_hz: Some(hz),
                error_vs_measured_pct: Some(err),
                // Standard values and the limiter shift it slightly; the
                // equivalence itself is exact.
                ok: err.abs() <= 3.0,
                detail: format!("t_a {a:.6e} s, t_b {b:.6e} s over 10 periods"),
            }
        }
        _ => fail(format!(
            "no oscillation measured (t_a/t_b missing): {}",
            text.lines().rev().take(6).collect::<Vec<_>>().join(" | ")
        )),
    }
}

/// Writes records as `<dir>/<id>.json` and `<dir>/<id>.cir`, and appends
/// one line per record to `<dir>/index.jsonl`.
pub struct CircuitLog {
    dir: PathBuf,
}

impl CircuitLog {
    pub fn new(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The record's files; an existing record with the same id is kept and
    /// a suffix added, so nothing is overwritten.
    pub fn write(&self, record: &CircuitRecord) -> std::io::Result<PathBuf> {
        let mut stem = record.id.clone();
        let mut n = 1;
        while self.dir.join(format!("{stem}.json")).exists() {
            n += 1;
            stem = format!("{}-{n}", record.id);
        }
        let json_path = self.dir.join(format!("{stem}.json"));
        let tmp = self.dir.join(format!(".{stem}.json.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(record)?)?;
        std::fs::rename(&tmp, &json_path)?;
        if let Some(spice) = &record.spice {
            std::fs::write(self.dir.join(format!("{stem}.cir")), &spice.netlist)?;
        }
        let mut index = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("index.jsonl"))?;
        let line = serde_json::json!({
            "id": record.id,
            "node_id": record.origin.as_ref().and_then(|o| o.node_id.clone()),
            "file": format!("{stem}.json"),
            "substrate": record.substrate,
            "logged_unix_s": record.logged_unix_s,
            "chip": record.fpaa.chip,
            "cab": record.fpaa.cab,
            "measured_hz": record.behaviour.measured_hz,
            "layer": record.aarnn.layer,
            "demand": record.aarnn.demand,
            "reward": record.evidence.reward,
            "title": record.title,
        });
        writeln!(index, "{line}")?;
        Ok(json_path)
    }
}

/// Where hardware circuit records go unless told otherwise:
/// `AARNN_FPAA_CIRCUIT_DIR`, else `$XDG_STATE_HOME/aarnn/fpaa-circuits`,
/// else `~/.local/state/aarnn/fpaa-circuits`.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AARNN_FPAA_CIRCUIT_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(state).join("aarnn").join("fpaa-circuits"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/aarnn/fpaa-circuits"))
}

/// The SPICE simulator for checks: `AARNN_FPAA_SPICE` (`off` disables),
/// else `ngspice` when it runs.
pub fn default_simulator() -> Option<String> {
    match std::env::var("AARNN_FPAA_SPICE") {
        Ok(v) if v.eq_ignore_ascii_case("off") || v.trim().is_empty() => return None,
        Ok(v) => return Some(v),
        Err(_) => {}
    }
    Command::new("ngspice")
        .arg("-v")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .filter(|s| s.success())
        .map(|_| "ngspice".to_string())
}

/// Words for what a rhythm circuit does for the layer, by demand.
pub fn portion_for(demand: &str, layer: u32) -> String {
    let role = match demand {
        "drive" => {
            "wake drive: a rhythmic input that brings a silent (grown or under-connected) \
                    layer into its healthy firing band, like a pacemaker or thalamic drive"
        }
        "entrain" => {
            "entrainment pacemaker near the layer's own dominant rhythm, reinforcing its \
                      resonant assembly and phase coherence"
        }
        "organise" => "organising rhythm that gives an active but incoherent layer a common phase",
        _ => "rhythmic drive",
    };
    format!(
        "Oscillatory field component of AARNN's wave dynamics for hidden layer {layer}: {role}. \
         It replaces the runner's computed sine for that layer with a physical analogue \
         oscillator whose measured frequency is what the network receives."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> CabConfig {
        // A low-frequency oscillator on a prescaled clock (f_CAB 2564 Hz,
        // about 16 Hz).
        CabConfig {
            caps: [128, 127, 1, 10, 128, 127, 10, 1],
            sys_code: Some(8),
            clock0_code: Some(195),
            f_cab_hz: Some(PIKA_ACLK_HZ / (16.0 * 2.0 * 195.0)),
        }
    }

    #[test]
    fn records_without_board_location_still_parse() {
        let mut v = serde_json::to_value(reproduction(2, 1, &cfg(), None)).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("board_id");
        obj.remove("host");
        let back: FpaaReproduction = serde_json::from_value(v).unwrap();
        assert_eq!(back.board_id, None);
        assert_eq!(back.host, None);
        assert_eq!(back.chip, 2);
    }

    #[test]
    fn lowpass_equivalent_keeps_gain_and_corner() {
        let f = aarnn_an231::routing::BilinearFilter {
            cin: 12,
            cint: 185,
            cout: 12,
        };
        let c = lowpass_circuit(&f, 4e6, "sonar FilterBilinear1").unwrap();
        assert!((c.ideal_hz / 40e3 - 1.0).abs() < 0.001);
        assert!((c.predicted_hz / c.ideal_hz - 1.0).abs() < 0.02);
        let v = |r: &str| {
            c.components
                .iter()
                .find(|x| x.reference == r)
                .and_then(|x| x.value_si)
                .unwrap()
        };
        assert!((v("RF") / v("RIN") - 1.0).abs() < 0.02, "gain Cin/Cout = 1");
        assert!(c.netlist.contains(".measure ac f3db"));
        assert_eq!(c.nets["N"].len(), 4);
        let bad = aarnn_an231::routing::BilinearFilter {
            cin: 1,
            cint: 0,
            cout: 1,
        };
        assert!(lowpass_circuit(&bad, 4e6, "x").is_none());
    }

    #[test]
    fn equivalent_keeps_the_chip_frequency() {
        let c = cfg();
        let f_cab = c.f_cab_hz.unwrap();
        let chip_hz = predicted_hz(&c.caps, f_cab).unwrap();
        let circuit = oscillator_circuit(&c, f_cab, "test").unwrap();
        assert!((circuit.ideal_hz / chip_hz - 1.0).abs() < 1e-12);
        // Standard values chosen together keep the frequency close.
        assert!(
            (circuit.predicted_hz / chip_hz - 1.0).abs() < 0.005,
            "{circuit:?}"
        );
        assert!(circuit.netlist.contains(".tran"));
        // Every op-amp output and input net is connected to something else.
        for net in ["V1", "V2", "V3", "A_N", "B_N", "C_N", "LIM"] {
            assert!(
                circuit.nets[net].len() >= 2,
                "{net}: {:?}",
                circuit.nets[net]
            );
        }
    }

    #[test]
    fn standard_values_snap_to_series() {
        assert_eq!(snap(47_300.0, &E96), 47_500.0);
        assert!((snap(2.3e-9, &E12) - 2.2e-9).abs() < 1e-15);
        let (c, r) = rc_for(4.7e-3);
        assert!((1e3..=2e6).contains(&r));
        assert!((r * c / 4.7e-3 - 1.0).abs() < 0.03);
    }

    #[test]
    fn ids_are_stable_and_distinguish_configurations() {
        let a = config_id(0, 1, &cfg());
        assert_eq!(a, config_id(0, 1, &cfg()));
        let mut other = cfg();
        other.caps[3] = 88;
        assert_ne!(a, config_id(0, 1, &other));
        assert_ne!(a, config_id(1, 1, &cfg()));
    }

    #[test]
    fn reproduction_lists_the_bytes_to_write() {
        let r = reproduction(2, 1, &cfg(), Some("fnv1a64:abc:445".into()));
        assert_eq!(r.blocks[0].data, cfg().caps.to_vec());
        assert!(
            r.blocks
                .iter()
                .any(|b| b.byte == aarnn_an231::cam::CLOCK0_BYTE && b.data == vec![195])
        );
        assert!(
            r.blocks
                .iter()
                .any(|b| b.byte == aarnn_an231::cam::SYS_PRESCALER_BYTE && b.data == vec![8])
        );
    }

    #[test]
    fn ngspice_confirms_the_netlist_oscillates_at_the_frequency() {
        let binary = std::env::var("NGSPICE").unwrap_or_else(|_| "ngspice".into());
        if Command::new(&binary).arg("-v").output().is_err() {
            eprintln!("ngspice not installed; skipping the simulation check");
            return;
        }
        let c = cfg();
        let f_cab = c.f_cab_hz.unwrap();
        let chip_hz = predicted_hz(&c.caps, f_cab).unwrap();
        let circuit = oscillator_circuit(&c, f_cab, "ngspice check").unwrap();
        let dir = std::env::temp_dir().join(format!("aarnn-circuit-{}", std::process::id()));
        let check = ngspice_check(&circuit, chip_hz, &binary, &dir, Duration::from_secs(120));
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!(
            "chip {chip_hz:.4} Hz, equivalent {:.4} Hz, ngspice {:?}",
            circuit.predicted_hz, check
        );
        assert!(check.ok, "{check:?}");
    }

    /// A logged record of the test configuration.
    pub(crate) fn sample_record() -> CircuitRecord {
        let c = cfg();
        let f_cab = c.f_cab_hz.unwrap();
        CircuitRecord {
            schema: SCHEMA,
            id: config_id(0, 1, &c),
            substrate: Substrate::FpaaSimulated,
            board: "test".into(),
            logged_unix_s: 0.0,
            title: "t".into(),
            description: "d".into(),
            fpaa: reproduction(0, 1, &c, None),
            behaviour: Behaviour {
                requested_hz: 8.0,
                predicted_hz: predicted_hz(&c.caps, f_cab),
                measured_hz: 8.0,
                uncertainty_hz: 0.01,
                error_vs_requested_pct: 0.0,
                tolerance_pct: 2.0,
            },
            aarnn: AarnnPortion {
                layer: 1,
                kernel: "fpaa_rhythm".into(),
                portion: portion_for("drive", 1),
                runner_interface: "x".into(),
                demand: "drive".into(),
                context: "c".into(),
                amplitude: 3.5,
                phase_rad: 0.0,
                log2_ratio: 0.0,
            },
            evidence: Evidence {
                event: "accepted_mutant".into(),
                tick: 1,
                fitness: Fitness {
                    health: crate::telemetry::Health::Healthy,
                    primary: 0.1,
                    cost: 0.0,
                },
                reward: 0.1,
                previous_best: Some(0.0),
                baseline_reward: Some(-1.0),
                margin: 0.02,
            },
            spice: oscillator_circuit(&c, f_cab, "t"),
            spice_check: None,
            origin: None,
            interwoven: None,
        }
    }

    #[test]
    fn log_writes_record_netlist_and_index_without_overwriting() {
        let dir = std::env::temp_dir().join(format!(
            "aarnn-circuit-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let log = CircuitLog::new(&dir).unwrap();
        let record = sample_record();
        let first = log.write(&record).unwrap();
        let second = log.write(&record).unwrap();
        assert_ne!(first, second);
        let back: CircuitRecord = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
        assert_eq!(back, record);
        assert!(dir.join(format!("{}.cir", record.id)).exists());
        let index = std::fs::read_to_string(dir.join("index.jsonl")).unwrap();
        assert_eq!(index.lines().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_ids_are_unique_per_node_and_event_and_stable_per_event() {
        let r = sample_record();
        let local = r.id.clone();
        let mut a = r.clone();
        assign_global_id(&mut a, Some("cpu_b_mpi0"), Some("cpu-b"));
        let mut b = r.clone();
        assign_global_id(&mut b, Some("cpu_e_mpi0"), Some("cpu-e"));
        assert_ne!(a.id, b.id, "two nodes, one configuration");
        let mut later = r.clone();
        later.logged_unix_s = 1.0;
        assign_global_id(&mut later, Some("cpu_b_mpi0"), Some("cpu-b"));
        assert_ne!(a.id, later.id, "one node, two events of one configuration");
        let mut again = r.clone();
        assign_global_id(&mut again, Some("cpu_b_mpi0"), Some("cpu-b"));
        assert_eq!(a.id, again.id, "the same event gets the same id");
        let origin = a.origin.clone().unwrap();
        assert_eq!(origin.local_id, local);
        assert_eq!(origin.node_id.as_deref(), Some("cpu_b_mpi0"));
        // Assigned once: a second call keeps the id.
        let id = a.id.clone();
        assign_global_id(&mut a, Some("other"), None);
        assert_eq!(a.id, id);
        // Legacy records are named by the host.
        let mut legacy = r.clone();
        assign_global_id(&mut legacy, None, Some("cpu-f"));
        assert!(legacy.id.starts_with("cpu-f-"), "{}", legacy.id);
        assert_eq!(legacy.origin.unwrap().node_id, None);
        // Nothing to name it by: unchanged.
        let mut anon = r.clone();
        assign_global_id(&mut anon, None, Some("  "));
        assert_eq!(anon.id, local);
        assert!(anon.origin.is_none());
    }

    #[test]
    fn global_ids_fit_the_hub_id_rule() {
        let long = "n".repeat(200);
        let id = global_id(&format!("..{long}/x y"), &long, &"f".repeat(64));
        assert!(id.len() <= ID_MAX, "{}", id.len());
        assert!(!id.starts_with('.'));
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "{id}"
        );
        assert!(id.ends_with("-ffffffffffff"));
        assert_eq!(global_id("", "osc", "abc"), "node-osc-abc");
    }

    #[test]
    fn body_hash_ignores_identity_only() {
        let r = sample_record();
        let mut g = r.clone();
        assign_global_id(&mut g, Some("cpu_b_mpi0"), None);
        assert_ne!(g.id, r.id);
        assert_eq!(body_hash(&g), body_hash(&r));
        let mut other = r.clone();
        other.evidence.reward += 0.5;
        assert_ne!(body_hash(&other), body_hash(&r));
        // A record without an origin serialises exactly as before.
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("origin").is_none());
        let back: CircuitRecord = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }
}
