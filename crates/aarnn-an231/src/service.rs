// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `pika serve`: one process owns the Pi.Ka, answers JSON requests (one per
//! line; a connection may send many, one reply line each) and keeps the
//! board healthy.
//!
//! Requests: `{"op":"status"}` (also lists the measured slots: which
//! oscillator CAB each chip's IO5P and IO5N carry), `{"op":"measure"}` (every
//! IO5 line, fast signals) or `{"op":"measure","chip":0,"expected_hz":8}`
//! (one chip's IO5P, any rate; `"pin":"n"` reads IO5N, `"cab":3` the pin
//! that CAB's oscillator is routed to), `{"op":"state"}`,
//! `{"op":"osc","chip":0,"freq":5000,"allow_clock":true}` (closed loop),
//! `{"op":"band","chip":0,"lo":1,"hi":100}` (one clock for a band, slow) then
//! `{"op":"rhythm","chip":0,"freq":8.5}` (open loop, capacitor-only, fast),
//! `{"op":"duty","chip":0,"duty":0.25}` (comparator pulse width),
//! `{"op":"calibrate","chip":0}` (measure the oscillator's capacitor arrays,
//! about 2 min; `"step":2` measures every other code, `"pause_ms":60` rests
//! the sampler between points; stored in `caps.json` beside the record and used by
//! band/rhythm/osc for that chip and CAB from then on),
//! `{"op":"program","file":"/path/design.ahf"}`, `{"op":"heal"}`.
//!
//! A slot is a chip's oscillator CAB. band, rhythm, osc and calibrate take
//! it as `"cab"` (default 1) or as the pin it is measured on (`"pin":"p"` /
//! `"n"`, resolved through the record's routes); given both, they must name
//! the same slot. Closed-loop operations measure the pin the CAB's
//! oscillator is routed to (IO5P for a design without routes, such as Okika
//! `4osc`), and replies name that pin. Requests without `pin` behave as
//! before.
//!
//! A connection is closed after 2 s without a request or after 30 s in all,
//! so one client streaming rhythms cannot starve the others or the health
//! check (which also runs between a connection's requests); clients simply
//! reconnect. A single slow request (calibrate, a closed-loop tune at a few
//! hertz) still holds the service for its duration.
//!
//! Every `check` interval the status pins are read; if the chips are no
//! longer configured and clocked (brown-out, a reset from elsewhere), or the
//! record says an update or heal failed part way (`needs_heal`), the service
//! re-programs the recorded primary stream and replays the live changes
//! recorded since (`control::heal`), at most once per 30 s.
//!
//! The record is saved after every change. If saving fails, the request
//! reports it and further changes are refused until a save succeeds, so the
//! file on disk never falls silently behind the chips. Two exceptions keep
//! that guarantee another way: operations that write many times (osc, duty,
//! band, calibrate) and runs of fast rhythm updates first save a copy marked
//! `needs_heal`, and only the final save clears it, so a crash in between
//! heals rather than trusting the file.
//!
//! Listens on loopback by default; there is no authentication. Requests are
//! bounded: one line of at most 4 KiB, read within 2 s; `program` only reads
//! regular files (at most 1 MiB) inside the state file's directory.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cam::CapTable;
use crate::config::{ConfigStream, ahf_bytes};
use crate::control::{self, ControlError};
use crate::manager::BoardState;
use crate::pika::{ClockSource, PikaBoard};
use crate::routing::Io5Pin;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Measure {
        #[serde(default)]
        chip: Option<usize>,
        #[serde(default)]
        expected_hz: Option<f64>,
        /// The pin to read (default: the pin `cab`'s oscillator is routed
        /// to, else IO5P).
        #[serde(default)]
        pin: Option<Io5Pin>,
        /// Read the pin that shows this CAB's oscillator.
        #[serde(default)]
        cab: Option<u8>,
    },
    State,
    Band {
        chip: usize,
        #[serde(default)]
        cab: Option<u8>,
        #[serde(default)]
        pin: Option<Io5Pin>,
        lo: f64,
        hi: f64,
    },
    Rhythm {
        chip: usize,
        #[serde(default)]
        cab: Option<u8>,
        #[serde(default)]
        pin: Option<Io5Pin>,
        freq: f64,
    },
    Osc {
        chip: usize,
        freq: f64,
        #[serde(default)]
        cab: Option<u8>,
        #[serde(default)]
        pin: Option<Io5Pin>,
        #[serde(default)]
        allow_clock: bool,
        #[serde(default = "three")]
        passes: usize,
        #[serde(default = "tolerance")]
        tolerance: f64,
    },
    Duty {
        chip: usize,
        duty: f64,
        #[serde(default = "one")]
        cab: u8,
        #[serde(default = "three")]
        passes: usize,
    },
    Program {
        file: String,
    },
    Heal,
    Calibrate {
        chip: usize,
        #[serde(default)]
        cab: Option<u8>,
        #[serde(default)]
        pin: Option<Io5Pin>,
        #[serde(default = "one")]
        step: u8,
        /// Sleep after each point, so the sampler does not spin a core for
        /// the whole sweep (0 = no pause, as before).
        #[serde(default)]
        pause_ms: u64,
    },
}

/// The oscillator CAB a request names: `cab`, else the CAB the route on
/// `pin` ends at, else CAB1 (the only slot before routes). Given both, they
/// must name the same slot.
fn slot_cab(
    state: Option<&BoardState>,
    chip: usize,
    cab: Option<u8>,
    pin: Option<Io5Pin>,
) -> Result<u8, String> {
    let Some(pin) = pin else {
        return Ok(cab.unwrap_or(1));
    };
    let state = state.ok_or("no board state: program the board first")?;
    match cab {
        Some(cab) => match state.pin_for_oscillator(chip, cab) {
            Some(p) if p == pin => Ok(cab),
            other => Err(format!(
                "chip {chip} CAB{cab} is measured on {}, not {pin}",
                other.map_or("no pin".to_string(), |p| p.to_string())
            )),
        },
        None => match state.oscillator_on_pin(chip, pin) {
            Some(cab) => Ok(cab),
            None if pin == Io5Pin::P && state.routes(chip).is_empty() => Ok(1),
            None => Err(format!(
                "chip {chip} has no oscillator routed to {pin} in this design"
            )),
        },
    }
}

/// The pin a measurement reads and the oscillator CAB it shows (when the
/// record knows): `pin`, else the pin `cab`'s oscillator is routed to, else
/// IO5P (the reading before pins could be chosen).
fn measured_slot(
    state: Option<&BoardState>,
    chip: usize,
    cab: Option<u8>,
    pin: Option<Io5Pin>,
) -> Result<(Io5Pin, Option<u8>), String> {
    match (state, cab) {
        (None, Some(c)) if c != 1 || pin.is_some_and(|p| p != Io5Pin::P) => {
            Err("no board state: program the board first".into())
        }
        (None, _) => Ok((pin.unwrap_or(Io5Pin::P), cab)),
        (Some(_), Some(c)) => {
            let c = slot_cab(state, chip, Some(c), pin)?;
            let pin = match pin {
                Some(p) => p,
                None => state
                    .and_then(|s| s.pin_for_oscillator(chip, c))
                    .ok_or(format!(
                        "chip {chip} CAB{c} reaches no IO5 pin in this design"
                    ))?,
            };
            Ok((pin, Some(c)))
        }
        (Some(s), None) => {
            let pin = pin.unwrap_or(Io5Pin::P);
            let shown = s
                .oscillator_on_pin(chip, pin)
                .or_else(|| (pin == Io5Pin::P && s.routes(chip).is_empty()).then_some(1));
            Ok((pin, shown))
        }
    }
}

fn one() -> u8 {
    1
}
fn three() -> usize {
    3
}
fn tolerance() -> f64 {
    0.001
}

const HEAL_BACKOFF: Duration = Duration::from_secs(30);
/// A request line must arrive whole within this time of its first byte.
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
/// The longest a connection may sit idle between requests. Timed separately
/// from `REQUEST_DEADLINE`: with one shared clock, a request that began just
/// before the idle limit was cut off as "not received whole" (a client
/// polling every 2 s hit this on about a third of its polls).
const IDLE_DEADLINE: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 4 * 1024;
/// Lowest frequency served by measure/osc: one measurement takes about six
/// periods (12 s here) during which the service answers no one.
const MIN_SERVED_HZ: f64 = 0.5;
const MAX_DESIGN_BYTES: u64 = 1024 * 1024;
/// A connection is closed after this long in all, so one streaming client
/// cannot starve the others.
const CONNECTION_MAX: Duration = Duration::from_secs(30);
/// Fast rhythm updates are persisted once they have paused this long.
const RHYTHM_FLUSH_AFTER: Duration = Duration::from_secs(1);

pub struct Service {
    board: PikaBoard,
    state: Option<BoardState>,
    state_path: PathBuf,
    /// Directory `program` may read designs from.
    design_dir: PathBuf,
    last_heal: Option<Instant>,
    /// The in-memory record is ahead of the file (a save failed).
    unsaved: bool,
    /// Fast rhythm updates are in memory only; the file is marked
    /// `needs_heal` until they are flushed, so a crash in between heals
    /// instead of planning against stale contents.
    deferred_since: Option<Instant>,
    check_every: Duration,
    last_check: Option<Instant>,
    /// Measured capacitor tables (`caps.json` beside the record).
    caps: Vec<CapTable>,
    caps_path: PathBuf,
    /// Rejected updates recovered by an immediate heal and one retry.
    auto_heals: u64,
}

/// Run a live-update operation; if the chips reject an update (the record
/// is then `needs_heal`), heal at once and retry the operation once. On the
/// Pi.Ka an update sent on a prescaled clock is occasionally swallowed,
/// leaving the chips mid-frame (ACTIVATE and CFGFLG_B low, ERR_B high); a
/// heal takes ~130 ms and restores the recorded contents exactly.
fn recover<T>(
    board: &PikaBoard,
    state: &mut BoardState,
    heals: &mut u64,
    last_heal: &mut Option<Instant>,
    mut op: impl FnMut(&PikaBoard, &mut BoardState) -> Result<T, ControlError>,
) -> Result<T, ControlError> {
    match op(board, state) {
        Err(ControlError::Rejected(status)) if state.needs_heal => {
            // Every heal resets all four chips: at most one per backoff
            // window, whoever asks (a clock that keeps rejecting would
            // otherwise heal every second).
            if last_heal.is_some_and(|t| t.elapsed() < HEAL_BACKOFF) {
                return Err(ControlError::Rejected(status));
            }
            eprintln!("pika serve: update rejected ({status:?}); healing and retrying once");
            *last_heal = Some(Instant::now());
            control::heal(board, state)?;
            *heals += 1;
            op(board, state)
        }
        other => other,
    }
}

/// The measured slots of a record, for `status`: one entry per chip and
/// pin that carries an oscillator.
fn slots_json(state: &BoardState) -> Value {
    json!(
        state
            .measured_slots()
            .iter()
            .map(|(chip, r)| json!({
                "chip": chip,
                "pin": r.pin,
                "cab": r.path.oscillator_cab,
                "comparator_cab": r.path.comparator_cab,
                "relay_cab": r.path.relay_cab,
            }))
            .collect::<Vec<_>>()
    )
}

impl Service {
    pub fn new(spi_hz: u32, state_path: &Path) -> Result<Self, ControlError> {
        // The board lock is taken before the record is read, so no other
        // process can change the board between reading and owning it.
        let board = PikaBoard::open(spi_hz)?;
        let state = match BoardState::load(state_path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                eprintln!(
                    "pika serve: cannot read {} ({e}); starting without a record",
                    state_path.display()
                );
                None
            }
        };
        let design_dir = state_path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        Ok(Self {
            board,
            state,
            state_path: state_path.to_path_buf(),
            design_dir,
            last_heal: None,
            unsaved: false,
            deferred_since: None,
            check_every: Duration::from_secs(1),
            last_check: None,
            caps: Self::load_caps(&state_path.with_file_name("caps.json")),
            caps_path: state_path.with_file_name("caps.json"),
            auto_heals: 0,
        })
    }

    fn load_caps(path: &Path) -> Vec<CapTable> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!("pika serve: ignoring {}: {e}", path.display());
                Vec::new()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                eprintln!("pika serve: cannot read {}: {e}", path.display());
                Vec::new()
            }
        }
    }

    fn save_caps(&self) -> Result<(), String> {
        let tmp = self.caps_path.with_extension("json.tmp");
        let text = serde_json::to_string(&self.caps).map_err(|e| e.to_string())?;
        (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.caps_path)
        })()
        .map_err(|e| format!("saving {}: {e}", self.caps_path.display()))
    }

    /// Persist the record; on failure remember it and say so.
    fn save(&mut self) -> Result<(), String> {
        let Some(state) = &self.state else {
            return Ok(());
        };
        match state.save(&self.state_path) {
            Ok(()) => {
                self.unsaved = false;
                self.deferred_since = None;
                Ok(())
            }
            Err(e) => {
                self.unsaved = true;
                let msg = format!(
                    "the board changed but its record could not be saved to {}: {e}; further changes are refused until it can be",
                    self.state_path.display()
                );
                eprintln!("pika serve: {msg}");
                Err(msg)
            }
        }
    }

    /// Before a change: the file must be current (retry a failed save,
    /// flush deferred rhythm updates).
    fn ensure_saved(&mut self) -> Result<(), String> {
        if self.unsaved || self.deferred_since.is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Before the first fast rhythm update of a run: write the record marked
    /// `needs_heal`, so if the process dies before the in-memory updates are
    /// flushed, the next start heals the chips back to the saved contents
    /// instead of planning against a record that is behind them. Later
    /// rhythm updates then skip the (slow, fsynced) save until they pause.
    fn begin_deferred(&mut self) -> Result<(), String> {
        if self.deferred_since.is_some() {
            return Ok(());
        }
        self.begin_writes()?;
        self.deferred_since = Some(Instant::now());
        Ok(())
    }

    /// Before an operation that writes to the chips more than once before it
    /// saves (osc, duty, band, calibrate: up to ~1500 writes): make the file
    /// current, then write a copy marked `needs_heal`. If the process dies
    /// part way, the next start heals the chips back to the saved contents
    /// instead of trusting a record the chips no longer match. The save at
    /// the end of the operation clears the mark.
    fn begin_writes(&mut self) -> Result<(), String> {
        self.ensure_saved()?;
        let Some(state) = &self.state else {
            return Ok(());
        };
        let mut marked = state.clone();
        marked.needs_heal = true;
        marked.save(&self.state_path).map_err(|e| {
            format!(
                "cannot mark {} before writing to the chips: {e}",
                self.state_path.display()
            )
        })
    }

    /// A design file `program` may read: a regular file of bounded size
    /// inside the design directory.
    fn design_file(&self, file: &str) -> Result<PathBuf, String> {
        let dir = self
            .design_dir
            .canonicalize()
            .map_err(|e| format!("design directory {}: {e}", self.design_dir.display()))?;
        let path = Path::new(file)
            .canonicalize()
            .map_err(|e| format!("{file}: {e}"))?;
        if !path.starts_with(&dir) {
            return Err(format!("{file}: designs must be inside {}", dir.display()));
        }
        let meta = std::fs::metadata(&path).map_err(|e| format!("{file}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{file}: not a regular file"));
        }
        if meta.len() > MAX_DESIGN_BYTES {
            return Err(format!("{file}: larger than {MAX_DESIGN_BYTES} bytes"));
        }
        Ok(path)
    }

    /// Handle one request; errors become `{"ok":false,"error":...}`.
    pub fn handle(&mut self, request: Request) -> Value {
        match self.dispatch(request) {
            Ok(v) => json!({"ok": true, "result": v}),
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    fn dispatch(&mut self, request: Request) -> Result<Value, String> {
        let err = |e: ControlError| e.to_string();
        match request {
            Request::Status => Ok(json!({
                "pins": self.board.status(),
                "ready": control::ready(&self.board.status()),
                "updates_applied": self.state.as_ref().map(|s| s.updates_applied),
                "auto_heals": self.auto_heals,
                "needs_heal": self.state.as_ref().map(|s| s.needs_heal),
                "primary": self.state.as_ref().map(|s| s.primary_fingerprint.clone()),
                "slots": self.state.as_ref().map(slots_json),
            })),
            Request::Measure {
                chip: None,
                pin: None,
                cab: None,
                expected_hz: _,
            } => Ok(json!(self.board.measure_io5(40, 20_000, 3))),
            Request::Measure { chip: None, .. } => {
                Err("measure: pin and cab need a chip".to_string())
            }
            Request::Measure {
                chip: Some(chip),
                expected_hz,
                pin,
                cab,
            } => {
                let expected = expected_hz.unwrap_or(10_000.0);
                if !(expected.is_finite() && expected >= MIN_SERVED_HZ) {
                    return Err(format!("expected_hz must be at least {MIN_SERVED_HZ}"));
                }
                if self.state.as_ref().is_some_and(|s| chip >= s.chips.len()) {
                    return Err(format!("chip {chip} is not on this board"));
                }
                let (pin, shown) = measured_slot(self.state.as_ref(), chip, cab, pin)?;
                let t = Instant::now();
                let hz = control::measure_pin(&self.board, chip, pin, expected).map_err(err)?;
                Ok(json!({
                    "chip": chip,
                    "pin": pin,
                    "cab": shown,
                    "freq_hz": hz,
                    "elapsed_ms": t.elapsed().as_millis(),
                }))
            }
            Request::State => Ok(json!(self.state)),
            Request::Band {
                chip,
                cab,
                pin,
                lo,
                hi,
            } => {
                let cab = slot_cab(self.state.as_ref(), chip, cab, pin)?;
                self.begin_writes()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let table = self.caps.iter().find(|t| t.chip == chip && t.cab == cab);
                let result = recover(
                    &self.board,
                    state,
                    &mut self.auto_heals,
                    &mut self.last_heal,
                    |b, s| control::set_band(b, s, chip, cab, lo, hi, table),
                );
                self.save()?;
                Ok(json!(result.map_err(err)?))
            }
            Request::Rhythm {
                chip,
                cab,
                pin,
                freq,
            } => {
                if self.state.is_none() {
                    return Err("no board state: program the board first".into());
                }
                let cab = slot_cab(self.state.as_ref(), chip, cab, pin)?;
                self.begin_deferred()?;
                let state = self.state.as_mut().ok_or("no board state")?;
                let table = self.caps.iter().find(|t| t.chip == chip && t.cab == cab);
                let result = recover(
                    &self.board,
                    state,
                    &mut self.auto_heals,
                    &mut self.last_heal,
                    |b, s| control::set_rhythm(b, s, chip, cab, freq, table),
                );
                if state.needs_heal {
                    // A rejected write: persist that at once.
                    self.save()?;
                } else {
                    self.deferred_since = Some(Instant::now());
                }
                Ok(json!(result.map_err(err)?))
            }
            Request::Osc { freq, .. } if !(freq.is_finite() && freq >= MIN_SERVED_HZ) => {
                Err(format!(
                    "osc frequency must be at least {MIN_SERVED_HZ} Hz (one measurement takes ~6 periods and blocks the service)"
                ))
            }
            Request::Osc {
                chip,
                freq,
                cab,
                pin,
                allow_clock,
                passes,
                tolerance,
            } => {
                let cab = slot_cab(self.state.as_ref(), chip, cab, pin)?;
                self.begin_writes()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let table = self.caps.iter().find(|t| t.chip == chip && t.cab == cab);
                let result = recover(
                    &self.board,
                    state,
                    &mut self.auto_heals,
                    &mut self.last_heal,
                    |b, s| {
                        control::tune_oscillator(
                            b,
                            s,
                            chip,
                            freq,
                            cab,
                            allow_clock,
                            passes,
                            tolerance,
                            table,
                        )
                    },
                );
                self.save()?;
                Ok(json!(result.map_err(err)?))
            }
            Request::Duty {
                chip,
                duty,
                cab,
                passes,
            } => {
                self.begin_writes()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let result = recover(
                    &self.board,
                    state,
                    &mut self.auto_heals,
                    &mut self.last_heal,
                    |b, s| control::tune_comparator(b, s, chip, duty, cab, passes),
                );
                self.save()?;
                Ok(json!(result.map_err(err)?))
            }
            Request::Program { file } => {
                self.ensure_saved()?;
                let path = self.design_file(&file)?;
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?;
                let raw = ahf_bytes(&text).map_err(|e| format!("{file}: {e}"))?;
                let stream = ConfigStream::parse(&raw).map_err(|e| format!("{file}: {e}"))?;
                // Build the new record before touching the board, so the
                // chips never hold a design the record cannot describe.
                let mut record =
                    BoardState::from_primary(&stream, &raw).map_err(|e| e.to_string())?;
                // Re-programming the same design keeps what was learned about
                // it on these chips (corrections, rejected code sets).
                if let Some(old) = &self.state
                    && old.primary_fingerprint == record.primary_fingerprint
                {
                    record.osc_corrections = old.osc_corrections.clone();
                    record.avoided = old.avoided.clone();
                }
                let bytes = stream.to_bytes().map_err(|e| e.to_string())?;
                let programmed = self.board.program_primary(&bytes, ClockSource::Local16MHz);
                // The chips were reset whatever the outcome: from here the
                // new design is the record (marked for healing if it failed).
                record.needs_heal = programmed.is_err();
                self.state = Some(record);
                self.save()?;
                let report = programmed.map_err(|e| e.to_string())?;
                Ok(json!(report))
            }
            Request::Calibrate {
                chip,
                cab,
                pin,
                step,
                pause_ms,
            } => {
                let cab = slot_cab(self.state.as_ref(), chip, cab, pin)?;
                let pause = Duration::from_millis(pause_ms.min(2_000));
                self.begin_writes()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let result =
                    control::calibrate_caps(&self.board, state, chip, cab, step, pause, |m| {
                        eprintln!("pika serve: calibrate chip {chip} CAB{cab}: {m}")
                    });
                self.save()?;
                let (table, report) = result.map_err(err)?;
                self.caps.retain(|t| !(t.chip == chip && t.cab == cab));
                self.caps.push(table);
                self.save_caps()?;
                // A correction learned against the plain model contains the
                // capacitor mismatch the table now models: start afresh.
                if let Some(state) = self.state.as_mut() {
                    state
                        .osc_corrections
                        .retain(|c| !(c.chip == chip && c.cab == cab));
                }
                self.save()?;
                Ok(json!(report))
            }
            Request::Heal => {
                let state = self.state.as_mut().ok_or("no board state to heal from")?;
                let result = control::heal(&self.board, state);
                self.last_heal = Some(Instant::now());
                self.save()?;
                Ok(json!(result.map_err(err)?))
            }
        }
    }

    /// Heal when the chips are no longer configured and clocked, or when the
    /// record says an earlier update or heal failed part way; retry a failed
    /// save.
    pub fn check(&mut self) {
        if self.unsaved
            || self
                .deferred_since
                .is_some_and(|t| t.elapsed() >= RHYTHM_FLUSH_AFTER)
        {
            let _ = self.save();
        }
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let status = self.board.status();
        if control::ready(&status) && !state.needs_heal {
            return;
        }
        if self.last_heal.is_some_and(|t| t.elapsed() < HEAL_BACKOFF) {
            return;
        }
        self.last_heal = Some(Instant::now());
        eprintln!(
            "pika serve: healing (pins {status:?}, needs_heal {})",
            state.needs_heal
        );
        match control::heal(&self.board, state) {
            Ok(report) => eprintln!(
                "pika serve: healed in {} ms ({} restore frames)",
                report.elapsed_ms, report.restore_frames
            ),
            Err(e) => eprintln!("pika serve: heal failed: {e}"),
        }
        let _ = self.save();
    }

    /// The next request line, at most `MAX_REQUEST_BYTES`, arriving whole
    /// within `REQUEST_DEADLINE` of its first byte (a slow or endless sender
    /// cannot hold the loop). `carry` keeps bytes read past a line for the
    /// next call, so pipelined requests are not lost. `Ok(None)`: the client
    /// closed the connection or sent nothing within `IDLE_DEADLINE`.
    fn read_request(stream: &TcpStream, carry: &mut Vec<u8>) -> Result<Option<String>, String> {
        // Bytes already carried over: that request has begun now.
        let mut deadline = Instant::now()
            + if carry.is_empty() {
                IDLE_DEADLINE
            } else {
                REQUEST_DEADLINE
            };
        let mut chunk = [0u8; 512];
        let mut reader = stream;
        loop {
            if let Some(end) = carry.iter().position(|b| *b == b'\n') {
                let rest = carry.split_off(end + 1);
                let mut line = std::mem::replace(carry, rest);
                line.truncate(end);
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|_| "request is not UTF-8".into());
            }
            if carry.len() > MAX_REQUEST_BYTES {
                return Err(format!("request longer than {MAX_REQUEST_BYTES} bytes"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let idle = |carry: &Vec<u8>| {
                if carry.is_empty() {
                    Ok(None)
                } else {
                    Err("request not received whole within 2 s".to_string())
                }
            };
            if left.is_zero() {
                return idle(carry);
            }
            let _ = stream.set_read_timeout(Some(left));
            match reader.read(&mut chunk) {
                Ok(0) => {
                    return if carry.is_empty() {
                        Ok(None)
                    } else {
                        Err("request line not terminated".into())
                    };
                }
                Ok(n) => {
                    if carry.is_empty() {
                        // First byte of a request: it now has the whole
                        // request deadline, however long the client idled.
                        deadline = Instant::now() + REQUEST_DEADLINE;
                    }
                    carry.extend_from_slice(&chunk[..n]);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return idle(carry);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Ok(None),
            }
        }
    }

    /// Run the health check when it is due.
    fn maybe_check(&mut self) {
        if self
            .last_check
            .is_none_or(|t| t.elapsed() >= self.check_every)
        {
            self.last_check = Some(Instant::now());
            self.check();
        }
    }

    /// Answer requests on one connection, one reply line per request line,
    /// until the client closes it, goes quiet for `IDLE_DEADLINE`, or has
    /// held it for `CONNECTION_MAX`.
    fn serve_connection(&mut self, stream: TcpStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
        let _ = stream.set_nodelay(true);
        let opened = Instant::now();
        let mut carry = Vec::new();
        while opened.elapsed() < CONNECTION_MAX {
            let reply = match Self::read_request(&stream, &mut carry) {
                Ok(None) => return,
                Ok(Some(line)) => match serde_json::from_str::<Request>(line.trim()) {
                    Ok(request) => self.handle(request),
                    Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
                },
                Err(e) => {
                    let mut out = &stream;
                    let _ = writeln!(out, "{}", json!({"ok": false, "error": e}));
                    return;
                }
            };
            let mut out = &stream;
            if writeln!(out, "{reply}").is_err() {
                return;
            }
            self.maybe_check();
        }
    }

    /// On a host with no recorded state, primary-configure `ahf` so the
    /// board comes up configured (for example after a reboot).
    pub fn initialise(&mut self, ahf: &Path) {
        if self.state.is_some() {
            return;
        }
        let reply = self.handle(Request::Program {
            file: ahf.display().to_string(),
        });
        eprintln!(
            "pika serve: initial configuration from {}: {reply}",
            ahf.display()
        );
    }

    /// Serve until the process is stopped.
    pub fn run(&mut self, listen: &str, check: Duration) -> std::io::Result<()> {
        let listener = TcpListener::bind(listen)?;
        listener.set_nonblocking(true)?;
        eprintln!(
            "pika serve: listening on {listen}, state {}",
            self.state_path.display()
        );
        self.check_every = check;
        loop {
            match listener.accept() {
                Ok((stream, _)) => self.serve_connection(stream),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => eprintln!("pika serve: accept: {e}"),
            }
            self.maybe_check();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BoardState, ConfigStream, Io5Pin, Request, Service, measured_slot, slot_cab, slots_json,
    };
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        (client, server)
    }

    #[test]
    fn pipelined_requests_are_read_one_line_at_a_time() {
        let (mut client, server) = pair();
        client
            .write_all(b"{\"op\":\"status\"}\n{\"op\":\"heal\"}\n{\"op\"")
            .unwrap();
        let mut carry = Vec::new();
        assert_eq!(
            Service::read_request(&server, &mut carry)
                .unwrap()
                .as_deref(),
            Some("{\"op\":\"status\"}")
        );
        assert_eq!(
            Service::read_request(&server, &mut carry)
                .unwrap()
                .as_deref(),
            Some("{\"op\":\"heal\"}")
        );
        // A partial line, then the client closes: an error, not a request.
        drop(client);
        assert!(Service::read_request(&server, &mut carry).is_err());
    }

    #[test]
    fn oversized_and_idle_requests_are_bounded() {
        let (mut client, server) = pair();
        client.write_all(&vec![b'x'; 5000]).unwrap();
        let mut carry = Vec::new();
        assert!(Service::read_request(&server, &mut carry).is_err());
        // A quiet client is closed after the deadline without an error.
        let (_client, server) = pair();
        let t = std::time::Instant::now();
        assert_eq!(
            Service::read_request(&server, &mut Vec::new()).unwrap(),
            None
        );
        assert!(t.elapsed() < std::time::Duration::from_secs(4));
    }

    #[test]
    fn a_request_begun_just_before_the_idle_limit_is_served() {
        // A client polling at the idle limit: the request starts 1.8 s into
        // the idle wait and its newline lands after the idle limit. It is
        // still a whole request (well within 2 s of its first byte).
        let (mut client, server) = pair();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1800));
            client.write_all(b"{\"op\":\"status\"}").unwrap();
            client.flush().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            client.write_all(b"\n").unwrap();
            client
        });
        let mut carry = Vec::new();
        assert_eq!(
            Service::read_request(&server, &mut carry)
                .unwrap()
                .as_deref(),
            Some("{\"op\":\"status\"}")
        );
        drop(writer.join().unwrap());
    }

    #[test]
    fn a_request_that_never_finishes_is_cut_off_after_its_deadline() {
        let (mut client, server) = pair();
        client.write_all(b"{\"op\":").unwrap();
        let t = std::time::Instant::now();
        assert!(Service::read_request(&server, &mut Vec::new()).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(4));
        drop(client);
    }

    #[test]
    fn requests_parse_with_defaults() {
        let r: Request = serde_json::from_str(r#"{"op":"osc","chip":1,"freq":5000}"#).unwrap();
        match r {
            Request::Osc {
                chip,
                freq,
                cab,
                pin,
                allow_clock,
                passes,
                tolerance,
            } => {
                assert_eq!(
                    (chip, freq, cab, pin, allow_clock, passes),
                    (1, 5000.0, None, None, false, 3)
                );
                assert!((tolerance - 0.001).abs() < 1e-12);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"heal"}"#).unwrap(),
            Request::Heal
        ));
        assert!(serde_json::from_str::<Request>(r#"{"op":"reboot"}"#).is_err());
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"measure"}"#).unwrap(),
            Request::Measure {
                chip: None,
                expected_hz: None,
                pin: None,
                cab: None,
            }
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"measure","chip":2,"expected_hz":8}"#)
                .unwrap(),
            Request::Measure {
                chip: Some(2),
                expected_hz: Some(_),
                pin: None,
                cab: None,
            }
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"band","chip":0,"lo":1,"hi":100}"#).unwrap(),
            Request::Band {
                cab: None,
                pin: None,
                ..
            }
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"rhythm","chip":3,"cab":2,"freq":8.5}"#)
                .unwrap(),
            Request::Rhythm {
                chip: 3,
                cab: Some(2),
                pin: None,
                ..
            }
        ));
        assert!(serde_json::from_str::<Request>(r#"{"op":"rhythm","chip":0}"#).is_err());
        // Slots by pin.
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"rhythm","chip":1,"pin":"n","freq":8}"#)
                .unwrap(),
            Request::Rhythm {
                chip: 1,
                cab: None,
                pin: Some(Io5Pin::N),
                ..
            }
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(
                r#"{"op":"measure","chip":0,"pin":"IO5N","expected_hz":8}"#
            )
            .unwrap(),
            Request::Measure {
                chip: Some(0),
                pin: Some(Io5Pin::N),
                cab: None,
                ..
            }
        ));
        assert!(serde_json::from_str::<Request>(r#"{"op":"measure","chip":0,"pin":"x"}"#).is_err());
        // Calibration of a slot, resting the sampler between points; the
        // old form keeps step 1 and no pause.
        assert!(matches!(
            serde_json::from_str::<Request>(
                r#"{"op":"calibrate","chip":0,"pin":"n","step":2,"pause_ms":80}"#
            )
            .unwrap(),
            Request::Calibrate {
                chip: 0,
                cab: None,
                pin: Some(Io5Pin::N),
                step: 2,
                pause_ms: 80,
            }
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"calibrate","chip":1}"#).unwrap(),
            Request::Calibrate {
                chip: 1,
                cab: None,
                pin: None,
                step: 1,
                pause_ms: 0,
            }
        ));
    }

    fn record(file: &str) -> BoardState {
        let text =
            std::fs::read_to_string(format!("{}/tests/data/{file}", env!("CARGO_MANIFEST_DIR")))
                .unwrap();
        let raw = crate::config::ahf_bytes(&text).unwrap();
        BoardState::from_primary(&ConfigStream::parse(&raw).unwrap(), &raw).unwrap()
    }

    #[test]
    fn slots_resolve_through_the_record() {
        use Io5Pin::{N, P};
        // Okika 4osc: no comparator routes; CAB1 on IO5P as before.
        let osc = record("okika_4osc.ahf");
        let s = Some(&osc);
        assert_eq!(slot_cab(s, 0, None, None), Ok(1));
        assert_eq!(slot_cab(s, 0, Some(3), None), Ok(3));
        assert_eq!(slot_cab(s, 0, None, Some(P)), Ok(1));
        assert!(slot_cab(s, 0, None, Some(N)).is_err());
        assert_eq!(measured_slot(s, 2, None, None), Ok((P, Some(1))));
        assert_eq!(measured_slot(s, 2, Some(1), None), Ok((P, Some(1))));
        assert_eq!(measured_slot(s, 2, None, Some(N)), Ok((N, None)));
        // IO5P shows CAB1 only: another CAB's oscillator is not measured
        // there (a gateway configured for two slots on a 4osc board is
        // refused instead of reading CAB1).
        assert!(measured_slot(s, 0, Some(2), None).is_err());
        assert!(measured_slot(s, 0, Some(2), Some(P)).is_err());
        // The two-slot primary: CAB2 on IO5P, CAB3 on IO5N on every chip.
        let two = record("two_slot_primary.ahf");
        let s = Some(&two);
        for chip in 0..4 {
            assert_eq!(slot_cab(s, chip, None, Some(N)), Ok(3));
            assert_eq!(slot_cab(s, chip, None, Some(P)), Ok(2));
            assert_eq!(slot_cab(s, chip, Some(3), Some(N)), Ok(3));
            assert!(slot_cab(s, chip, Some(2), Some(N)).is_err());
            assert_eq!(measured_slot(s, chip, Some(3), None), Ok((N, Some(3))));
            assert_eq!(measured_slot(s, chip, None, Some(N)), Ok((N, Some(3))));
            assert_eq!(measured_slot(s, chip, None, None), Ok((P, Some(2))));
            // CAB1 holds a comparator, not an oscillator on a pin.
            assert!(measured_slot(s, chip, Some(1), None).is_err());
        }
        let slots = slots_json(&two);
        assert_eq!(slots.as_array().unwrap().len(), 8);
        assert_eq!(slots[1]["pin"], "N");
        assert_eq!(slots[1]["cab"], 3);
        assert_eq!(slots[1]["comparator_cab"], 4);
        // Without a record only the old default is served.
        assert_eq!(measured_slot(None, 0, None, None), Ok((P, None)));
        assert!(measured_slot(None, 0, Some(3), None).is_err());
        assert!(slot_cab(None, 0, None, Some(N)).is_err());
        assert_eq!(slot_cab(None, 0, Some(2), None), Ok(2));
    }
}
