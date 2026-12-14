// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Oscilloscope-style waveforms of a record's PCB-equivalent netlist: an
//! ngspice transient over N periods after the start-up has settled, the
//! frequency and peak-to-peak voltages measured on the simulated trace, and
//! the traces resampled for the UI.
//!
//! These are SPICE waveforms of the continuous-time PCB equivalent, not
//! captures from the FPAA: the chip itself is only measured as a frequency.
//!
//! Netlists can come from other hosts (ingest), and SPICE decks can run
//! shell commands from `.control` blocks or read files with `.include`, so
//! the record's netlist is never run verbatim: only element lines and a
//! small allow-list of dot commands are kept, the analysis is replaced by
//! ours, and ngspice runs in a fresh private directory with a timeout and is
//! killed on expiry or shutdown.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use aarnn_fpaa_orchestrator::circuit::CircuitRecord;
use serde::Serialize;

/// Periods simulated before the window, so the limiter has settled (the
/// amplitude is flat to 0.1 % by about 15 periods).
pub const SETTLE_PERIODS: u32 = 20;
pub const DEFAULT_PERIODS: u32 = 10;
pub const MAX_PERIODS: u32 = 100;
pub const POINTS: usize = 2000;
const STEPS_PER_PERIOD: f64 = 400.0;
const MAX_NETLIST_BYTES: usize = 256 * 1024;
const MAX_LINES: usize = 4000;
const MAX_ROWS: usize = 2_000_000;

pub const REPRESENTATION: &str = "SPICE transient (ngspice) of the record's continuous-time PCB \
     equivalent, not a capture from the FPAA. The chip itself is only measured as a frequency \
     (behaviour.measured_hz); amplitude and distortion here are the PCB limiter's, not the chip's.";

#[derive(Debug, Clone, PartialEq)]
pub enum SpiceError {
    /// The record has no netlist.
    NoNetlist,
    /// The netlist contains something we will not run.
    Unsafe(String),
    Timeout(Duration),
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for SpiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoNetlist => write!(f, "the record has no SPICE netlist"),
            Self::Unsafe(why) => write!(f, "netlist refused: {why}"),
            Self::Timeout(t) => write!(f, "ngspice did not finish within {t:?} (killed)"),
            Self::Cancelled => write!(f, "cancelled (shutting down)"),
            Self::Failed(why) => write!(f, "simulation failed: {why}"),
        }
    }
}

const KEEP_DOT: [&str; 11] = [
    ".model", ".ic", ".nodeset", ".param", ".options", ".option", ".temp", ".subckt", ".ends",
    ".func", ".global",
];
const DROP_DOT: [&str; 21] = [
    ".tran",
    ".measure",
    ".meas",
    ".end",
    ".print",
    ".plot",
    ".save",
    ".four",
    ".op",
    ".ac",
    ".dc",
    ".probe",
    ".width",
    ".title",
    ".disto",
    ".noise",
    ".tf",
    ".sens",
    ".pz",
    ".sp",
    ".options_end",
];
/// Element letters we run: passive, sources, controlled sources, diodes,
/// transistors, switches, subcircuit calls. Not `A` (XSPICE code models
/// can read files).
const ELEMENTS: &str = "RCLKDEGFHVIBQJMXSWT";

/// Keep only safe element lines and allow-listed dot commands; error on
/// anything that could reach the shell or the file system.
pub fn sanitize(netlist: &str) -> Result<Vec<String>, String> {
    if netlist.len() > MAX_NETLIST_BYTES {
        return Err(format!("netlist larger than {MAX_NETLIST_BYTES} bytes"));
    }
    let mut out = Vec::new();
    let mut keep_continuation = false;
    let mut elements = 0usize;
    for (n, raw) in netlist.lines().enumerate() {
        if n >= MAX_LINES {
            return Err(format!("netlist longer than {MAX_LINES} lines"));
        }
        let line = raw.trim_end_matches('\r');
        if line
            .chars()
            .any(|c| !(c == '\t' || (' '..='~').contains(&c)))
        {
            return Err(format!(
                "line {}: non-printable or non-ASCII character",
                n + 1
            ));
        }
        let t = line.trim_start();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('*') {
            out.push(line.to_string());
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if lower.contains("file") || t.contains('"') || t.contains('`') {
            return Err(format!(
                "line {}: file references and quotes are not allowed",
                n + 1
            ));
        }
        if t.starts_with('+') {
            if keep_continuation {
                out.push(line.to_string());
            }
            continue;
        }
        if t.starts_with('.') {
            let cmd = lower.split_whitespace().next().unwrap_or("");
            if KEEP_DOT.contains(&cmd) {
                out.push(line.to_string());
                keep_continuation = true;
            } else if DROP_DOT.contains(&cmd) {
                keep_continuation = false;
            } else {
                return Err(format!("line {}: '{cmd}' is not allowed", n + 1));
            }
            continue;
        }
        let first = t.chars().next().unwrap_or(' ').to_ascii_uppercase();
        if !ELEMENTS.contains(first) {
            return Err(format!(
                "line {}: element type '{first}' is not allowed",
                n + 1
            ));
        }
        elements += 1;
        out.push(line.to_string());
        keep_continuation = true;
    }
    if elements == 0 {
        return Err("no circuit elements".into());
    }
    Ok(out)
}

fn valid_node(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The nets shown as traces: V1, V2, V3 when present, else the op-amp
/// outputs, else the first non-ground nets.
pub fn trace_nets(record: &CircuitRecord) -> Vec<String> {
    let Some(spice) = &record.spice else {
        return Vec::new();
    };
    // A combined board: each member's primary output.
    if let Some(members) = record
        .interwoven
        .as_ref()
        .and_then(|iw| iw.get("members"))
        .and_then(|m| m.as_array())
    {
        let mut nets: Vec<String> = members
            .iter()
            .filter_map(|m| m.pointer("/map/primary").and_then(|p| p.as_str()))
            .filter(|n| spice.nets.contains_key(*n) && valid_node(n))
            .map(str::to_string)
            .collect();
        if !nets.is_empty() {
            nets.truncate(4);
            return nets;
        }
    }
    let mut nets: Vec<String> = ["V1", "V2", "V3"]
        .iter()
        .filter(|n| spice.nets.contains_key(**n))
        .map(|n| n.to_string())
        .collect();
    if nets.is_empty() {
        for c in &spice.components {
            if c.kind.contains("op-amp")
                && let Some((_, n)) = c.pins.iter().find(|(p, _)| p == "OUT")
                && !nets.contains(n)
            {
                nets.push(n.clone());
            }
        }
    }
    if nets.is_empty() {
        nets = spice
            .nets
            .keys()
            .filter(|n| *n != "0")
            .take(3)
            .cloned()
            .collect();
    }
    nets.retain(|n| valid_node(n));
    nets.truncate(4);
    nets
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Expected {
    pub record_measured_hz: f64,
    pub record_uncertainty_hz: f64,
    pub spice_predicted_hz: Option<f64>,
    pub spice_ideal_hz: Option<f64>,
    pub spice_check_hz: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Waveforms {
    pub status: &'static str,
    pub source: &'static str,
    pub circuit: String,
    pub content_hash: String,
    pub substrate: String,
    pub periods: u32,
    pub settle_periods: u32,
    /// Time from the start of the window, seconds.
    pub t_s: Vec<f64>,
    /// Absolute simulation time of `t_s[0]`.
    pub t_offset_s: f64,
    pub traces: BTreeMap<String, Vec<f64>>,
    /// Frequency measured on the simulated trace (rising mean crossings).
    pub freq_hz: Option<f64>,
    pub freq_trace: Option<String>,
    pub vpp: BTreeMap<String, f64>,
    pub freq_error_vs_measured_pct: Option<f64>,
    pub freq_error_vs_predicted_pct: Option<f64>,
    pub expected: Expected,
    pub samples_simulated: usize,
    pub points: usize,
    pub tstep_s: f64,
    pub representation: &'static str,
    pub notes: Vec<String>,
}

static RUN: AtomicU64 = AtomicU64::new(0);

struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> std::io::Result<Self> {
        let n = RUN.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "ames-web-spice-{}-{n}-{nanos:08x}",
            std::process::id()
        ));
        // create_dir (not _all): fails if something already sits there.
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn round_sig(v: f64, digits: i32) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let mag = v.abs().log10().floor() as i32;
    let scale = 10f64.powi(digits - 1 - mag);
    (v * scale).round() / scale
}

/// Run the transient. Blocking: call from a worker thread.
pub fn simulate(
    record: &CircuitRecord,
    circuit: &str,
    content_hash: &str,
    binary: &str,
    periods: u32,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Waveforms, SpiceError> {
    let spice = record.spice.as_ref().ok_or(SpiceError::NoNetlist)?;
    let lines = sanitize(&spice.netlist).map_err(SpiceError::Unsafe)?;
    let nets = trace_nets(record);
    if nets.is_empty() {
        return Err(SpiceError::Unsafe("no plottable nets".into()));
    }
    let hz = [
        Some(spice.predicted_hz),
        Some(record.behaviour.measured_hz),
        Some(record.behaviour.requested_hz),
    ]
    .into_iter()
    .flatten()
    .find(|f| f.is_finite() && *f > 0.0)
    .ok_or_else(|| SpiceError::Failed("no positive frequency to scale the transient".into()))?;
    let periods = periods.clamp(1, MAX_PERIODS);
    let period = 1.0 / hz;
    let tstep = period / STEPS_PER_PERIOD;
    let tstart = period * f64::from(SETTLE_PERIODS);
    let tstop = tstart + period * f64::from(periods);
    let vectors: Vec<String> = nets.iter().map(|n| format!("v({n})")).collect();
    let mut deck = format!(
        "* AMES waveform deck for {}\n",
        circuit.replace(['\n', '\r'], " ")
    );
    for l in &lines {
        deck.push_str(l);
        deck.push('\n');
    }
    deck.push_str(&format!(
        ".control\nset wr_singlescale\nset wr_vecnames\noption numdgt=8\n\
         tran {tstep:.6e} {tstop:.6e} {tstart:.6e} {tstep:.6e} uic\n\
         wrdata out.dat {}\nquit\n.endc\n.end\n",
        vectors.join(" ")
    ));
    let (t, cols) = run_deck(&deck, &vectors, binary, timeout, cancel)?;
    Ok(build(
        record,
        circuit,
        content_hash,
        &nets,
        periods,
        tstep,
        &t,
        &cols,
    ))
}

/// Run a complete deck in a fresh private directory and return the time
/// axis and one column per vector. The deck must be built only from
/// [`sanitize`]d element lines plus our own analysis, and must end with a
/// `.control` block that writes `wrdata out.dat <vectors>`. ngspice runs
/// with `HOME` pointed at the private directory (no `~/.spiceinit`), is
/// killed on `timeout` or when `cancel` is set, and the directory is
/// removed afterwards. Blocking: call from a worker thread.
pub fn run_deck(
    deck: &str,
    vectors: &[String],
    binary: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(Vec<f64>, Vec<Vec<f64>>), SpiceError> {
    let work = WorkDir::new().map_err(|e| SpiceError::Failed(format!("work dir: {e}")))?;
    let deck_path = work.0.join("deck.cir");
    std::fs::write(&deck_path, deck).map_err(|e| SpiceError::Failed(format!("deck: {e}")))?;
    let log_path = work.0.join("ngspice.log");
    let log =
        std::fs::File::create(&log_path).map_err(|e| SpiceError::Failed(format!("log: {e}")))?;
    let log2 = log
        .try_clone()
        .map_err(|e| SpiceError::Failed(format!("log: {e}")))?;
    let mut child = Command::new(binary)
        .arg("-b")
        .arg("deck.cir")
        .current_dir(&work.0)
        // Keep the user's ~/.spiceinit out of the run.
        .env("HOME", &work.0)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .spawn()
        .map_err(|e| SpiceError::Failed(format!("cannot run {binary}: {e}")))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SpiceError::Cancelled);
                }
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SpiceError::Timeout(timeout));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SpiceError::Failed(format!("wait: {e}")));
            }
        }
    }
    let data = work.0.join("out.dat");
    parse_wrdata(&data, vectors).map_err(|e| {
        let tail = std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .join(" | ");
        SpiceError::Failed(format!("{e}; ngspice: {tail}"))
    })
}

fn parse_wrdata(path: &Path, vectors: &[String]) -> Result<(Vec<f64>, Vec<Vec<f64>>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("no output ({e})"))?;
    let mut lines = text.lines();
    let header: Vec<String> = lines
        .next()
        .ok_or("empty output")?
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if header.first().map(String::as_str) != Some("time") {
        return Err("unexpected wrdata header".into());
    }
    let idx: Vec<usize> = vectors
        .iter()
        .map(|v| {
            header
                .iter()
                .position(|h| *h == v.to_ascii_lowercase())
                .ok_or_else(|| format!("vector {v} missing"))
        })
        .collect::<Result<_, _>>()?;
    let mut t = Vec::new();
    let mut cols = vec![Vec::new(); vectors.len()];
    for line in lines {
        if t.len() >= MAX_ROWS {
            break;
        }
        let vals: Vec<f64> = line
            .split_whitespace()
            .map(|s| s.parse::<f64>())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("bad number: {e}"))?;
        if vals.len() < header.len() {
            continue;
        }
        t.push(vals[0]);
        for (k, &i) in idx.iter().enumerate() {
            cols[k].push(vals[i]);
        }
    }
    if t.len() < 8 {
        return Err(format!("only {} samples", t.len()));
    }
    Ok((t, cols))
}

/// Frequency from rising crossings of the trace's mean, linearly
/// interpolated.
pub fn measure_freq(t: &[f64], v: &[f64]) -> Option<f64> {
    if t.len() < 3 {
        return None;
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let mut crossings = Vec::new();
    for k in 1..v.len() {
        let (a, b) = (v[k - 1] - mean, v[k] - mean);
        if a < 0.0 && b >= 0.0 {
            let frac = a / (a - b);
            crossings.push(t[k - 1] + frac * (t[k] - t[k - 1]));
        }
    }
    if crossings.len() < 2 {
        return None;
    }
    let span = crossings[crossings.len() - 1] - crossings[0];
    (span > 0.0).then(|| (crossings.len() - 1) as f64 / span)
}

#[allow(clippy::too_many_arguments)]
fn build(
    record: &CircuitRecord,
    circuit: &str,
    content_hash: &str,
    nets: &[String],
    periods: u32,
    tstep: f64,
    t: &[f64],
    cols: &[Vec<f64>],
) -> Waveforms {
    let freq_trace = nets.first().cloned();
    let freq_hz = cols.first().and_then(|c| measure_freq(t, c));
    let mut vpp = BTreeMap::new();
    for (n, c) in nets.iter().zip(cols) {
        let (lo, hi) = c
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(*v), hi.max(*v))
            });
        vpp.insert(n.clone(), round_sig(hi - lo, 6));
    }
    // Uniform resampling (linear interpolation) for the UI.
    let (t0, t1) = (t[0], t[t.len() - 1]);
    let m = POINTS.min(t.len());
    let mut ts = Vec::with_capacity(m);
    let mut traces: BTreeMap<String, Vec<f64>> = nets
        .iter()
        .map(|n| (n.clone(), Vec::with_capacity(m)))
        .collect();
    let mut k = 0usize;
    for s in 0..m {
        let tt = t0 + (t1 - t0) * s as f64 / (m - 1).max(1) as f64;
        while k + 1 < t.len() - 1 && t[k + 1] < tt {
            k += 1;
        }
        let (ta, tb) = (t[k], t[(k + 1).min(t.len() - 1)]);
        let frac = if tb > ta {
            ((tt - ta) / (tb - ta)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ts.push(round_sig(tt - t0, 7).max(0.0));
        for (n, c) in nets.iter().zip(cols) {
            let (va, vb) = (c[k], c[(k + 1).min(c.len() - 1)]);
            traces
                .get_mut(n)
                .expect("trace exists")
                .push(round_sig(va + frac * (vb - va), 6));
        }
    }
    let spice = record.spice.as_ref();
    let measured = record.behaviour.measured_hz;
    let predicted = spice.map(|s| s.predicted_hz);
    let err = |reference: Option<f64>| match (freq_hz, reference) {
        (Some(f), Some(r)) if r > 0.0 => Some(round_sig(100.0 * (f / r - 1.0), 4)),
        _ => None,
    };
    let mut notes = vec![format!(
        "Transient from .ic with uic, step period/{STEPS_PER_PERIOD}; the first {SETTLE_PERIODS} \
         periods (start-up) are discarded and {periods} periods shown."
    )];
    notes.push(format!(
        "Resampled by linear interpolation from {} simulated samples to {m} points per trace; \
         frequency and Vpp are measured on the full-resolution data.",
        t.len()
    ));
    if record.substrate == aarnn_fpaa_orchestrator::circuit::Substrate::FpaaSimulated {
        notes.push(
            "This record comes from the simulated board: its measured_hz is a model value, \
             not a hardware measurement."
                .into(),
        );
    }
    Waveforms {
        status: "ready",
        source: "ngspice",
        circuit: circuit.to_string(),
        content_hash: content_hash.to_string(),
        substrate: crate::store::substrate_name(record.substrate).into(),
        periods,
        settle_periods: SETTLE_PERIODS,
        t_s: ts,
        t_offset_s: t0,
        traces,
        freq_hz: freq_hz.map(|f| round_sig(f, 8)),
        freq_trace,
        vpp,
        freq_error_vs_measured_pct: err(Some(measured)),
        freq_error_vs_predicted_pct: err(predicted),
        expected: Expected {
            record_measured_hz: measured,
            record_uncertainty_hz: record.behaviour.uncertainty_hz,
            spice_predicted_hz: predicted,
            spice_ideal_hz: spice.map(|s| s.ideal_hz),
            spice_check_hz: record.spice_check.as_ref().and_then(|c| c.simulated_hz),
        },
        samples_simulated: t.len(),
        points: m,
        tstep_s: tstep,
        representation: REPRESENTATION,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_keeps_elements_and_refuses_shell_and_files() {
        let ok = "* t\nR1 a b 1k\nC1 b 0 1n\n+ \n.ic v(a)=0\n.tran 1u 1m\n.measure tran x when v(a)=0\n.end\n";
        let kept = sanitize(ok).unwrap();
        assert!(kept.iter().any(|l| l.starts_with("R1")));
        assert!(kept.iter().any(|l| l.starts_with(".ic")));
        assert!(
            !kept
                .iter()
                .any(|l| l.starts_with(".tran") || l.starts_with(".end"))
        );
        for bad in [
            "R1 a b 1k\n.control\nshell rm -rf /\n.endc\n",
            "R1 a b 1k\n.include /etc/passwd\n",
            "R1 a b 1k\n.lib x\n",
            "A1 a b filesrc\n",
            "V1 a 0 PWL file=\"x\"\n",
            "R1 a b 1k\n.exec\n",
            "R1 a b `x`\n",
            "",
        ] {
            assert!(sanitize(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn frequency_from_crossings() {
        let t: Vec<f64> = (0..4000).map(|k| k as f64 * 1e-4).collect();
        let v: Vec<f64> = t
            .iter()
            .map(|t| (std::f64::consts::TAU * 7.5 * t).sin())
            .collect();
        let f = measure_freq(&t, &v).unwrap();
        assert!((f - 7.5).abs() < 1e-3, "{f}");
    }
}
