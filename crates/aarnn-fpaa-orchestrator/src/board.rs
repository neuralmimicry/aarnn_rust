// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The FPAA as the orchestrator sees it: readiness, a rhythm write and a
//! frequency measurement. `PikaServeBoard` talks to the real Pi.Ka through
//! `pika serve`; `SimulatedBoard` reproduces the measured behaviour
//! (calibration error, measurement noise, drift, occasional rejected
//! updates) for tests and for running without hardware.

use std::collections::BTreeSet;
use std::time::Duration;

use aarnn_an231::client::{ClientError, PikaClient};
use aarnn_an231::routing::Io5Pin;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::catalogue::{FPAA_MEASURE_SD_FRACTION, FPAA_RHYTHM_WRITE_US};
use crate::rng::Rng;

/// One oscillator: a CAB on a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FpaaSlot {
    pub chip: usize,
    pub cab: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardStatus {
    /// Configured, clocked and out of reset.
    pub ready: bool,
    /// The service's record says an update was rejected and not yet healed.
    pub needs_heal: bool,
    /// Fingerprint of the primary configuration, when known.
    pub primary: Option<String>,
}

impl BoardStatus {
    pub fn usable(&self) -> Result<(), String> {
        if !self.ready {
            Err("board not ready (chips not configured or not clocked)".into())
        } else if self.needs_heal {
            Err("board needs a heal (an update was rejected)".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RhythmApplied {
    pub requested_hz: f64,
    /// The board's own prediction (model plus learned correction).
    pub expected_hz: f64,
    pub write_us: Option<f64>,
    /// The oscillator configuration now in the CAB, when the board reports
    /// it (`pika serve` with the clock fields, or the simulated board).
    pub config: Option<CabConfig>,
}

/// A CAB oscillator's full configuration: with the board's primary design
/// this reproduces the circuit on the FPAA, and it is what the circuit log
/// turns into a netlist.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CabConfig {
    /// Capacitor codes of the CAB's oscillator block (bank A bytes 0-7):
    /// integrator halves 0+1 and 4+5, coupling 3 and 6, amplitude 2 and 7.
    pub caps: [u8; 8],
    /// System prescaler code (bank 00 byte 9), when known.
    pub sys_code: Option<u8>,
    /// Clock0 divisor code (bank 00 byte 7), when known.
    pub clock0_code: Option<u8>,
    /// The CAB clock the codes give, when known.
    pub f_cab_hz: Option<f64>,
}

/// A frequency measured on a chip's output.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub hz: f64,
    /// One standard deviation.
    pub uncertainty_hz: f64,
    /// How old the measurement already was when it reached the
    /// orchestrator, in milliseconds: zero for a board on this host, the
    /// network transport time (rounded up) for a remote one. The
    /// orchestrator adds it to the command's `staleness_ticks`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub age_ms: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// A slot a board offers, with its preference rank (lower is preferred:
/// a board on this host before a remote one, then the lowest round trip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotOffer {
    pub slot: FpaaSlot,
    pub rank: u32,
    /// The IO5 pin the slot is measured on (`None`: the chip's only
    /// measured output, IO5P). Slots on different pins of one chip are
    /// measured apart, so each can carry its own rhythm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

/// Where a chip the orchestrator addresses physically is. A pool numbers
/// the chips of all its boards globally; this maps one back to its board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipLocation {
    pub board_id: String,
    pub host: String,
    /// The gateway URL for a remote board.
    pub endpoint: Option<String>,
    /// The chip's index on its own board.
    pub local_chip: usize,
    pub hardware: bool,
    /// Fingerprint of the board's primary design, when known.
    pub primary: Option<String>,
    pub description: String,
}

/// One board as seen from this node, for demand reports and placement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardLink {
    pub board_id: String,
    pub host: String,
    pub endpoint: Option<String>,
    /// The board is on this node's host.
    pub same_host: bool,
    /// Smoothed round trip to the board's gateway (None for a local board
    /// or before the first probe).
    pub rtt_ms: Option<f64>,
    pub usable: bool,
    pub hardware: bool,
    pub slots: usize,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum BoardError {
    #[error("board unreachable: {0}")]
    Unreachable(String),
    #[error("board refused: {0}")]
    Refused(String),
    #[error("board does not support {0} (older pika serve)")]
    Unsupported(String),
    #[error("board protocol error: {0}")]
    Protocol(String),
}

/// What the orchestrator needs from an FPAA board. Implementations are
/// used from one worker thread; calls may block (a measurement takes
/// about six periods of the signal).
pub trait FpaaBoard: Send {
    fn status(&mut self) -> Result<BoardStatus, BoardError>;
    /// Make `slot` able to reach `lo_hz..=hi_hz` with fast updates. Called
    /// once per slot before its first rhythm.
    fn prepare(&mut self, slot: FpaaSlot, lo_hz: f64, hi_hz: f64) -> Result<(), BoardError>;
    fn set_rhythm(&mut self, slot: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError>;
    /// Measure `slot`'s oscillator on the output it is routed to (a chip
    /// has one measured output with Okika `4osc`, two with the two-slot
    /// primary).
    fn measure(&mut self, slot: FpaaSlot, expected_hz: f64) -> Result<Measurement, BoardError>;
    fn describe(&self) -> String;
    /// True for a physical FPAA; circuits on a simulated board are logged
    /// as simulated, never as hardware.
    fn is_hardware(&self) -> bool {
        false
    }
    /// The orchestrator no longer uses `slot` (a remote board gives its
    /// lease back so another node can take it). Best effort; never fails.
    fn release(&mut self, _slot: FpaaSlot) {}
    /// The slots the board now offers, when that changed since the last
    /// call (`None`: unchanged, or a board with a fixed configuration).
    fn inventory(&mut self) -> Option<Vec<SlotOffer>> {
        None
    }
    /// Where `chip` is (`None`: this board itself, unnumbered).
    fn locate(&self, _chip: usize) -> Option<ChipLocation> {
        None
    }
    /// The boards behind this one, with locality and round trip.
    fn links(&self) -> Vec<BoardLink> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Simulated board
// ---------------------------------------------------------------------------

/// Settings for [`SimulatedBoard`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulatedBoardConfig {
    pub seed: u64,
    pub chips: usize,
    /// Standard deviation of each chip's fixed open-loop error.
    pub chip_bias_sd: f64,
    /// Standard deviation of one measurement.
    pub measure_sd: f64,
    /// Random-walk step of the oscillator per measurement (temperature).
    pub drift_sd: f64,
    /// Chance that an update is rejected (the stall seen on prescaled
    /// clocks).
    pub reject_probability: f64,
    pub ready: bool,
    pub reach_hz: (f64, f64),
}

impl Default for SimulatedBoardConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            chips: 4,
            chip_bias_sd: 0.0035,
            measure_sd: FPAA_MEASURE_SD_FRACTION,
            drift_sd: 0.0003,
            reject_probability: 0.01,
            ready: true,
            reach_hz: (0.5, 120.0),
        }
    }
}

pub struct SimulatedBoard {
    cfg: SimulatedBoardConfig,
    rng: Rng,
    bias: Vec<f64>,
    drift: Vec<f64>,
    /// Frequency each slot's oscillator is producing (absent until set).
    running: std::collections::BTreeMap<FpaaSlot, f64>,
    prepared: BTreeSet<FpaaSlot>,
    /// Clock pair (prescaler, Clock0, f_CAB) chosen for each slot's band.
    clocks: std::collections::BTreeMap<FpaaSlot, (u8, u8, f64)>,
    needs_heal: bool,
    pub writes: u64,
    pub rejections: u64,
    pub measurements: u64,
}

impl SimulatedBoard {
    pub fn new(cfg: SimulatedBoardConfig) -> Self {
        let mut rng = Rng::derive(cfg.seed, 0xB0A2D);
        let bias = (0..cfg.chips)
            .map(|_| cfg.chip_bias_sd * rng.normal())
            .collect();
        Self {
            bias,
            drift: vec![0.0; cfg.chips],
            running: std::collections::BTreeMap::new(),
            prepared: BTreeSet::new(),
            clocks: std::collections::BTreeMap::new(),
            needs_heal: false,
            rng,
            cfg,
            writes: 0,
            rejections: 0,
            measurements: 0,
        }
    }

    /// The frequency the chip's lowest running slot is producing, for
    /// tests.
    pub fn true_hz(&self, chip: usize) -> Option<f64> {
        self.running
            .iter()
            .find(|(s, _)| s.chip == chip)
            .map(|(_, hz)| *hz)
    }

    /// The frequency `slot` is producing, for tests.
    pub fn true_slot_hz(&self, slot: FpaaSlot) -> Option<f64> {
        self.running.get(&slot).copied()
    }

    pub fn set_ready(&mut self, ready: bool) {
        self.cfg.ready = ready;
    }

    pub fn set_needs_heal(&mut self, needs_heal: bool) {
        self.needs_heal = needs_heal;
    }

    fn check_chip(&self, chip: usize) -> Result<(), BoardError> {
        if chip >= self.cfg.chips {
            return Err(BoardError::Refused(format!("no chip {chip}")));
        }
        if !self.cfg.ready {
            return Err(BoardError::Refused("board not ready".into()));
        }
        Ok(())
    }
}

impl FpaaBoard for SimulatedBoard {
    fn status(&mut self) -> Result<BoardStatus, BoardError> {
        Ok(BoardStatus {
            ready: self.cfg.ready,
            needs_heal: self.needs_heal,
            primary: Some("simulated".into()),
        })
    }

    fn prepare(&mut self, slot: FpaaSlot, lo_hz: f64, hi_hz: f64) -> Result<(), BoardError> {
        self.check_chip(slot.chip)?;
        if lo_hz < self.cfg.reach_hz.0 || hi_hz > self.cfg.reach_hz.1 || lo_hz > hi_hz {
            return Err(BoardError::Refused(format!(
                "band {lo_hz}..{hi_hz} Hz outside {:?}",
                self.cfg.reach_hz
            )));
        }
        self.prepared.insert(slot);
        if let Some(c) =
            aarnn_an231::cam::band_clocks(lo_hz.max(0.5), hi_hz, aarnn_an231::cam::PIKA_ACLK_HZ)
        {
            self.clocks.insert(slot, c);
        }
        Ok(())
    }

    fn set_rhythm(&mut self, slot: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError> {
        self.check_chip(slot.chip)?;
        if self.needs_heal {
            return Err(BoardError::Refused("needs heal".into()));
        }
        if !self.prepared.contains(&slot) {
            return Err(BoardError::Refused("slot has no band".into()));
        }
        if !(hz.is_finite() && hz >= self.cfg.reach_hz.0 && hz <= self.cfg.reach_hz.1) {
            return Err(BoardError::Refused(format!("{hz} Hz outside the band")));
        }
        self.writes += 1;
        if self.rng.next_f64() < self.cfg.reject_probability {
            // The real service heals and retries once; a deterministic
            // rejection surfaces as an error and the chip keeps its old
            // frequency.
            self.rejections += 1;
            return Err(BoardError::Refused(
                "update rejected (chips left mid-frame); healed, codes avoided".into(),
            ));
        }
        let actual = hz * (1.0 + self.bias[slot.chip] + self.drift[slot.chip]);
        self.running.insert(slot, actual);
        Ok(RhythmApplied {
            requested_hz: hz,
            expected_hz: hz,
            write_us: Some(FPAA_RHYTHM_WRITE_US * (1.0 + 0.2 * self.rng.normal()).max(0.5)),
            config: self
                .clocks
                .get(&slot)
                .and_then(|&clocks| simulated_config(hz, clocks)),
        })
    }

    fn measure(&mut self, slot: FpaaSlot, expected_hz: f64) -> Result<Measurement, BoardError> {
        let chip = slot.chip;
        self.check_chip(chip)?;
        let _ = expected_hz;
        let Some(&base) = self.running.get(&slot) else {
            return Err(BoardError::Refused(format!(
                "chip {chip} CAB {} output is idle",
                slot.cab
            )));
        };
        self.measurements += 1;
        // Slow drift moves the oscillator itself.
        let step = self.cfg.drift_sd * self.rng.normal();
        self.drift[chip] += step;
        let actual = base * (1.0 + step);
        self.running.insert(slot, actual);
        let hz = actual * (1.0 + self.cfg.measure_sd * self.rng.normal());
        Ok(Measurement {
            hz,
            uncertainty_hz: self.cfg.measure_sd * actual,
            age_ms: 0.0,
        })
    }

    fn describe(&self) -> String {
        format!(
            "simulated board ({} chips, seed {}, bias sd {:.2} %, measure sd {:.2} %)",
            self.cfg.chips,
            self.cfg.seed,
            100.0 * self.cfg.chip_bias_sd,
            100.0 * self.cfg.measure_sd
        )
    }
}

// ---------------------------------------------------------------------------
// pika serve
// ---------------------------------------------------------------------------

/// The real Pi.Ka through `pika serve` (crates/aarnn-an231). Only status,
/// band, rhythm and measure requests are sent: no programming, no heal,
/// no routing or clock pokes beyond the service's own `band` operation.
/// A slot is measured by its CAB: the service reads the pin its record
/// routes that CAB to and names it in the reply.
pub struct PikaServeBoard {
    client: PikaClient,
    addr: String,
    /// Allow `band` requests (they set the CAB clock through the service's
    /// sanctioned `set_band`). Without it, rhythms must fit the clock the
    /// chip already has.
    allow_band: bool,
    prepared: BTreeSet<FpaaSlot>,
}

impl PikaServeBoard {
    pub fn new(addr: &str, timeout: Duration, allow_band: bool) -> Self {
        Self {
            client: PikaClient::new(addr, timeout),
            addr: addr.to_string(),
            allow_band,
            prepared: BTreeSet::new(),
        }
    }
}

pub(crate) fn map_client(op: &str, e: ClientError) -> BoardError {
    match e {
        ClientError::Io { .. } => BoardError::Unreachable(e.to_string()),
        ClientError::Protocol(p) => BoardError::Protocol(p),
        ClientError::Refused(msg) => {
            if msg.contains("unknown variant") {
                BoardError::Unsupported(op.to_string())
            } else {
                BoardError::Refused(msg)
            }
        }
    }
}

/// Status reply of `pika serve` (PR #69 and later).
pub fn parse_status(v: &Value) -> Result<BoardStatus, BoardError> {
    let ready = v
        .get("ready")
        .and_then(Value::as_bool)
        .ok_or_else(|| BoardError::Protocol(format!("status without ready: {v}")))?;
    Ok(BoardStatus {
        ready,
        needs_heal: v
            .get("needs_heal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        primary: v.get("primary").and_then(Value::as_str).map(str::to_string),
    })
}

/// The codes the real service would choose, from the oscillator model and
/// the clock pair covering the band: the simulated board's stand-in for the
/// chip's configuration.
pub(crate) fn simulated_config(hz: f64, (sys, c0, f_cab): (u8, u8, f64)) -> Option<CabConfig> {
    use aarnn_an231::cam::SineOscillator;
    let osc = SineOscillator::synthesize_fast_cal(hz, f_cab, None, &[]).ok()?;
    Some(CabConfig {
        caps: osc.caps,
        sys_code: Some(sys),
        clock0_code: Some(c0),
        f_cab_hz: Some(f_cab),
    })
}

/// Rhythm reply (`control::RhythmReport`).
pub fn parse_rhythm(requested_hz: f64, v: &Value) -> Result<RhythmApplied, BoardError> {
    let expected_hz = v
        .get("expected_hz")
        .and_then(Value::as_f64)
        .ok_or_else(|| BoardError::Protocol(format!("rhythm reply without expected_hz: {v}")))?;
    let caps = v.get("caps").and_then(Value::as_array).and_then(|a| {
        let codes: Vec<u8> = a
            .iter()
            .filter_map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok()))
            .collect();
        <[u8; 8]>::try_from(codes).ok()
    });
    let clocks = v.get("clocks").and_then(Value::as_array).and_then(|a| {
        let sys = a.first()?.as_u64().and_then(|n| u8::try_from(n).ok())?;
        let c0 = a.get(1)?.as_u64().and_then(|n| u8::try_from(n).ok())?;
        Some((sys, c0))
    });
    let f_cab_hz = v
        .get("f_cab_hz")
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && *f > 0.0);
    Ok(RhythmApplied {
        requested_hz,
        expected_hz,
        write_us: v.get("write_us").and_then(Value::as_f64),
        config: caps.map(|caps| CabConfig {
            caps,
            sys_code: clocks.map(|c| c.0),
            clock0_code: clocks.map(|c| c.1),
            f_cab_hz,
        }),
    })
}

impl FpaaBoard for PikaServeBoard {
    fn status(&mut self) -> Result<BoardStatus, BoardError> {
        let v = self.client.status().map_err(|e| map_client("status", e))?;
        parse_status(&v)
    }

    fn prepare(&mut self, slot: FpaaSlot, lo_hz: f64, hi_hz: f64) -> Result<(), BoardError> {
        if self.prepared.contains(&slot) {
            return Ok(());
        }
        if self.allow_band {
            self.client
                .band(slot.chip, slot.cab, lo_hz, hi_hz)
                .map_err(|e| map_client("band", e))?;
        }
        self.prepared.insert(slot);
        Ok(())
    }

    fn set_rhythm(&mut self, slot: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError> {
        let v = self
            .client
            .rhythm(slot.chip, slot.cab, hz)
            .map_err(|e| map_client("rhythm", e))?;
        parse_rhythm(hz, &v)
    }

    fn measure(&mut self, slot: FpaaSlot, expected_hz: f64) -> Result<Measurement, BoardError> {
        let (hz, pin) = self
            .client
            .measure_cab(slot.chip, slot.cab, expected_hz)
            .map_err(|e| map_client("measure", e))?;
        // A service older than routes reads IO5P whatever CAB was named:
        // right for CAB 1 of Okika `4osc` only.
        if pin.is_none() && slot.cab != 1 {
            return Err(BoardError::Unsupported(format!(
                "measuring chip {} CAB {} (the service names no pin)",
                slot.chip, slot.cab
            )));
        }
        if !(hz.is_finite() && hz > 0.0) {
            return Err(BoardError::Protocol(format!("measured {hz} Hz")));
        }
        Ok(Measurement {
            hz,
            uncertainty_hz: FPAA_MEASURE_SD_FRACTION * hz,
            age_ms: 0.0,
        })
    }

    fn describe(&self) -> String {
        format!(
            "pika serve at {} (band requests {})",
            self.addr,
            if self.allow_band { "allowed" } else { "off" }
        )
    }

    fn is_hardware(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simulated_board_reproduces_measured_accuracy() {
        let mut b = SimulatedBoard::new(SimulatedBoardConfig {
            reject_probability: 0.0,
            ..Default::default()
        });
        let slot = FpaaSlot { chip: 2, cab: 1 };
        assert!(b.set_rhythm(slot, 10.0).is_err(), "needs a band first");
        b.prepare(slot, 1.0, 100.0).unwrap();
        let applied = b.set_rhythm(slot, 10.0).unwrap();
        assert_eq!(applied.requested_hz, 10.0);
        let m = b.measure(slot, 10.0).unwrap();
        assert!((m.hz - 10.0).abs() / 10.0 < 0.03, "{}", m.hz);
        assert!(m.uncertainty_hz > 0.0);
        assert!(
            b.measure(FpaaSlot { chip: 1, cab: 1 }, 10.0).is_err(),
            "idle chip"
        );
        // A second slot on the chip runs and is measured on its own.
        let other = FpaaSlot { chip: 2, cab: 3 };
        b.prepare(other, 1.0, 100.0).unwrap();
        b.set_rhythm(other, 40.0).unwrap();
        let m3 = b.measure(other, 40.0).unwrap();
        assert!((m3.hz / 40.0 - 1.0).abs() < 0.03, "{}", m3.hz);
        let m2 = b.measure(slot, 10.0).unwrap();
        assert!((m2.hz / 10.0 - 1.0).abs() < 0.03, "{}", m2.hz);
        assert!(b.true_slot_hz(other).is_some_and(|h| h > 30.0));
        assert!(b.prepare(slot, 0.01, 100.0).is_err());
        b.set_needs_heal(true);
        assert!(b.status().unwrap().usable().is_err());
        assert!(b.set_rhythm(slot, 10.0).is_err());
    }

    #[test]
    fn simulated_board_rejects_sometimes_and_keeps_old_frequency() {
        let mut b = SimulatedBoard::new(SimulatedBoardConfig {
            reject_probability: 0.5,
            seed: 3,
            ..Default::default()
        });
        let slot = FpaaSlot { chip: 0, cab: 1 };
        b.prepare(slot, 1.0, 100.0).unwrap();
        let mut last_ok = None;
        for i in 0..40 {
            let hz = 5.0 + f64::from(i);
            match b.set_rhythm(slot, hz) {
                Ok(_) => last_ok = Some(hz),
                Err(BoardError::Refused(_)) => {
                    if let Some(prev) = last_ok {
                        let t = b.true_hz(0).unwrap();
                        assert!((t / prev - 1.0).abs() < 0.03);
                    }
                }
                Err(e) => panic!("{e}"),
            }
        }
        assert!(b.rejections > 5 && b.writes == 40);
    }

    #[test]
    fn pika_replies_parse() {
        let s = parse_status(&json!({"ready": true, "needs_heal": false, "primary": "fnv1a64:x"}))
            .unwrap();
        assert!(s.usable().is_ok());
        // PR #69 service without needs_heal still parses.
        assert!(
            parse_status(&json!({"ready": false}))
                .unwrap()
                .usable()
                .is_err()
        );
        assert!(parse_status(&json!({})).is_err());
        let r = parse_rhythm(8.0, &json!({"expected_hz": 8.03, "write_us": 71.2})).unwrap();
        assert_eq!(r.expected_hz, 8.03);
        assert_eq!(r.write_us, Some(71.2));
        assert!(parse_rhythm(8.0, &json!({})).is_err());
        let e = map_client(
            "rhythm",
            ClientError::Refused("bad request: unknown variant `rhythm`".into()),
        );
        assert_eq!(e, BoardError::Unsupported("rhythm".into()));
    }
}
