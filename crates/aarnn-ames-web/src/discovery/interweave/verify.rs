// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! ngspice verification of a combined board, member by member:
//!
//! - **baseline**: each member's own netlist, alone, free-running;
//! - **idle**: the board with nothing driving `IN`: every member must run as
//!   it did alone;
//! - **capture**: each member's stimulus at the weakest level of the spread,
//!   at the edge of the band that must capture it: that member must lock
//!   (frequency equal to the stimulus, phase steady) inside its record's
//!   tolerance, keep its quadrature and stay within the amplitude bound,
//!   while every other member keeps its own frequency and amplitude with
//!   the stimulus left on it below the crosstalk bound;
//! - **loud**: the loudest level, at the member's own frequency (the worst
//!   case for its amplitude and for the others' crosstalk);
//! - **pairs**: two members' stimuli at once, each at the frequency its
//!   chip was measured at: both lock, each to its own.
//!
//! The stimulus comes from a source with a realistic output resistance into
//! the board's terminated input, so loading is in the result. Frequencies
//! come from interpolated rising crossings (as the waveform view measures
//! them), amplitudes and phases from a Hann-windowed single-frequency
//! transform over a window long enough to resolve the closest pair.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use aarnn_fpaa_orchestrator::circuit::CircuitRecord;
use serde::{Deserialize, Serialize};

use super::physics::OscTopology;
use crate::spice::{SpiceError, run_deck, sanitize};

const STEPS_PER_FASTEST_PERIOD: f64 = 300.0;
const SETTLE_PERIODS: f64 = 20.0;
const WINDOW_PERIODS: f64 = 24.0;
/// Lock time constants waited before measuring.
const SETTLE_TAUS: f64 = 8.0;
/// Bins between the closest two frequencies in the window.
const RESOLVE_BINS: f64 = 8.0;

/// How the verifier runs.
pub struct VerifyConfig<'a> {
    pub binary: &'a str,
    /// Wall-clock limit per ngspice run.
    pub timeout: Duration,
    pub cancel: &'a AtomicBool,
    /// Output resistance of the stimulus source.
    pub source_ohms: f64,
    /// Longest transient simulated for one run.
    pub max_sim_s: f64,
    pub stimulus_v: f64,
    pub level_spread: f64,
    pub tolerances: Tolerances,
}

/// Pass bounds, recorded with every verification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Tolerances {
    /// Largest response another member's stimulus may leave on a member's
    /// outputs, as a fraction of that output's full (baseline) amplitude.
    pub crosstalk_max: f64,
    /// Largest amplitude change of the captured member.
    pub amplitude_tol: f64,
    /// Locked: |f / f_stimulus - 1| at most this, ...
    pub lock_freq: f64,
    /// ... and the phase against the stimulus moves by at most this.
    pub lock_phase_spread_deg: f64,
    /// Quadrature (secondary against primary output) kept within this.
    pub quadrature_deg: f64,
    /// Idle board against each member alone.
    pub idle_freq: f64,
    pub idle_amplitude: f64,
    pub idle_quadrature_deg: f64,
    /// A member that is not the target keeps its frequency and amplitude.
    pub other_freq: f64,
    pub other_amplitude: f64,
}

impl Tolerances {
    pub fn new(crosstalk_max: f64, amplitude_tol: f64) -> Self {
        Self {
            crosstalk_max,
            amplitude_tol,
            lock_freq: 2e-4,
            lock_phase_spread_deg: 10.0,
            quadrature_deg: 5.0,
            idle_freq: 5e-4,
            idle_amplitude: 0.01,
            idle_quadrature_deg: 1.0,
            other_freq: 1e-3,
            other_amplitude: 0.05,
        }
    }
}

/// A member alone, free-running.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub member: String,
    pub f_hz: f64,
    /// Amplitudes (peak) of the primary and quadrature outputs and of the
    /// injected integrator's output.
    pub primary_v: f64,
    pub quadrature_v: Option<f64>,
    pub inject_v: f64,
    /// Phase of the quadrature output against the primary, degrees.
    pub quadrature_deg: Option<f64>,
    pub simulated_s: f64,
}

/// What a member needs from the verifier.
pub struct VMember<'a> {
    pub id: &'a str,
    pub f_req_hz: f64,
    pub tol: f64,
    pub f_chip_hz: f64,
    pub lambda_required: f64,
    pub lambda_design: f64,
    /// The member's nets on the combined board.
    pub primary: String,
    pub quadrature: Option<String>,
    pub baseline: Baseline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stimulus {
    pub target: String,
    pub f_hz: f64,
    /// Amplitude asked for at `IN`, volts peak.
    pub level_v: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberResult {
    pub member: String,
    /// `target` (its stimulus is on), `other` or `idle`.
    pub role: String,
    pub f_hz: f64,
    /// Against the member alone.
    pub freq_dev: f64,
    pub amplitude_v: f64,
    pub amplitude_dev: f64,
    pub quadrature_deg: Option<f64>,
    pub quadrature_dev_deg: Option<f64>,
    pub lock_freq_err: Option<f64>,
    pub lock_phase_spread_deg: Option<f64>,
    /// Steady phase of the primary output against the stimulus.
    pub lock_phase_deg: Option<f64>,
    /// The captured frequency is inside the record's tolerance.
    pub within_tolerance: Option<bool>,
    /// Largest response left by stimuli aimed at other members.
    pub crosstalk: Option<f64>,
    pub pass: bool,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub name: String,
    pub kind: String,
    pub stimuli: Vec<Stimulus>,
    /// Source EMF and the amplitude measured at `IN` (the loading).
    pub source_emf_v: Vec<f64>,
    pub in_amplitude_v: Vec<f64>,
    pub simulated_s: f64,
    pub members: Vec<MemberResult>,
    pub pass: bool,
}

/// Per member, the worst over every run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberSummary {
    pub member: String,
    pub f_alone_hz: f64,
    pub f_idle_hz: Option<f64>,
    pub captured: bool,
    pub worst_lock_freq_err: Option<f64>,
    pub worst_lock_phase_spread_deg: Option<f64>,
    pub worst_capture_amplitude_dev: Option<f64>,
    pub worst_quadrature_dev_deg: Option<f64>,
    /// Largest crosstalk measured on this member's outputs.
    pub worst_crosstalk: Option<f64>,
    pub worst_freq_pull: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verification {
    pub status: String,
    pub simulator: String,
    pub tolerances: Tolerances,
    pub source_ohms: f64,
    pub baselines: Vec<Baseline>,
    pub runs: Vec<Run>,
    pub members: Vec<MemberSummary>,
    pub passed: bool,
    pub worst_crosstalk: f64,
    pub failures: Vec<String>,
    pub simulated_s_total: f64,
    pub wall_s: f64,
}

/// Uniformly resampled window `[t0, end]` of one trace.
fn uniform(t: &[f64], v: &[f64], t0: f64, dt: f64) -> (Vec<f64>, Vec<f64>) {
    let mut tu = Vec::new();
    let mut vu = Vec::new();
    if t.len() < 2 {
        return (tu, vu);
    }
    let end = t[t.len() - 1];
    let mut k = 0usize;
    let mut tt = t0.max(t[0]);
    while tt <= end {
        while k + 2 < t.len() && t[k + 1] < tt {
            k += 1;
        }
        let (ta, tb) = (t[k], t[k + 1]);
        let frac = if tb > ta {
            ((tt - ta) / (tb - ta)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        tu.push(tt);
        vu.push(v[k] + frac * (v[k + 1] - v[k]));
        tt += dt;
    }
    (tu, vu)
}

/// Amplitude (peak) and phase (radians, of `A cos(2 pi f t + phase)`) of
/// the component at `f`, Hann-windowed.
pub fn tone(t: &[f64], v: &[f64], f: f64) -> (f64, f64) {
    let n = t.len();
    if n < 4 {
        return (0.0, 0.0);
    }
    let mean = v.iter().sum::<f64>() / n as f64;
    let (mut re, mut im, mut wsum) = (0.0, 0.0, 0.0);
    let w0 = std::f64::consts::TAU * f;
    for k in 0..n {
        let w = 0.5 * (1.0 - (std::f64::consts::TAU * k as f64 / (n - 1) as f64).cos());
        let x = (v[k] - mean) * w;
        let (s, c) = (w0 * t[k]).sin_cos();
        re += x * c;
        im -= x * s;
        wsum += w;
    }
    (2.0 * (re * re + im * im).sqrt() / wsum, im.atan2(re))
}

fn crossings(t: &[f64], v: &[f64]) -> Vec<f64> {
    if v.is_empty() {
        return Vec::new();
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let mut out = Vec::new();
    for k in 1..v.len() {
        let (a, b) = (v[k - 1] - mean, v[k] - mean);
        if a < 0.0 && b >= 0.0 {
            out.push(t[k - 1] + a / (a - b) * (t[k] - t[k - 1]));
        }
    }
    out
}

fn freq_of(c: &[f64]) -> Option<f64> {
    (c.len() >= 3)
        .then(|| (c.len() - 1) as f64 / (c[c.len() - 1] - c[0]))
        .filter(|f| f.is_finite() && *f > 0.0)
}

/// Unwrapped phase of each crossing against a stimulus at `f`: its spread
/// and circular mean, degrees.
fn phase_against(c: &[f64], f: f64) -> (f64, f64) {
    if c.is_empty() {
        return (f64::INFINITY, 0.0);
    }
    let mut prev = 0.0;
    let mut unwrapped = Vec::with_capacity(c.len());
    let (mut sx, mut sy) = (0.0, 0.0);
    for (i, t) in c.iter().enumerate() {
        let p = (t * f).fract() * 360.0;
        let r = p.to_radians();
        sx += r.cos();
        sy += r.sin();
        let mut q = p;
        if i > 0 {
            while q - prev > 180.0 {
                q -= 360.0;
            }
            while q - prev < -180.0 {
                q += 360.0;
            }
        }
        unwrapped.push(q);
        prev = q;
    }
    let (lo, hi) = unwrapped
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
            (lo.min(*x), hi.max(*x))
        });
    (hi - lo, sy.atan2(sx).to_degrees())
}

fn wrap_deg(d: f64) -> f64 {
    let mut x = d % 360.0;
    if x > 180.0 {
        x -= 360.0;
    }
    if x <= -180.0 {
        x += 360.0;
    }
    x
}

fn sig(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let mag = v.abs().log10().floor() as i32;
    let scale = 10f64.powi(5 - mag);
    (v * scale).round() / scale
}

fn control(tstep: f64, tstop: f64, tstart: f64, vectors: &[String]) -> String {
    format!(
        ".control\nset wr_singlescale\nset wr_vecnames\noption numdgt=8\n\
         tran {tstep:.6e} {tstop:.6e} {tstart:.6e} {tstep:.6e} uic\n\
         wrdata out.dat {}\nquit\n.endc\n.end\n",
        vectors.join(" ")
    )
}

fn err(e: SpiceError) -> String {
    e.to_string()
}

/// A member alone, free-running: its frequency, amplitudes and quadrature.
pub fn baseline(
    id: &str,
    record: &CircuitRecord,
    topology: &OscTopology,
    cfg: &VerifyConfig<'_>,
) -> Result<Baseline, String> {
    let spice = record.spice.as_ref().ok_or("no netlist")?;
    let lines = sanitize(&spice.netlist)?;
    let f = spice.predicted_hz;
    if !(f.is_finite() && f > 0.0) {
        return Err("no predicted frequency to time the transient".into());
    }
    let tstep = 1.0 / (f * STEPS_PER_FASTEST_PERIOD);
    let tstart = SETTLE_PERIODS / f;
    let tstop = tstart + WINDOW_PERIODS / f;
    let mut nets = vec![topology.primary.clone()];
    if let Some(q) = &topology.quadrature {
        nets.push(q.clone());
    }
    if !nets.contains(&topology.inject_out) {
        nets.push(topology.inject_out.clone());
    }
    let vectors: Vec<String> = nets.iter().map(|n| format!("v({n})")).collect();
    let mut deck = format!("* AMES interweave baseline for {id}\n");
    for l in &lines {
        deck.push_str(l);
        deck.push('\n');
    }
    deck.push_str(&control(tstep, tstop, tstart, &vectors));
    let (t, cols) = run_deck(&deck, &vectors, cfg.binary, cfg.timeout, cfg.cancel).map_err(err)?;
    let (tu, p) = uniform(&t, &cols[0], tstart, tstep);
    let fm = freq_of(&crossings(&tu, &p)).ok_or("the member does not oscillate alone")?;
    let (ap, php) = tone(&tu, &p, fm);
    let (quadrature_v, quadrature_deg) = match topology.quadrature {
        Some(_) => {
            let (_, q) = uniform(&t, &cols[1], tstart, tstep);
            let (aq, phq) = tone(&tu, &q, fm);
            (Some(aq), Some(wrap_deg((phq - php).to_degrees())))
        }
        None => (None, None),
    };
    let inject_v = match nets.iter().position(|n| *n == topology.inject_out) {
        Some(i) if i > 0 => {
            let (_, x) = uniform(&t, &cols[i], tstart, tstep);
            tone(&tu, &x, fm).0
        }
        _ => ap,
    };
    Ok(Baseline {
        member: id.to_string(),
        f_hz: fm,
        primary_v: ap,
        quadrature_v,
        inject_v,
        quadrature_deg,
        simulated_s: tstop,
    })
}

struct Plan {
    name: String,
    kind: &'static str,
    stimuli: Vec<Stimulus>,
}

/// Run the combined board through idle, capture, loud and pair runs.
pub fn verify(
    netlist: &str,
    members: &[VMember<'_>],
    r_load_ohms: f64,
    cfg: &VerifyConfig<'_>,
) -> Result<Verification, String> {
    let started = Instant::now();
    let lines = sanitize(netlist)?;
    let s = cfg.level_spread.max(1.0);
    let tol = cfg.tolerances;
    let mut plans = vec![Plan {
        name: "idle (IN undriven)".into(),
        kind: "idle",
        stimuli: vec![],
    }];
    for m in members {
        let f0 = m.baseline.f_hz;
        let dir = if m.f_chip_hz >= f0 { 1.0 } else { -1.0 };
        plans.push(Plan {
            name: format!(
                "capture {}: weakest level at the required band's edge",
                m.id
            ),
            kind: "capture",
            stimuli: vec![Stimulus {
                target: m.id.to_string(),
                f_hz: f0 * (1.0 + dir * m.lambda_required),
                level_v: cfg.stimulus_v / s,
            }],
        });
        plans.push(Plan {
            name: format!("loud {}: loudest level at its own frequency", m.id),
            kind: "loud",
            stimuli: vec![Stimulus {
                target: m.id.to_string(),
                f_hz: f0,
                level_v: cfg.stimulus_v * s,
            }],
        });
    }
    let at_chip = |m: &VMember<'_>| {
        let f0 = m.baseline.f_hz;
        let d = (m.f_chip_hz / f0 - 1.0).clamp(-m.lambda_required, m.lambda_required);
        f0 * (1.0 + d)
    };
    for i in 0..members.len() {
        for j in (i + 1)..members.len() {
            plans.push(Plan {
                name: format!(
                    "pair {} + {}: both at their chip frequencies, nominal level",
                    members[i].id, members[j].id
                ),
                kind: "pair",
                stimuli: vec![
                    Stimulus {
                        target: members[i].id.to_string(),
                        f_hz: at_chip(&members[i]),
                        level_v: cfg.stimulus_v,
                    },
                    Stimulus {
                        target: members[j].id.to_string(),
                        f_hz: at_chip(&members[j]),
                        level_v: cfg.stimulus_v,
                    },
                ],
            });
        }
    }
    let mut runs = Vec::new();
    let mut simulated = 0.0;
    for plan in plans {
        let run = one_run(&lines, members, &plan, r_load_ohms, cfg)?;
        simulated += run.simulated_s;
        runs.push(run);
    }
    let mut failures = Vec::new();
    for r in &runs {
        for m in &r.members {
            for f in &m.failures {
                failures.push(format!("{}: {}: {f}", r.name, m.member));
            }
        }
    }
    let mut summaries = Vec::new();
    let mut worst_crosstalk: f64 = 0.0;
    for m in members {
        let mine = |kinds: &[&str], role: &str| -> Vec<&MemberResult> {
            runs.iter()
                .filter(|r| kinds.contains(&r.kind.as_str()))
                .flat_map(|r| r.members.iter())
                .filter(|x| x.member == m.id && x.role == role)
                .collect()
        };
        let maxf = |xs: &[Option<f64>]| {
            xs.iter()
                .flatten()
                .map(|x| x.abs())
                .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.max(x))))
        };
        let targets = mine(&["capture", "loud", "pair"], "target");
        let others = mine(&["capture", "loud", "pair"], "other");
        let crosstalk = maxf(
            &runs
                .iter()
                .flat_map(|r| r.members.iter())
                .filter(|x| x.member == m.id)
                .map(|x| x.crosstalk)
                .collect::<Vec<_>>(),
        );
        if let Some(c) = crosstalk {
            worst_crosstalk = worst_crosstalk.max(c);
        }
        summaries.push(MemberSummary {
            member: m.id.to_string(),
            f_alone_hz: sig(m.baseline.f_hz),
            f_idle_hz: mine(&["idle"], "idle").first().map(|x| x.f_hz),
            captured: !targets.is_empty()
                && targets.iter().all(|x| x.lock_freq_err.is_some() && x.pass),
            worst_lock_freq_err: maxf(&targets.iter().map(|x| x.lock_freq_err).collect::<Vec<_>>()),
            worst_lock_phase_spread_deg: maxf(
                &targets
                    .iter()
                    .map(|x| x.lock_phase_spread_deg)
                    .collect::<Vec<_>>(),
            ),
            worst_capture_amplitude_dev: maxf(
                &targets
                    .iter()
                    .map(|x| Some(x.amplitude_dev))
                    .collect::<Vec<_>>(),
            ),
            worst_quadrature_dev_deg: maxf(
                &targets
                    .iter()
                    .chain(others.iter())
                    .map(|x| x.quadrature_dev_deg)
                    .collect::<Vec<_>>(),
            ),
            worst_crosstalk: crosstalk,
            worst_freq_pull: maxf(&others.iter().map(|x| Some(x.freq_dev)).collect::<Vec<_>>()),
        });
    }
    Ok(Verification {
        status: "SIMULATED: ngspice transient of the combined PCB equivalent; never built or \
                 measured"
            .into(),
        simulator: cfg.binary.to_string(),
        tolerances: tol,
        source_ohms: cfg.source_ohms,
        baselines: members.iter().map(|m| m.baseline.clone()).collect(),
        passed: failures.is_empty(),
        runs,
        members: summaries,
        worst_crosstalk: sig(worst_crosstalk),
        failures,
        simulated_s_total: sig(simulated),
        wall_s: sig(started.elapsed().as_secs_f64()),
    })
}

fn one_run(
    lines: &[String],
    members: &[VMember<'_>],
    plan: &Plan,
    r_load: f64,
    cfg: &VerifyConfig<'_>,
) -> Result<Run, String> {
    let tol = cfg.tolerances;
    let mut freqs: Vec<f64> = members.iter().map(|m| m.baseline.f_hz).collect();
    freqs.extend(plan.stimuli.iter().map(|s| s.f_hz));
    let f_min = freqs.iter().copied().fold(f64::INFINITY, f64::min);
    let f_max = freqs.iter().copied().fold(0.0, f64::max);
    // Closest two frequencies that must be told apart: a stimulus from every
    // member it does not target, and the members from each other.
    let mut df_min = f64::INFINITY;
    for (i, a) in members.iter().enumerate() {
        for b in &members[i + 1..] {
            df_min = df_min.min((a.baseline.f_hz - b.baseline.f_hz).abs());
        }
        for st in &plan.stimuli {
            if st.target != a.id {
                df_min = df_min.min((st.f_hz - a.baseline.f_hz).abs());
            }
        }
    }
    // Lock time of each captured member at this level and detuning.
    let mut tau_max: f64 = 0.0;
    for st in &plan.stimuli {
        if let Some(m) = members.iter().find(|m| m.id == st.target) {
            let lam = m.lambda_design * st.level_v / cfg.stimulus_v;
            let det = (st.f_hz / m.baseline.f_hz - 1.0).abs();
            if lam > det {
                let w = std::f64::consts::TAU * m.baseline.f_hz;
                tau_max = tau_max.max(1.0 / (w * (lam * lam - det * det).sqrt()));
            }
        }
    }
    let settle = (SETTLE_PERIODS / f_min).max(SETTLE_TAUS * tau_max);
    let window = (WINDOW_PERIODS / f_min).max(if df_min.is_finite() && df_min > 0.0 {
        RESOLVE_BINS / df_min
    } else {
        0.0
    });
    let tstop = settle + window;
    if tstop > cfg.max_sim_s {
        return Err(format!(
            "{}: needs {tstop:.1} s of simulated time (settling {settle:.1} s for lock time \
             {tau_max:.2} s, window {window:.1} s), above the {:.0} s cap",
            plan.name, cfg.max_sim_s
        ));
    }
    let tstep = 1.0 / (f_max * STEPS_PER_FASTEST_PERIOD);
    let mut nets: Vec<String> = Vec::new();
    for m in members {
        nets.push(m.primary.clone());
        if let Some(q) = &m.quadrature {
            nets.push(q.clone());
        }
    }
    nets.push(super::synth::SHARED_INPUT.into());
    let vectors: Vec<String> = nets.iter().map(|n| format!("v({n})")).collect();
    let mut deck = format!("* AMES interweave verification: {}\n", plan.name);
    for l in lines {
        deck.push_str(l);
        deck.push('\n');
    }
    let gain = r_load / (r_load + cfg.source_ohms);
    let emf: Vec<f64> = plan.stimuli.iter().map(|s| s.level_v / gain).collect();
    if !plan.stimuli.is_empty() {
        let expr: Vec<String> = plan
            .stimuli
            .iter()
            .zip(&emf)
            .map(|(s, e)| format!("{e:.9e}*sin({:.12e}*time)", std::f64::consts::TAU * s.f_hz))
            .collect();
        deck.push_str(&format!("BSTIM SRC 0 V={}\n", expr.join("+")));
        deck.push_str(&format!("RSRC SRC IN {:.6e}\n", cfg.source_ohms));
    }
    deck.push_str(&control(tstep, tstop, settle, &vectors));
    let (t, cols) = run_deck(&deck, &vectors, cfg.binary, cfg.timeout, cfg.cancel).map_err(err)?;
    let col = |net: &str| nets.iter().position(|n| n == net).map(|i| &cols[i]);
    let (tu, _) = uniform(&t, &cols[0], settle, tstep);
    let resample = |net: &str| -> Vec<f64> {
        col(net)
            .map(|c| uniform(&t, c, settle, tstep).1)
            .unwrap_or_default()
    };
    let vin = resample(super::synth::SHARED_INPUT);
    let in_amplitude_v: Vec<f64> = plan
        .stimuli
        .iter()
        .map(|s| sig(tone(&tu, &vin, s.f_hz).0))
        .collect();
    let mut results = Vec::new();
    for m in members {
        let p = resample(&m.primary);
        let q = m.quadrature.as_deref().map(resample);
        let c = crossings(&tu, &p);
        let f = freq_of(&c).unwrap_or(0.0);
        let (ap, php) = tone(&tu, &p, f.max(1e-9));
        let quad = q
            .as_ref()
            .map(|q| wrap_deg((tone(&tu, q, f.max(1e-9)).1 - php).to_degrees()));
        let quad_dev = match (quad, m.baseline.quadrature_deg) {
            (Some(a), Some(b)) => Some(wrap_deg(a - b)),
            _ => None,
        };
        let b = &m.baseline;
        let freq_dev = f / b.f_hz - 1.0;
        let amp_dev = ap / b.primary_v - 1.0;
        let target = plan.stimuli.iter().find(|s| s.target == m.id);
        let role = if plan.stimuli.is_empty() {
            "idle"
        } else if target.is_some() {
            "target"
        } else {
            "other"
        };
        let mut failures = Vec::new();
        if f <= 0.0 {
            failures.push("no oscillation".to_string());
        }
        // Crosstalk: what stimuli aimed elsewhere leave on its outputs.
        let mut crosstalk = None;
        for st in plan.stimuli.iter().filter(|s| s.target != m.id) {
            let mut leak = tone(&tu, &p, st.f_hz).0 / b.primary_v;
            if let (Some(q), Some(bq)) = (&q, b.quadrature_v) {
                leak = leak.max(tone(&tu, q, st.f_hz).0 / bq);
            }
            crosstalk = Some(crosstalk.map_or(leak, |c: f64| c.max(leak)));
        }
        if let Some(cx) = crosstalk
            && cx > tol.crosstalk_max
        {
            failures.push(format!(
                "crosstalk {:.2} % above {:.1} %",
                100.0 * cx,
                100.0 * tol.crosstalk_max
            ));
        }
        let (mut lock_err, mut spread, mut lock_phase, mut within) = (None, None, None, None);
        match role {
            "idle" => {
                if freq_dev.abs() > tol.idle_freq {
                    failures.push(format!(
                        "frequency {:+.4} % from the member alone (bound {:.3} %)",
                        100.0 * freq_dev,
                        100.0 * tol.idle_freq
                    ));
                }
                if amp_dev.abs() > tol.idle_amplitude {
                    failures.push(format!(
                        "amplitude {:+.2} % from the member alone (bound {:.1} %)",
                        100.0 * amp_dev,
                        100.0 * tol.idle_amplitude
                    ));
                }
                if let Some(d) = quad_dev
                    && d.abs() > tol.idle_quadrature_deg
                {
                    failures.push(format!("quadrature moved {d:+.2} deg"));
                }
            }
            "target" => {
                let st = target.expect("target role has a stimulus");
                let e = (f / st.f_hz - 1.0).abs();
                let (sp, ph) = phase_against(&c, st.f_hz);
                lock_err = Some(sig(e));
                spread = Some(sig(sp));
                lock_phase = Some(sig(ph));
                if e > tol.lock_freq || sp > tol.lock_phase_spread_deg {
                    failures.push(format!(
                        "not locked to its stimulus at {:.4} Hz (frequency error {:.4} %, phase \
                         spread {sp:.1} deg)",
                        st.f_hz,
                        100.0 * e
                    ));
                }
                let w = (st.f_hz / m.f_req_hz - 1.0).abs() <= m.tol
                    && (f / m.f_req_hz - 1.0).abs() <= m.tol;
                within = Some(w);
                if !w {
                    failures.push(format!(
                        "captured frequency {f:.4} Hz outside the record's {:.1} % of {:.4} Hz",
                        100.0 * m.tol,
                        m.f_req_hz
                    ));
                }
                if amp_dev.abs() > tol.amplitude_tol {
                    failures.push(format!(
                        "amplitude {:+.1} % beyond the {:.0} % bound",
                        100.0 * amp_dev,
                        100.0 * tol.amplitude_tol
                    ));
                }
                if let Some(d) = quad_dev
                    && d.abs() > tol.quadrature_deg
                {
                    failures.push(format!("quadrature moved {d:+.2} deg"));
                }
            }
            _ => {
                if freq_dev.abs() > tol.other_freq {
                    failures.push(format!(
                        "pulled {:+.4} % off its own frequency (bound {:.2} %)",
                        100.0 * freq_dev,
                        100.0 * tol.other_freq
                    ));
                }
                if amp_dev.abs() > tol.other_amplitude {
                    failures.push(format!(
                        "amplitude {:+.2} % (bound {:.0} %)",
                        100.0 * amp_dev,
                        100.0 * tol.other_amplitude
                    ));
                }
                if let Some(d) = quad_dev
                    && d.abs() > tol.quadrature_deg
                {
                    failures.push(format!("quadrature moved {d:+.2} deg"));
                }
            }
        }
        results.push(MemberResult {
            member: m.id.to_string(),
            role: role.into(),
            f_hz: sig(f),
            freq_dev: sig(freq_dev),
            amplitude_v: sig(ap),
            amplitude_dev: sig(amp_dev),
            quadrature_deg: quad.map(sig),
            quadrature_dev_deg: quad_dev.map(sig),
            lock_freq_err: lock_err,
            lock_phase_spread_deg: spread,
            lock_phase_deg: lock_phase,
            within_tolerance: within,
            crosstalk: crosstalk.map(sig),
            pass: failures.is_empty(),
            failures,
        });
    }
    Ok(Run {
        name: plan.name.clone(),
        kind: plan.kind.into(),
        stimuli: plan.stimuli.clone(),
        source_emf_v: emf.into_iter().map(sig).collect(),
        in_amplitude_v,
        simulated_s: sig(tstop),
        pass: results.iter().all(|r| r.pass),
        members: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_recovers_amplitude_and_phase() {
        let t: Vec<f64> = (0..20_000).map(|k| k as f64 * 1e-4).collect();
        let v: Vec<f64> = t
            .iter()
            .map(|t| {
                0.3 * (std::f64::consts::TAU * 13.0 * t + 0.4).cos()
                    + 0.01 * (std::f64::consts::TAU * 25.0 * t).sin()
            })
            .collect();
        let (a, ph) = tone(&t, &v, 13.0);
        assert!((a - 0.3).abs() < 1e-3, "{a}");
        assert!((ph - 0.4).abs() < 1e-2, "{ph}");
        let (b, _) = tone(&t, &v, 25.0);
        assert!((b - 0.01).abs() < 2e-4, "{b}");
    }

    #[test]
    fn a_locked_crossing_train_has_no_phase_spread() {
        let c: Vec<f64> = (0..30).map(|k| (k as f64 + 0.25) / 12.5).collect();
        let (sp, ph) = phase_against(&c, 12.5);
        assert!(sp < 1e-6 && (ph - 90.0).abs() < 1e-6, "{sp} {ph}");
        let drift: Vec<f64> = (0..30).map(|k| k as f64 / 12.6).collect();
        assert!(phase_against(&drift, 12.5).0 > 60.0);
        assert!((freq_of(&c).unwrap() - 12.5).abs() < 1e-9);
    }

    #[test]
    fn resampling_is_uniform_and_interpolates() {
        let t = [0.0, 0.1, 0.3, 0.6, 1.0];
        let v = [0.0, 1.0, 3.0, 6.0, 10.0];
        let (tu, vu) = uniform(&t, &v, 0.2, 0.2);
        assert_eq!(tu.len(), 5);
        for (a, b) in tu.iter().zip(&vu) {
            assert!((b - 10.0 * a).abs() < 1e-9);
        }
    }
}
