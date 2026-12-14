// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Stimulus physics: what a circuit is (a free-running oscillator, or a
//! circuit driven at an input), which stimuli it responds to, and whether a
//! group of them can share one input with every member selected by the
//! physics of the stimulus alone.
//!
//! The circuits AMES logs today are free-running two-integrator quadrature
//! oscillators (`fpaa_rhythm`). They have no input, so nothing about a
//! stimulus can switch them on or off without changing what they are. What
//! a stimulus *can* do is capture one: a small current injected into the
//! summing node of one of the loop's integrators pulls that oscillator into
//! phase lock when, and only when, the stimulus frequency lies inside its
//! lock range (Adler's equation; the Arnold tongue). Every other member sees
//! only a small forced response at the stimulus frequency and keeps running
//! at its own frequency. With the shared input at 0 V every member runs
//! exactly as it was validated. This is resonant selection by the
//! member's own loop, a second-order resonator, through one resistor:
//! passive physics, no switch.
//!
//! For a loop `x' = -w y + u`, `y' = w x`, with the stimulus current
//! `Vs/R_inj` into the summing node of the integrator whose output `x` has
//! limit-cycle amplitude `A` and integrating capacitor `C`, the injected rate
//! is `u = Vs/(R_inj C)` and phase averaging gives the lock half-range
//! `dw/w = lambda = Vs / (2 A R_inj C w)`. Away from lock the stimulus at
//! `r = f_s/f` leaves a forced response of relative size
//! `2 lambda r / |1 - r^2|` on the injected integrator's output and
//! `2 lambda / |1 - r^2|` on the other (quadrature) output: the crosstalk.
//! Integration favours stimuli below the member's frequency, so a member
//! threatened from below is injected through a capacitor instead (the
//! injected current rises with frequency, which takes one factor of `r`
//! off: `2 lambda r^2 / |1 - r^2|` and `2 lambda r / |1 - r^2|`, and DC no
//! longer reaches it). Each member gets whichever coupling leaves less on
//! its worst output.

use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, E96, SpiceCircuit, eng, snap};
use serde::{Deserialize, Serialize};

/// E24 capacitor values (C0G, 2 %).
pub const E24: [f64; 24] = [
    1.0, 1.1, 1.2, 1.3, 1.5, 1.6, 1.8, 2.0, 2.2, 2.4, 2.7, 3.0, 3.3, 3.6, 3.9, 4.3, 4.7, 5.1, 5.6,
    6.2, 6.8, 7.5, 8.2, 9.1,
];

/// The one part between the shared input and a member's summing node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coupling {
    /// Injected current `Vs/R`: flat in frequency.
    Resistor,
    /// Injected current `jw C Vs`: rises with frequency, blocks DC.
    Capacitor,
}

/// Largest finite stand-in for an unbounded response (JSON has no infinity).
pub const UNBOUNDED: f64 = 1e12;

impl Coupling {
    pub fn name(self) -> &'static str {
        match self {
            Self::Resistor => "resistor",
            Self::Capacitor => "capacitor",
        }
    }

    /// Forced response away from lock on the member's worse output, per
    /// unit `2 lambda`, at `r = f_s/f`: the injected integrator's output
    /// carries `r/|1-r^2|`, the quadrature output `1/|1-r^2|` (resistor);
    /// a capacitor multiplies both by `r`.
    pub fn leak_gain(self, r: f64) -> f64 {
        let d = (1.0 - r * r).abs();
        if r.is_nan() || r <= 0.0 || d < 1e-12 {
            return UNBOUNDED;
        }
        let g = match self {
            Self::Resistor => r.max(1.0) / d,
            Self::Capacitor => (r * r).max(r) / d,
        };
        g.min(UNBOUNDED)
    }
}

/// One element line of a sanitised netlist, parsed for renaming.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub name: String,
    pub letter: char,
    pub nodes: Vec<String>,
    pub rest: Vec<String>,
}

/// A member netlist in the subset the merger rewrites: R, C, L, D, linear
/// E and G, independent V and I, `.model` and `.ic`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Netlist {
    pub elements: Vec<Element>,
    /// `(lower-case name, the whole line)`.
    pub models: Vec<(String, String)>,
    /// `(node, value)` from `.ic v(node)=value`.
    pub ic: Vec<(String, String)>,
}

fn node_count(letter: char) -> Option<usize> {
    match letter {
        'R' | 'C' | 'L' | 'D' | 'V' | 'I' => Some(2),
        'E' | 'G' => Some(4),
        _ => None,
    }
}

/// Parse a netlist for the merger (after [`crate::spice::sanitize`]).
pub fn parse_netlist(netlist: &str) -> Result<Netlist, String> {
    let lines = crate::spice::sanitize(netlist)?;
    let mut out = Netlist::default();
    for line in lines {
        let t = line.trim();
        if t.is_empty() || t.starts_with('*') {
            continue;
        }
        if t.starts_with('+') {
            return Err("continuation lines are not rewritten by the merger".into());
        }
        let tokens: Vec<&str> = t.split_whitespace().collect();
        if t.starts_with('.') {
            let cmd = tokens[0].to_ascii_lowercase();
            match cmd.as_str() {
                ".model" => {
                    let name = tokens
                        .get(1)
                        .ok_or(".model without a name")?
                        .to_ascii_lowercase();
                    out.models.push((name, t.to_string()));
                }
                ".ic" => {
                    for tok in &tokens[1..] {
                        let lower = tok.to_ascii_lowercase();
                        let (lhs, value) = lower
                            .split_once('=')
                            .ok_or_else(|| format!(".ic term '{tok}' is not v(node)=value"))?;
                        let node = lhs
                            .strip_prefix("v(")
                            .and_then(|r| r.strip_suffix(')'))
                            .ok_or_else(|| format!(".ic term '{tok}' is not v(node)=value"))?;
                        // Keep the node's original spelling.
                        let orig = &tok[2..2 + node.len()];
                        out.ic.push((orig.to_string(), value.to_string()));
                    }
                }
                other => return Err(format!("'{other}' is not rewritten by the merger")),
            }
            continue;
        }
        let letter = tokens[0]
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or(' ');
        let n = node_count(letter)
            .ok_or_else(|| format!("element type '{letter}' is not rewritten by the merger"))?;
        if tokens.len() < n + 2 {
            return Err(format!("{}: too few fields", tokens[0]));
        }
        let rest: Vec<String> = tokens[n + 1..].iter().map(|s| s.to_string()).collect();
        if matches!(letter, 'E' | 'G') && (rest.len() != 1 || rest[0].parse::<f64>().is_err()) {
            return Err(format!(
                "{}: only linear controlled sources (one numeric gain) are rewritten",
                tokens[0]
            ));
        }
        out.elements.push(Element {
            name: tokens[0].to_string(),
            letter,
            nodes: tokens[1..=n].iter().map(|s| s.to_string()).collect(),
            rest,
        });
    }
    if out.elements.is_empty() {
        return Err("no circuit elements".into());
    }
    Ok(out)
}

fn is_ground(net: &str) -> bool {
    net == "0" || net.eq_ignore_ascii_case("gnd")
}

/// The loop of a free-running oscillator, as found in its component list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OscTopology {
    /// Summing node (virtual ground) of the integrator the stimulus is
    /// injected into.
    pub inject_node: String,
    /// That integrator's output: the state the injection drives.
    pub inject_out: String,
    /// Its integrating capacitor, farads.
    pub inject_cap_f: f64,
    /// The member's primary output (the sine) and its quadrature partner.
    pub primary: String,
    pub quadrature: Option<String>,
    /// Every op-amp output, sorted.
    pub outputs: Vec<String>,
    /// The resistor from the quadrature output into the injection node:
    /// a DC level at the input shifts that output by `Vdc R/R_inj`.
    pub couple_r_ohm: Option<f64>,
    /// Regeneration (negative damping, fraction of w) through the start-up
    /// resistor into the injection node, when the loop has one.
    pub regen_damping: Option<f64>,
}

/// What a circuit is, for the merger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "class")]
pub enum Class {
    /// No input: selectable only by resonant capture of its own loop.
    Oscillator(OscTopology),
    /// Driven at an input. `band_hz` is its passband when it is a
    /// recognised low pass (`[0, corner]`).
    Driven {
        band_hz: Option<[f64; 2]>,
        why: String,
    },
    /// Not something the merger can rewrite.
    Unsupported { why: String },
}

impl Class {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Oscillator(_) => "oscillator",
            Self::Driven { .. } => "driven",
            Self::Unsupported { .. } => "unsupported",
        }
    }
}

/// Classify a record's PCB equivalent.
pub fn classify(spice: &SpiceCircuit) -> Class {
    let net = match parse_netlist(&spice.netlist) {
        Ok(n) => n,
        Err(why) => return Class::Unsupported { why },
    };
    let opamps: Vec<_> = spice
        .components
        .iter()
        .filter(|c| c.kind.to_ascii_lowercase().contains("op-amp"))
        .collect();
    let pin = |c: &aarnn_fpaa_orchestrator::circuit::Component, name: &str| {
        c.pins
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(name))
            .map(|(_, n)| n.clone())
    };
    if net.elements.iter().any(|e| matches!(e.letter, 'V' | 'I')) {
        // A driven circuit: the generator's low pass is RIN into an
        // inverting op-amp with RF parallel CF.
        let mut band = None;
        for u in &opamps {
            let (Some(inn), Some(out)) = (pin(u, "IN-"), pin(u, "OUT")) else {
                continue;
            };
            let between = |kind: &str| {
                spice.components.iter().find(|c| {
                    c.kind == kind && {
                        let nets: Vec<&str> = c.pins.iter().map(|(_, n)| n.as_str()).collect();
                        nets.contains(&inn.as_str()) && nets.contains(&out.as_str())
                    }
                })
            };
            if let (Some(rf), Some(cf)) = (between("resistor"), between("capacitor"))
                && let (Some(r), Some(c)) = (rf.value_si, cf.value_si)
                && r > 0.0
                && c > 0.0
            {
                band = Some([0.0, 1.0 / (std::f64::consts::TAU * r * c)]);
            }
        }
        return Class::Driven {
            band_hz: band,
            why: if band.is_some() {
                "driven low pass: it responds to every stimulus below its corner".into()
            } else {
                "driven circuit without a recognised passband".into()
            },
        };
    }
    // Free-running: every op-amp section must be an ideal VCVS in the
    // netlist (E<ref> out 0 in+ in-), so its package can be repacked.
    if opamps.is_empty() {
        return Class::Unsupported {
            why: "no op-amp sections: not an oscillator the merger recognises".into(),
        };
    }
    let mut integrators: Vec<(String, String, String, f64, bool)> = Vec::new();
    let mut outputs = Vec::new();
    for u in &opamps {
        let (Some(inn), Some(inp), Some(out)) = (pin(u, "IN-"), pin(u, "IN+"), pin(u, "OUT"))
        else {
            return Class::Unsupported {
                why: format!("{}: op-amp section without IN-, IN+ and OUT", u.reference),
            };
        };
        let e_name = format!("E{}", u.reference);
        let Some(e) = net
            .elements
            .iter()
            .find(|e| e.letter == 'E' && e.name.eq_ignore_ascii_case(&e_name))
        else {
            return Class::Unsupported {
                why: format!("{}: no {e_name} line models it in the netlist", u.reference),
            };
        };
        if e.nodes[0] != out || !is_ground(&e.nodes[1]) || e.nodes[2] != inp || e.nodes[3] != inn {
            return Class::Unsupported {
                why: format!("{e_name} does not match {}'s pins", u.reference),
            };
        }
        outputs.push(out.clone());
        if !is_ground(&inp) {
            continue;
        }
        let cap = spice.components.iter().find(|c| {
            c.kind == "capacitor" && {
                let nets: Vec<&str> = c.pins.iter().map(|(_, n)| n.as_str()).collect();
                nets.contains(&inn.as_str()) && nets.contains(&out.as_str())
            }
        });
        if let Some(c) = cap
            && let Some(cv) = c.value_si.filter(|v| *v > 0.0)
        {
            let has_diode = spice
                .components
                .iter()
                .any(|d| d.kind == "diode" && d.pins.iter().any(|(_, n)| *n == inn));
            integrators.push((u.reference.clone(), inn, out, cv, has_diode));
        }
    }
    outputs.sort();
    outputs.dedup();
    if integrators.len() < 2 {
        return Class::Unsupported {
            why: "fewer than two integrators: not a two-integrator oscillator loop".into(),
        };
    }
    // Inject where the amplitude is regulated (the limiter's node), else
    // into the first integrator.
    integrators.sort_by(|a, b| b.4.cmp(&a.4).then(a.0.cmp(&b.0)));
    let (_, inject_node, inject_out, inject_cap_f, _) = integrators[0].clone();
    let other_out = integrators[1].2.clone();
    let primary = if outputs.iter().any(|o| o == "V2") {
        "V2".to_string()
    } else {
        inject_out.clone()
    };
    let quadrature = if outputs.iter().any(|o| o == "V1") && primary != "V1" {
        Some("V1".to_string())
    } else {
        Some(other_out.clone()).filter(|o| *o != primary)
    };
    let resistor_between = |a: &str, b: &str| {
        spice.components.iter().find_map(|c| {
            let nets: Vec<&str> = c.pins.iter().map(|(_, n)| n.as_str()).collect();
            (c.kind == "resistor" && nets.contains(&a) && nets.contains(&b))
                .then_some(c.value_si)
                .flatten()
        })
    };
    let couple_r_ohm = quadrature
        .as_deref()
        .and_then(|q| resistor_between(q, &inject_node));
    // Regeneration: a resistor into the injection node from an output that
    // is neither the integrator's own nor its quadrature partner (the
    // generator's RG from the inverter output V3).
    let w = std::f64::consts::TAU * spice.predicted_hz;
    let regen_damping = outputs
        .iter()
        .filter(|o| **o != inject_out && Some(*o) != quadrature.as_ref())
        .find_map(|o| resistor_between(o, &inject_node))
        .filter(|r| *r > 0.0 && w > 0.0)
        .map(|r| 1.0 / (w * r * inject_cap_f));
    Class::Oscillator(OscTopology {
        inject_node,
        inject_out,
        inject_cap_f,
        primary,
        quadrature,
        outputs,
        couple_r_ohm,
        regen_damping,
    })
}

/// The limit-cycle amplitude assumed before SPICE has measured it: the
/// generator's 1N4148 limiter with RG/RLIM = 10 settles at 0.255-0.272 V
/// peak on the test records (`oscillator_circuit`). Only plan-mode
/// proposals use it; run mode measures every member first.
pub const ESTIMATED_AMPLITUDE_V: f64 = 0.26;

/// A member's own numbers, from its record (and from SPICE in run mode).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberPhysics {
    pub id: String,
    /// The PCB equivalent's own frequency.
    pub f_pcb_hz: f64,
    /// The frequency measured on the chip (or the simulated board).
    pub f_chip_hz: f64,
    pub f_req_hz: f64,
    /// The record's tolerance, as a fraction.
    pub tol: f64,
    /// One standard deviation of the chip measurement, as a fraction.
    pub u_rel: f64,
    /// Limit-cycle amplitude at the injected integrator's output, volts.
    pub amplitude_v: f64,
    /// `spice` (measured) or `estimate`.
    pub amplitude_source: String,
    pub topology: OscTopology,
}

impl MemberPhysics {
    /// From the record: the PCB frequency is the record's own SPICE check
    /// when it passed, else the netlist's predicted frequency.
    pub fn from_record(id: &str, r: &CircuitRecord, topology: OscTopology) -> Option<Self> {
        let spice = r.spice.as_ref()?;
        let f_pcb = r
            .spice_check
            .as_ref()
            .filter(|c| c.ok)
            .and_then(|c| c.simulated_hz)
            .filter(|f| f.is_finite() && *f > 0.0)
            .unwrap_or(spice.predicted_hz);
        if !(f_pcb.is_finite() && f_pcb > 0.0) {
            return None;
        }
        let b = &r.behaviour;
        Some(Self {
            id: id.to_string(),
            f_pcb_hz: f_pcb,
            f_chip_hz: b.measured_hz,
            f_req_hz: if b.requested_hz > 0.0 {
                b.requested_hz
            } else {
                b.measured_hz
            },
            tol: (b.tolerance_pct / 100.0).max(0.0),
            u_rel: (b.uncertainty_hz / b.measured_hz).abs(),
            amplitude_v: ESTIMATED_AMPLITUDE_V,
            amplitude_source: "estimate".into(),
            topology,
        })
    }
}

/// Knobs of the selector design (all from [`super::InterweaveConfig`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesignParams {
    /// Largest response another member's stimulus may leave on a member's
    /// output, as a fraction of its full response.
    pub crosstalk_max: f64,
    /// A stimulus may arrive anywhere in `[Vs/s, Vs s]`.
    pub level_spread: f64,
    /// Slack each member must keep beyond the level spread:
    /// `lambda_max / (lambda_req s^2) >= margin_min`.
    pub margin_min: f64,
    /// Largest amplitude change of a captured member, as a fraction.
    pub amplitude_tol: f64,
    /// Nominal stimulus amplitude at the shared input, volts peak.
    pub stimulus_v: f64,
}

/// Margin on the linear crosstalk model (the loop is not lossless).
pub const CROSSTALK_MODEL_FACTOR: f64 = 1.2;
/// Margin on the capture requirement for component spread (1 % resistors,
/// 2 % capacitors and the limiter amplitude spread move lambda by about
/// +/-12 %).
pub const REQUIRED_FACTOR: f64 = 1.25;
/// Smallest lock half-range designed: lock time is `1/(w lambda)`.
pub const LAMBDA_FLOOR: f64 = 0.005;
/// Soft-limiter fit: a captured member's amplitude rises by about
/// `0.42 ln(1 + 2 lambda / d)` (d the loop's regeneration damping), from
/// SPICE of the generator's oscillators; design keeps 20 % in hand.
pub const LIMITER_FIT: f64 = 0.42;
pub const AMPLITUDE_DESIGN_FACTOR: f64 = 1.2;
/// Frequency ratios close to these are flagged (subharmonic capture risk).
pub const HARMONIC_RATIOS: [(u32, u32); 4] = [(2, 1), (3, 1), (3, 2), (4, 1)];

/// The stimuli a member responds to, on the shared input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    /// The member's own frequency (PCB equivalent).
    pub centre_hz: f64,
    /// Frequencies that must capture it: its frequency to the chip's,
    /// with twice the measurement uncertainty and component spread.
    pub required_band_hz: [f64; 2],
    /// Lock range at the nominal stimulus level.
    pub capture_band_hz: [f64; 2],
    /// Lock range at the loudest level of the spread.
    pub widest_band_hz: [f64; 2],
    /// Stimulus amplitudes (volts peak at the input) that capture the
    /// required band and keep the crosstalk, tolerance and amplitude bounds.
    pub amplitude_window_v: [f64; 2],
    /// Polarity it needs: a zero-mean AC stimulus.
    pub polarity: String,
    /// DC levels at the input that shift the quadrature output by at most
    /// 5 % of its amplitude (resistor coupling, when the loop's coupling
    /// resistor is known); absent when DC does not reach the member.
    pub dc_window_v: Option<[f64; 2]>,
    pub dc_response: String,
    /// Shortest stimulus that captures it at the required band's edge
    /// (five lock time constants at the nominal level); absent when the
    /// nominal level does not capture the whole required band.
    pub min_duration_s: Option<f64>,
    /// Order of the selecting resonance (the two-integrator loop).
    pub selectivity_order: u32,
}

/// The lock half-ranges behind a member's selection (fractions of f).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lambdas {
    pub required: f64,
    pub tolerance: f64,
    pub amplitude: Option<f64>,
    pub crosstalk: f64,
    pub max: f64,
    /// What sets `max`.
    pub limited_by: String,
    /// `max / (required s^2)`.
    pub margin: f64,
    /// Designed at the nominal level, after the resistor was rounded.
    pub design: f64,
}

/// How one member is selected on the combined board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub member: String,
    /// `resonant_capture`.
    pub mechanism: String,
    /// The stimulus dimension that separates it: `band`.
    pub dimension: String,
    pub passive: bool,
    /// One part from the shared input into this summing node.
    pub inject_node: String,
    pub coupling: Coupling,
    /// Its value in ohms or farads, and in words.
    pub inject_value_si: f64,
    pub inject_value: String,
    /// Worst-output leak gain of each coupling against the other members
    /// (the chosen one is the smaller).
    pub leak_gain_resistor: f64,
    pub leak_gain_capacitor: f64,
    pub lambdas: Lambdas,
    pub signature: Signature,
    pub amplitude_v: f64,
    pub amplitude_source: String,
    pub description: String,
}

/// Separability of two members.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairCheck {
    pub a: String,
    pub b: String,
    pub f_a_hz: f64,
    pub f_b_hz: f64,
    /// Higher over lower frequency.
    pub ratio: f64,
    /// Lower edge of the upper widest band over the upper edge of the lower
    /// one (above 1: the lock ranges never overlap).
    pub band_gap: f64,
    /// Predicted response left on a's worse output by b's loudest stimulus,
    /// and the reverse, as fractions of the full response.
    pub leak_into_a: f64,
    pub leak_into_b: f64,
    pub harmonic: Option<String>,
    pub separable: bool,
    pub dimension: String,
    pub note: String,
}

/// The selector design for a group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupDesign {
    pub selections: Vec<Selection>,
    pub pairs: Vec<PairCheck>,
    pub separable: bool,
    /// Members dropped to make the rest separable, with why.
    pub dropped: Vec<(String, String)>,
    pub reasons: Vec<String>,
}

/// `r / |1 - r^2|`: the loop's forced response away from resonance.
pub fn forced(r: f64) -> f64 {
    let d = (1.0 - r * r).abs();
    if d < 1e-12 { f64::INFINITY } else { r / d }
}

fn harmonic(ratio: f64) -> Option<String> {
    HARMONIC_RATIOS.iter().find_map(|(n, m)| {
        let h = f64::from(*n) / f64::from(*m);
        ((ratio / h - 1.0).abs() < 0.03).then(|| {
            format!(
                "frequency ratio {ratio:.3} is within 3 % of {n}:{m} (subharmonic capture risk; \
                 SPICE decides)"
            )
        })
    })
}

/// Injection resistor for lock half-range `lambda`, rounded to E96, and the
/// half-range it actually gives.
pub fn injection_resistor(m: &MemberPhysics, lambda: f64, stimulus_v: f64) -> (f64, f64) {
    injection(m, Coupling::Resistor, lambda, stimulus_v)
}

/// The injection part for lock half-range `lambda` (at the member's own
/// frequency), rounded to E96 (resistor) or E24 (capacitor), and the
/// half-range it actually gives.
pub fn injection(
    m: &MemberPhysics,
    coupling: Coupling,
    lambda: f64,
    stimulus_v: f64,
) -> (f64, f64) {
    let w = std::f64::consts::TAU * m.f_pcb_hz;
    let c = m.topology.inject_cap_f;
    let a = m.amplitude_v;
    match coupling {
        Coupling::Resistor => {
            let r = snap(stimulus_v / (2.0 * a * c * w * lambda), &E96);
            (r, stimulus_v / (2.0 * a * c * w * r))
        }
        Coupling::Capacitor => {
            // Current w C_inj Vs into the summing node: lambda = C_inj Vs / (2 A C).
            let ci = snap(2.0 * lambda * a * c / stimulus_v, &E24);
            (ci, ci * stimulus_v / (2.0 * a * c))
        }
    }
}

fn r4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

fn sig(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let mag = v.abs().log10().floor() as i32;
    let scale = 10f64.powi(5 - mag);
    (v * scale).round() / scale
}

/// One design pass over a fixed member set.
fn design_once(members: &[MemberPhysics], p: &DesignParams) -> (Vec<Selection>, Vec<PairCheck>) {
    let s = p.level_spread.max(1.0);
    let mut selections = Vec::new();
    for (i, m) in members.iter().enumerate() {
        let f = m.f_pcb_hz;
        let required =
            (REQUIRED_FACTOR * ((m.f_chip_hz / f - 1.0).abs() + 2.0 * m.u_rel)).max(LAMBDA_FLOOR);
        let tolerance = m.tol - (f / m.f_req_hz - 1.0).abs();
        let amplitude = m.topology.regen_damping.map(|d| {
            ((p.amplitude_tol / AMPLITUDE_DESIGN_FACTOR / LIMITER_FIT).exp() - 1.0) * d / 2.0
        });
        // The coupling that leaves less of the other members' stimuli on
        // this member's worse output.
        let worst = |c: Coupling| {
            members
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, o)| (c.leak_gain(o.f_pcb_hz / f), o.id.clone()))
                .fold(
                    (0.0, String::new()),
                    |acc, x| if x.0 > acc.0 { x } else { acc },
                )
        };
        let (g_r, id_r) = worst(Coupling::Resistor);
        let (g_c, id_c) = worst(Coupling::Capacitor);
        let (coupling, worst_g, worst_id) = if g_c < g_r * 0.98 {
            (Coupling::Capacitor, g_c, id_c)
        } else {
            (Coupling::Resistor, g_r, id_r)
        };
        let crosstalk = if worst_g > 0.0 {
            p.crosstalk_max / (CROSSTALK_MODEL_FACTOR * 2.0 * worst_g)
        } else {
            f64::INFINITY
        };
        let mut max = tolerance;
        let mut limited_by = format!(
            "tolerance: captured frequencies stay within {:.2} % of the requested {:.4} Hz",
            100.0 * m.tol,
            m.f_req_hz
        );
        if let Some(a) = amplitude
            && a < max
        {
            max = a;
            limited_by = format!(
                "amplitude: a captured member's limiter amplitude rises by at most {:.0} %",
                100.0 * p.amplitude_tol
            );
        }
        if crosstalk < max {
            max = crosstalk;
            limited_by = format!(
                "crosstalk: {worst_id}'s loudest stimulus leaves at most {:.1} % on this member's \
                 outputs",
                100.0 * p.crosstalk_max
            );
        }
        let margin = if required > 0.0 {
            (max / (required * s * s)).max(-UNBOUNDED)
        } else {
            0.0
        };
        let target = if max > 0.0 {
            (required * max).sqrt()
        } else {
            required
        };
        let (value_si, design) = injection(m, coupling, target, p.stimulus_v);
        let lo = p.stimulus_v * required / design;
        let hi = p.stimulus_v * max.max(0.0) / design;
        let w = std::f64::consts::TAU * f;
        let beat = (design * design - required * required).max(0.0).sqrt();
        let min_duration_s = (beat > 0.0).then(|| sig(5.0 / (w * beat)));
        let a_q = m.amplitude_v;
        let (dc_window_v, dc_response) = match coupling {
            Coupling::Capacitor => (
                None,
                "DC-blind: the injection capacitor blocks any DC level at the input".to_string(),
            ),
            Coupling::Resistor => match m.topology.couple_r_ohm {
                Some(rc) => {
                    let v = sig(0.05 * a_q * value_si / rc);
                    (
                        Some([-v, v]),
                        format!(
                            "a DC level V at the input shifts the quadrature output by V x {} / \
                             {} (5 % of its amplitude at +/-{v:.3} V)",
                            eng(rc, "Ohm"),
                            eng(value_si, "Ohm")
                        ),
                    )
                }
                None => (
                    None,
                    "a DC level at the input shifts the loop's operating point (not quantified)"
                        .into(),
                ),
            },
        };
        let signature = Signature {
            centre_hz: sig(f),
            required_band_hz: [sig(f * (1.0 - required)), sig(f * (1.0 + required))],
            capture_band_hz: [sig(f * (1.0 - design)), sig(f * (1.0 + design))],
            widest_band_hz: [sig(f * (1.0 - design * s)), sig(f * (1.0 + design * s))],
            amplitude_window_v: [sig(lo), sig(hi)],
            polarity: "bipolar: a zero-mean AC stimulus; its fundamental captures the member"
                .into(),
            dc_window_v,
            dc_response,
            min_duration_s,
            selectivity_order: 2,
        };
        let unit = match coupling {
            Coupling::Resistor => "Ohm",
            Coupling::Capacitor => "F",
        };
        let description = format!(
            "Resonant capture: {:.4} Hz loop, stimulus injected through a {} {} into {} (its \
             integrator's virtual ground). A stimulus between {:.4} and {:.4} Hz at {:.2} V peak \
             locks it in phase{}; elsewhere it free-runs. Passive: one {}, the member's own \
             resonance selects.",
            f,
            eng(value_si, unit),
            coupling.name(),
            m.topology.inject_node,
            f * (1.0 - design),
            f * (1.0 + design),
            p.stimulus_v,
            match min_duration_s {
                Some(t) => format!(" within about {t:.2} s"),
                None => String::new(),
            },
            coupling.name()
        );
        selections.push(Selection {
            member: m.id.clone(),
            mechanism: "resonant_capture".into(),
            dimension: "band".into(),
            passive: true,
            inject_node: m.topology.inject_node.clone(),
            coupling,
            inject_value_si: value_si,
            inject_value: eng(value_si, unit),
            leak_gain_resistor: r4(g_r),
            leak_gain_capacitor: r4(g_c),
            lambdas: Lambdas {
                required: r4(required * 100.0) / 100.0,
                tolerance: r4(tolerance * 100.0) / 100.0,
                amplitude: amplitude.map(|a| r4(a * 100.0) / 100.0),
                crosstalk: if crosstalk.is_finite() {
                    r4(crosstalk * 100.0) / 100.0
                } else {
                    1.0
                },
                max: r4(max * 100.0) / 100.0,
                limited_by,
                margin: r4(margin),
                design: sig(design),
            },
            signature,
            amplitude_v: sig(m.amplitude_v),
            amplitude_source: m.amplitude_source.clone(),
            description,
        });
    }
    let mut pairs = Vec::new();
    for i in 0..members.len() {
        for j in (i + 1)..members.len() {
            let (lo, hi) = if members[i].f_pcb_hz <= members[j].f_pcb_hz {
                (i, j)
            } else {
                (j, i)
            };
            let (a, b) = (&members[lo], &members[hi]);
            let (sa, sb) = (&selections[lo], &selections[hi]);
            let ratio = b.f_pcb_hz / a.f_pcb_hz;
            let band_gap = (b.f_pcb_hz * (1.0 - sb.lambdas.design * s))
                / (a.f_pcb_hz * (1.0 + sa.lambdas.design * s));
            let leak_into_a =
                (2.0 * sa.lambdas.design * s * sa.coupling.leak_gain(ratio)).min(UNBOUNDED);
            let leak_into_b =
                (2.0 * sb.lambdas.design * s * sb.coupling.leak_gain(1.0 / ratio)).min(UNBOUNDED);
            let separable =
                band_gap > 1.0 && leak_into_a <= p.crosstalk_max && leak_into_b <= p.crosstalk_max;
            let note = if separable {
                format!(
                    "separable by band: lock ranges {:.3} apart, predicted crosstalk {:.2} % / \
                     {:.2} % at the loudest level",
                    band_gap,
                    100.0 * leak_into_a,
                    100.0 * leak_into_b
                )
            } else if band_gap <= 1.0 {
                format!(
                    "not separable: the lock ranges overlap ({:.4} Hz and {:.4} Hz are only \
                     {:.2} % apart)",
                    a.f_pcb_hz,
                    b.f_pcb_hz,
                    100.0 * (ratio - 1.0)
                )
            } else {
                format!(
                    "not separable: predicted crosstalk {:.2} % / {:.2} % exceeds {:.1} %",
                    100.0 * leak_into_a,
                    100.0 * leak_into_b,
                    100.0 * p.crosstalk_max
                )
            };
            pairs.push(PairCheck {
                a: a.id.clone(),
                b: b.id.clone(),
                f_a_hz: sig(a.f_pcb_hz),
                f_b_hz: sig(b.f_pcb_hz),
                ratio: r4(ratio),
                band_gap: r4(band_gap),
                leak_into_a: sig(leak_into_a),
                leak_into_b: sig(leak_into_b),
                harmonic: harmonic(ratio),
                separable,
                dimension: "band".into(),
                note,
            });
        }
    }
    (selections, pairs)
}

/// Design the selectors for a group of free-running oscillators. Members
/// that cannot be selected (no slack left, or the band too close to a
/// neighbour) are dropped one at a time, worst first, while two remain.
pub fn design(members: &[MemberPhysics], p: &DesignParams) -> GroupDesign {
    let mut set: Vec<MemberPhysics> = members.to_vec();
    let mut dropped = Vec::new();
    loop {
        let (selections, pairs) = design_once(&set, p);
        let bad_member = selections
            .iter()
            .enumerate()
            .filter(|(_, s)| s.lambdas.margin < p.margin_min)
            .min_by(|a, b| a.1.lambdas.margin.total_cmp(&b.1.lambdas.margin));
        let bad_pair = pairs.iter().find(|x| !x.separable);
        let mut reasons = Vec::new();
        for s in &selections {
            if s.lambdas.margin < p.margin_min {
                reasons.push(format!(
                    "{}: lock-range slack {:.2} is below {:.2} (needs {:.3} %, may have {:.3} %: {})",
                    s.member,
                    s.lambdas.margin,
                    p.margin_min,
                    100.0 * s.lambdas.required,
                    100.0 * s.lambdas.max,
                    s.lambdas.limited_by
                ));
            }
        }
        for x in pairs.iter().filter(|x| !x.separable) {
            reasons.push(format!("{} / {}: {}", x.a, x.b, x.note));
        }
        if bad_member.is_none() && bad_pair.is_none() {
            return GroupDesign {
                selections,
                pairs,
                separable: set.len() >= 2,
                dropped,
                reasons,
            };
        }
        if set.len() <= 2 {
            return GroupDesign {
                selections,
                pairs,
                separable: false,
                dropped,
                reasons,
            };
        }
        // Drop the member with the least slack (or, for a pair that cannot
        // be told apart, the one of the two with less slack).
        let idx = match bad_member {
            Some((i, _)) => i,
            None => {
                let x = bad_pair.expect("one of the two is bad");
                let ia = set.iter().position(|m| m.id == x.a).unwrap_or(0);
                let ib = set.iter().position(|m| m.id == x.b).unwrap_or(0);
                if selections[ia].lambdas.margin <= selections[ib].lambdas.margin {
                    ia
                } else {
                    ib
                }
            }
        };
        let why = reasons.first().cloned().unwrap_or_default();
        dropped.push((set[idx].id.clone(), why));
        set.remove(idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topo(c: f64) -> OscTopology {
        OscTopology {
            inject_node: "B_N".into(),
            inject_out: "V2".into(),
            inject_cap_f: c,
            primary: "V2".into(),
            quadrature: Some("V1".into()),
            outputs: vec!["V1".into(), "V2".into(), "V3".into()],
            couple_r_ohm: Some(41.2e3),
            regen_damping: Some(0.05),
        }
    }

    pub(crate) fn member(id: &str, f_pcb: f64, f_chip: f64, f_req: f64) -> MemberPhysics {
        MemberPhysics {
            id: id.into(),
            f_pcb_hz: f_pcb,
            f_chip_hz: f_chip,
            f_req_hz: f_req,
            tol: 0.02,
            u_rel: 0.0021,
            amplitude_v: 0.27,
            amplitude_source: "estimate".into(),
            topology: topo(150e-9),
        }
    }

    fn params() -> DesignParams {
        DesignParams {
            crosstalk_max: 0.05,
            level_spread: 1.1,
            margin_min: 1.25,
            amplitude_tol: 0.30,
            stimulus_v: 1.0,
        }
    }

    #[test]
    fn forced_response_is_symmetric_in_log_frequency() {
        assert!((forced(1.87) - forced(1.0 / 1.87)).abs() < 1e-12);
        assert!(forced(1.0).is_infinite());
        assert!((forced(2.0) - 2.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn injection_resistor_gives_the_lock_range_asked_for() {
        let m = member("a", 24.9713, 25.0829, 24.9774);
        let (r, got) = injection_resistor(&m, 0.0146, 1.0);
        // E96 rounding moves it by under 1.5 %.
        assert!((got / 0.0146 - 1.0).abs() < 0.015, "{got}");
        assert!((1e6..1e7).contains(&r), "{r}");
    }

    #[test]
    fn well_spaced_oscillators_are_separable_by_band() {
        let g = design(
            &[
                member("lo", 13.408, 13.4146, 13.4123),
                member("hi", 24.9713, 25.0829, 24.9774),
            ],
            &params(),
        );
        assert!(g.separable, "{:?}", g.reasons);
        assert!(g.dropped.is_empty());
        let hi = g.selections.iter().find(|s| s.member == "hi").unwrap();
        // Needs the chip's 0.45 % offset and 2 sigma covered, with spread.
        assert!((hi.lambdas.required - 1.25 * (0.00447 + 0.0042)).abs() < 2e-4);
        // Bounded by the 2 % tolerance (the PCB sits 0.02 % below request).
        assert!(hi.lambdas.limited_by.starts_with("tolerance"));
        assert!(hi.lambdas.margin >= 1.25);
        let s = &hi.signature;
        assert!(s.required_band_hz[1] > 25.0829, "covers the chip frequency");
        assert!(s.amplitude_window_v[0] < 1.0 / 1.1 && s.amplitude_window_v[1] > 1.1);
        let p = &g.pairs[0];
        assert!(p.separable && p.band_gap > 1.5);
        assert!(p.leak_into_a < 0.05 && p.leak_into_b < 0.05);
        assert!(p.harmonic.is_none());
    }

    #[test]
    fn overlapping_bands_are_not_separable() {
        let g = design(
            &[
                member("a", 24.9713, 25.0829, 24.9774),
                member("b", 25.40, 25.45, 25.40),
            ],
            &params(),
        );
        assert!(!g.separable);
        assert!(
            g.reasons
                .iter()
                .any(|r| r.contains("crosstalk") || r.contains("overlap"))
        );
    }

    #[test]
    fn the_least_selectable_member_is_dropped_and_the_rest_kept() {
        let g = design(
            &[
                member("a", 8.0, 8.0, 8.0),
                member("b", 24.9713, 25.0829, 24.9774),
                member("c", 25.2, 25.2, 25.2),
            ],
            &params(),
        );
        assert!(g.separable, "{:?}", g.reasons);
        assert_eq!(g.dropped.len(), 1);
        assert_eq!(g.selections.len(), 2);
        assert!(g.selections.iter().any(|s| s.member == "a"));
    }

    #[test]
    fn near_harmonic_ratios_are_flagged() {
        let g = design(
            &[member("a", 10.0, 10.0, 10.0), member("b", 20.1, 20.1, 20.1)],
            &params(),
        );
        assert!(g.pairs[0].harmonic.as_deref().unwrap().contains("2:1"));
    }

    #[test]
    fn a_member_already_at_its_tolerance_edge_cannot_be_captured() {
        // PCB 1.9 % above the request: only 0.1 % of tolerance left.
        let g = design(
            &[
                member("a", 10.19, 10.2, 10.0),
                member("b", 30.0, 30.0, 30.0),
            ],
            &params(),
        );
        assert!(!g.separable);
        assert!(g.reasons.iter().any(|r| r.contains("tolerance")));
    }
}
