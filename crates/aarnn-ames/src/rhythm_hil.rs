// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Rhythm generators measured on a real Pi.Ka (AMES module `rhythm-hil`).
//!
//! The first hardware-in-the-loop phenotype AMES can measure end to end. A
//! decoded AN231E04 sine oscillator (aarnn-an231 `cam::SineOscillator`) is
//! driven through `pika serve` as a rhythm generator over biological
//! frequency bands. For each band:
//!
//! 1. one CAB clock is chosen that covers the whole band (`band`), so every
//!    later change is a capacitor-only update;
//! 2. a few *training* frequencies are tuned closed loop (measure, correct),
//!    which also teaches the service the oscillator's measured/model ratio;
//! 3. *held-out* frequencies, never used for training, are set open loop
//!    (`rhythm`, no measurement in the loop) and then measured;
//! 4. a burst of open-loop updates measures how fast a rhythm can be moved.
//!
//! Verdicts are kept separate, as everywhere in AMES:
//! - functional equivalence: the rhythm *frequency* on held-out targets is
//!   within tolerance (default 2 %) and closed loop reaches 0.2 %;
//! - biological fidelity: NOT established by this experiment. A sinusoid
//!   reproduces a rhythm's frequency only; waveform, phase response,
//!   burst structure and the spiking mechanism of a biological rhythm
//!   generator are not compared.
//!
//! Every number in the report is MEASURED on the board named in `target`.

use std::time::{Duration, Instant};

use aarnn_an231::client::{ClientError, PikaClient};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AmesError, Result};

/// A frequency band a rhythm generator should cover.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RhythmBand {
    pub name: String,
    pub lo_hz: f64,
    pub hi_hz: f64,
    /// Where the band comes from.
    pub source: String,
}

impl RhythmBand {
    /// `name:lo:hi`, for example `gamma:30:80`.
    pub fn parse(spec: &str) -> Result<Self> {
        let parts: Vec<&str> = spec.split(':').collect();
        let num = |s: &str| {
            s.parse::<f64>()
                .map_err(|_| AmesError::invalid(format!("band {spec}: {s} is not a number")))
        };
        match parts.as_slice() {
            [name, lo, hi] => {
                let (lo, hi) = (num(lo)?, num(hi)?);
                if !(lo > 0.0 && hi > lo && hi.is_finite()) {
                    return Err(AmesError::invalid(format!("band {spec}: need 0 < lo < hi")));
                }
                Ok(Self {
                    name: name.to_string(),
                    lo_hz: lo,
                    hi_hz: hi,
                    source: "command line".into(),
                })
            }
            _ => Err(AmesError::invalid(format!(
                "band {spec}: expected name:lo_hz:hi_hz"
            ))),
        }
    }
}

/// The conventional EEG frequency bands.
pub fn default_bands() -> Vec<RhythmBand> {
    [
        ("delta", 1.0, 4.0),
        ("theta", 4.0, 8.0),
        ("alpha", 8.0, 13.0),
        ("beta", 13.0, 30.0),
        ("gamma", 30.0, 80.0),
    ]
    .into_iter()
    .map(|(name, lo, hi)| RhythmBand {
        name: name.into(),
        lo_hz: lo,
        hi_hz: hi,
        source: "conventional EEG band".into(),
    })
    .collect()
}

/// What the experiment needs from a board (`pika serve` in practice; a
/// model in tests).
pub trait RhythmBoard {
    fn describe(&self) -> String;
    /// One clock covering `lo..=hi`; returns the CAB clock in Hz and
    /// whether it changed.
    fn band(&mut self, chip: usize, cab: u8, lo: f64, hi: f64) -> Result<(f64, bool)>;
    /// Open-loop move; returns the service's report.
    fn rhythm(&mut self, chip: usize, cab: u8, freq: f64) -> Result<Value>;
    /// Closed-loop tune keeping the clock; returns the passes.
    fn tune(&mut self, chip: usize, cab: u8, freq: f64, tolerance: f64) -> Result<Vec<Value>>;
    fn measure(&mut self, chip: usize, expected_hz: f64) -> Result<f64>;
    /// Put the board back as it was before the experiment, if possible.
    fn restore(&mut self) -> Result<()>;
}

/// `pika serve`, through aarnn-an231's client.
pub struct PikaServeBoard {
    pub addr: String,
    client: PikaClient,
    /// Design file (a path on the board's host) re-programmed by `restore`.
    pub restore_file: Option<String>,
}

impl PikaServeBoard {
    pub fn new(addr: &str, restore_file: Option<String>) -> Self {
        Self {
            addr: addr.to_string(),
            // Closed-loop tuning at 1 Hz measures for several seconds per pass.
            client: PikaClient::new(addr, Duration::from_secs(90)),
            restore_file,
        }
    }
}

fn hw(e: ClientError) -> AmesError {
    AmesError::Hardware(e.to_string())
}

impl RhythmBoard for PikaServeBoard {
    fn describe(&self) -> String {
        format!("pika serve at {}", self.addr)
    }

    fn band(&mut self, chip: usize, cab: u8, lo: f64, hi: f64) -> Result<(f64, bool)> {
        let r = self.client.band(chip, cab, lo, hi).map_err(hw)?;
        let clock = r.get("clock_hz").and_then(Value::as_f64);
        let changed = r.get("clock_changed").and_then(Value::as_bool);
        match (clock, changed) {
            (Some(c), Some(ch)) => Ok((c, ch)),
            _ => Err(AmesError::Hardware(format!("unexpected band reply {r}"))),
        }
    }

    fn rhythm(&mut self, chip: usize, cab: u8, freq: f64) -> Result<Value> {
        self.client.rhythm(chip, cab, freq).map_err(hw)
    }

    fn tune(&mut self, chip: usize, cab: u8, freq: f64, tolerance: f64) -> Result<Vec<Value>> {
        let r = self
            .client
            .tune(chip, cab, freq, false, tolerance)
            .map_err(hw)?;
        r.as_array()
            .cloned()
            .ok_or_else(|| AmesError::Hardware(format!("unexpected tune reply {r}")))
    }

    fn measure(&mut self, chip: usize, expected_hz: f64) -> Result<f64> {
        self.client.measure(chip, expected_hz).map_err(hw)
    }

    fn restore(&mut self) -> Result<()> {
        if let Some(file) = &self.restore_file {
            self.client
                .request(&serde_json::json!({"op": "program", "file": file}))
                .map_err(hw)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TunedPoint {
    pub target_hz: f64,
    pub measured_hz: f64,
    pub error: f64,
    pub passes: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenLoopPoint {
    pub target_hz: f64,
    /// The service's expectation (model x learned correction).
    pub expected_hz: f64,
    pub measured_hz: f64,
    pub error: f64,
    pub gain: f64,
    pub sent_bytes: u64,
    /// Bus write plus status check on the board host.
    pub write_us: f64,
    /// Request to reply, as seen by this client.
    pub round_trip_us: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BurstStats {
    pub updates: usize,
    pub write_us_median: f64,
    pub write_us_p95: f64,
    pub round_trip_us_median: f64,
    pub round_trip_us_p95: f64,
    /// Updates per second this client sustained.
    pub rate_hz: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BandResult {
    pub band: RhythmBand,
    pub clock_hz: f64,
    pub clock_changed: bool,
    pub train: Vec<TunedPoint>,
    pub heldout: Vec<OpenLoopPoint>,
    pub burst: Option<BurstStats>,
    pub max_train_error: f64,
    pub max_heldout_error: f64,
    pub functional_pass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RhythmReport {
    pub schema: u32,
    pub target: String,
    pub measured: bool,
    pub chip: usize,
    pub cab: u8,
    pub open_loop_tolerance: f64,
    pub closed_loop_tolerance: f64,
    pub bands: Vec<BandResult>,
    pub functional_verdict: String,
    pub fidelity_verdict: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RhythmConfig {
    pub chip: usize,
    pub cab: u8,
    pub bands: Vec<RhythmBand>,
    pub open_loop_tolerance: f64,
    pub closed_loop_tolerance: f64,
    /// Positions (0..1 on a log scale across the band) tuned closed loop.
    pub train_at: Vec<f64>,
    /// Positions set open loop and scored; none equals a training one.
    pub heldout_at: Vec<f64>,
    pub burst_updates: usize,
}

impl Default for RhythmConfig {
    fn default() -> Self {
        Self {
            chip: 0,
            cab: 1,
            bands: default_bands(),
            open_loop_tolerance: 0.02,
            closed_loop_tolerance: 0.002,
            train_at: vec![0.15, 0.5, 0.85],
            heldout_at: vec![0.02, 0.33, 0.67, 0.98],
            burst_updates: 200,
        }
    }
}

fn log_point(band: &RhythmBand, at: f64) -> f64 {
    (band.lo_hz.ln() + at.clamp(0.0, 1.0) * (band.hi_hz.ln() - band.lo_hz.ln())).exp()
}

fn quantile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn num(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn run_band(
    board: &mut dyn RhythmBoard,
    cfg: &RhythmConfig,
    band: &RhythmBand,
    log: &mut dyn FnMut(&str),
) -> Result<BandResult> {
    let (chip, cab) = (cfg.chip, cfg.cab);
    let (clock_hz, clock_changed) = board.band(chip, cab, band.lo_hz, band.hi_hz)?;
    log(&format!(
        "{}: {}-{} Hz on a {clock_hz:.1} Hz CAB clock",
        band.name, band.lo_hz, band.hi_hz
    ));
    let mut train = Vec::new();
    for &at in &cfg.train_at {
        let f = log_point(band, at);
        let passes = board.tune(chip, cab, f, cfg.closed_loop_tolerance)?;
        let last = passes
            .last()
            .ok_or_else(|| AmesError::Hardware("tune returned no passes".into()))?;
        let measured = num(last, "measured_hz");
        train.push(TunedPoint {
            target_hz: f,
            measured_hz: measured,
            error: (measured - f) / f,
            passes: passes.len(),
        });
        log(&format!(
            "  train {f:.3} Hz -> {measured:.4} Hz in {} pass(es)",
            passes.len()
        ));
    }
    let mut heldout = Vec::new();
    for &at in &cfg.heldout_at {
        let f = log_point(band, at);
        let t = Instant::now();
        let r = board.rhythm(chip, cab, f)?;
        let round_trip_us = t.elapsed().as_secs_f64() * 1e6;
        // The new capacitors act within microseconds; let one period (at
        // most 0.3 s) pass so the measurement holds only the new rhythm.
        std::thread::sleep(Duration::from_secs_f64((1.0 / f).min(0.3)));
        let measured = board.measure(chip, f)?;
        let point = OpenLoopPoint {
            target_hz: f,
            expected_hz: num(&r, "expected_hz"),
            measured_hz: measured,
            error: (measured - f) / f,
            gain: num(&r, "gain"),
            sent_bytes: r.get("sent_bytes").and_then(Value::as_u64).unwrap_or(0),
            write_us: num(&r, "write_us"),
            round_trip_us,
        };
        log(&format!(
            "  held-out {f:.3} Hz open loop -> {measured:.4} Hz ({:+.2} %)",
            point.error * 100.0
        ));
        heldout.push(point);
    }
    let burst = if cfg.burst_updates > 0 && heldout.len() >= 2 {
        // Alternate between two held-out targets so every update writes.
        let (a, b) = (heldout[0].target_hz, heldout[1].target_hz);
        let mut writes = Vec::new();
        let mut trips = Vec::new();
        let start = Instant::now();
        for i in 0..cfg.burst_updates {
            let t = Instant::now();
            let r = board.rhythm(chip, cab, if i % 2 == 0 { a } else { b })?;
            trips.push(t.elapsed().as_secs_f64() * 1e6);
            let w = num(&r, "write_us");
            if w > 0.0 {
                writes.push(w);
            }
        }
        let secs = start.elapsed().as_secs_f64();
        Some(BurstStats {
            updates: cfg.burst_updates,
            write_us_median: quantile(&writes, 0.5),
            write_us_p95: quantile(&writes, 0.95),
            round_trip_us_median: quantile(&trips, 0.5),
            round_trip_us_p95: quantile(&trips, 0.95),
            rate_hz: cfg.burst_updates as f64 / secs.max(1e-9),
        })
    } else {
        None
    };
    let max_abs = |v: &mut dyn Iterator<Item = f64>| v.map(f64::abs).fold(0.0, f64::max);
    let max_train_error = max_abs(&mut train.iter().map(|p| p.error));
    let max_heldout_error = max_abs(&mut heldout.iter().map(|p| p.error));
    let all_measured =
        heldout.iter().all(|p| p.measured_hz > 0.0) && train.iter().all(|p| p.measured_hz > 0.0);
    Ok(BandResult {
        band: band.clone(),
        clock_hz,
        clock_changed,
        functional_pass: all_measured
            && max_heldout_error <= cfg.open_loop_tolerance
            && max_train_error <= cfg.closed_loop_tolerance,
        train,
        heldout,
        burst,
        max_train_error,
        max_heldout_error,
    })
}

/// Run the experiment band by band, restoring the board afterwards (also
/// after a failure, when it can).
pub fn run(
    board: &mut dyn RhythmBoard,
    cfg: &RhythmConfig,
    log: &mut dyn FnMut(&str),
) -> Result<RhythmReport> {
    if cfg
        .heldout_at
        .iter()
        .any(|h| cfg.train_at.iter().any(|t| (h - t).abs() < 1e-9))
    {
        return Err(AmesError::invalid(
            "held-out positions must differ from training positions",
        ));
    }
    let mut bands = Vec::new();
    let mut failure = None;
    for band in &cfg.bands {
        match run_band(board, cfg, band, log) {
            Ok(b) => bands.push(b),
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    let restored = board.restore();
    if let Some(e) = failure {
        return Err(e);
    }
    restored?;
    let passed = bands.iter().filter(|b| b.functional_pass).count();
    let functional_verdict = format!(
        "{passed}/{} bands PASS functional equivalence of rhythm frequency (held-out open loop \
         within {:.1} %, closed loop within {:.2} %)",
        bands.len(),
        cfg.open_loop_tolerance * 100.0,
        cfg.closed_loop_tolerance * 100.0
    );
    Ok(RhythmReport {
        schema: 1,
        target: board.describe(),
        measured: true,
        chip: cfg.chip,
        cab: cfg.cab,
        open_loop_tolerance: cfg.open_loop_tolerance,
        closed_loop_tolerance: cfg.closed_loop_tolerance,
        bands,
        functional_verdict,
        fidelity_verdict: "NOT ESTABLISHED: a sine oscillator reproduces a rhythm's frequency \
                           only; waveform, phase response, burst structure and spiking mechanism \
                           were not compared"
            .into(),
        notes: vec![
            "Every figure is MEASURED on the named board (GPIO-sampled IO5P of the chip)".into(),
            "Held-out frequencies were never tuned closed loop; their accuracy is the model's \
             after the correction the service learned from the training frequencies"
                .into(),
            "The CAB clock is chip-wide: one chip serves one band at a time".into(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A board whose oscillator runs `bias` fast for whatever it is told, and
    /// whose service learns that bias from closed-loop tunes (as
    /// `pika serve` does).
    struct ModelBoard {
        bias: f64,
        gain: f64,
        freq: f64,
        restored: bool,
    }

    impl RhythmBoard for ModelBoard {
        fn describe(&self) -> String {
            "model".into()
        }
        fn band(&mut self, _: usize, _: u8, lo: f64, hi: f64) -> Result<(f64, bool)> {
            Ok((8.0 * hi * 1.5 + lo * 0.0, true))
        }
        fn rhythm(&mut self, _: usize, _: u8, freq: f64) -> Result<Value> {
            let aim = freq / self.gain;
            self.freq = aim * (1.0 + self.bias);
            Ok(
                json!({"expected_hz": aim * self.gain, "gain": self.gain, "sent_bytes": 16, "write_us": 30.0}),
            )
        }
        fn tune(&mut self, _: usize, _: u8, freq: f64, tol: f64) -> Result<Vec<Value>> {
            let mut aim = freq / self.gain;
            let mut passes = Vec::new();
            for _ in 0..3 {
                let measured = aim * (1.0 + self.bias);
                self.gain = (self.gain + measured / aim) / 2.0;
                passes.push(json!({"measured_hz": measured}));
                if ((measured - freq) / freq).abs() <= tol {
                    break;
                }
                aim *= freq / measured;
            }
            Ok(passes)
        }
        fn measure(&mut self, _: usize, _: f64) -> Result<f64> {
            Ok(self.freq)
        }
        fn restore(&mut self) -> Result<()> {
            self.restored = true;
            Ok(())
        }
    }

    fn quick() -> RhythmConfig {
        RhythmConfig {
            bands: vec![RhythmBand::parse("gamma:30:80").unwrap()],
            burst_updates: 10,
            ..RhythmConfig::default()
        }
    }

    #[test]
    fn learned_correction_makes_held_out_open_loop_pass() {
        let mut board = ModelBoard {
            bias: 0.012,
            gain: 1.0,
            freq: 0.0,
            restored: false,
        };
        let rep = run(&mut board, &quick(), &mut |_| {}).unwrap();
        let band = &rep.bands[0];
        assert!(band.functional_pass, "{band:?}");
        assert!(band.max_heldout_error < 0.01, "{band:?}");
        assert_eq!(band.heldout.len(), 4);
        assert!(band.burst.as_ref().unwrap().updates == 10);
        assert!(board.restored);
        assert!(rep.fidelity_verdict.starts_with("NOT ESTABLISHED"));
        // Held-out targets are not training targets.
        for h in &band.heldout {
            assert!(
                band.train
                    .iter()
                    .all(|t| (t.target_hz - h.target_hz).abs() > 1e-6)
            );
        }
    }

    #[test]
    fn without_learning_a_large_bias_fails_the_band() {
        let mut board = ModelBoard {
            bias: 0.05,
            gain: 1.0,
            freq: 0.0,
            restored: false,
        };
        let mut cfg = quick();
        cfg.train_at.clear();
        let rep = run(&mut board, &cfg, &mut |_| {}).unwrap();
        assert!(!rep.bands[0].functional_pass);
        assert!(rep.functional_verdict.starts_with("0/1"));
    }

    #[test]
    fn bands_parse_and_reject_nonsense() {
        let b = RhythmBand::parse("theta:4:8").unwrap();
        assert_eq!((b.lo_hz, b.hi_hz), (4.0, 8.0));
        assert!(RhythmBand::parse("theta:8:4").is_err());
        assert!(RhythmBand::parse("theta:4").is_err());
        assert!(RhythmBand::parse("x:a:8").is_err());
        assert_eq!(default_bands().len(), 5);
        let cfg = RhythmConfig {
            heldout_at: vec![0.5],
            ..quick()
        };
        let mut board = ModelBoard {
            bias: 0.0,
            gain: 1.0,
            freq: 0.0,
            restored: false,
        };
        assert!(run(&mut board, &cfg, &mut |_| {}).is_err());
    }
}
