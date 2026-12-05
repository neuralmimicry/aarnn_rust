// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `pika serve`: one process owns the Pi.Ka, answers JSON requests (one per
//! line, one per connection) and keeps the board healthy.
//!
//! Requests: `{"op":"status"}`, `{"op":"measure"}`, `{"op":"state"}`,
//! `{"op":"osc","chip":0,"freq":5000,"allow_clock":true}`,
//! `{"op":"duty","chip":0,"duty":0.25}` (comparator pulse width),
//! `{"op":"program","file":"/path/design.ahf"}`, `{"op":"heal"}`.
//!
//! Every `check` interval the status pins are read; if the chips are no
//! longer configured and clocked (brown-out, a reset from elsewhere), or the
//! record says an update or heal failed part way (`needs_heal`), the service
//! re-programs the recorded primary stream and replays the live changes
//! recorded since (`control::heal`), at most once per 30 s.
//!
//! The record is saved after every change. If saving fails, the request
//! reports it and further changes are refused until a save succeeds, so the
//! file on disk never falls silently behind the chips.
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

use crate::config::{ConfigStream, ahf_bytes};
use crate::control::{self, ControlError};
use crate::manager::BoardState;
use crate::pika::{ClockSource, PikaBoard};

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Measure,
    State,
    Osc {
        chip: usize,
        freq: f64,
        #[serde(default = "one")]
        cab: u8,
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
/// A request line must arrive whole within this time.
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 4 * 1024;
const MAX_DESIGN_BYTES: u64 = 1024 * 1024;

pub struct Service {
    board: PikaBoard,
    state: Option<BoardState>,
    state_path: PathBuf,
    /// Directory `program` may read designs from.
    design_dir: PathBuf,
    last_heal: Option<Instant>,
    /// The in-memory record is ahead of the file (a save failed).
    unsaved: bool,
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
        })
    }

    /// Persist the record; on failure remember it and say so.
    fn save(&mut self) -> Result<(), String> {
        let Some(state) = &self.state else {
            return Ok(());
        };
        match state.save(&self.state_path) {
            Ok(()) => {
                self.unsaved = false;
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

    /// Before a change: the file must be current (retry a failed save).
    fn ensure_saved(&mut self) -> Result<(), String> {
        if self.unsaved {
            self.save()?;
        }
        Ok(())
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
                "primary": self.state.as_ref().map(|s| s.primary_fingerprint.clone()),
            })),
            Request::Measure => Ok(json!(self.board.measure_io5(40, 20_000, 3))),
            Request::State => Ok(json!(self.state)),
            Request::Osc {
                chip,
                freq,
                cab,
                allow_clock,
                passes,
                tolerance,
            } => {
                self.ensure_saved()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let result = control::tune_oscillator(
                    &self.board,
                    state,
                    chip,
                    freq,
                    cab,
                    allow_clock,
                    passes,
                    tolerance,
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
                self.ensure_saved()?;
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let result = control::tune_comparator(&self.board, state, chip, duty, cab, passes);
                self.save()?;
                Ok(json!(result.map_err(err)?))
            }
            Request::Program { file } => {
                self.ensure_saved()?;
                let path = self.design_file(&file)?;
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?;
                let raw = ahf_bytes(&text).map_err(|e| format!("{file}: {e}"))?;
                let stream = ConfigStream::parse(&raw).map_err(|e| format!("{file}: {e}"))?;
                let report = self
                    .board
                    .program_primary(
                        &stream.to_bytes().map_err(|e| e.to_string())?,
                        ClockSource::Local16MHz,
                    )
                    .map_err(|e| e.to_string())?;
                self.state =
                    Some(BoardState::from_primary(&stream, &raw).map_err(|e| e.to_string())?);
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
        if self.unsaved {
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

    /// One request line, at most `MAX_REQUEST_BYTES`, arriving whole within
    /// `REQUEST_DEADLINE` (a slow or endless sender cannot hold the loop).
    fn read_request(stream: &TcpStream) -> Result<Option<String>, String> {
        let deadline = Instant::now() + REQUEST_DEADLINE;
        let mut buf = Vec::with_capacity(256);
        let mut chunk = [0u8; 512];
        let mut reader = stream;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("request not received within 2 s".into());
            }
            let _ = stream.set_read_timeout(Some(left));
            match reader.read(&mut chunk) {
                Ok(0) => {
                    return if buf.is_empty() {
                        Ok(None)
                    } else {
                        Err("request line not terminated".into())
                    };
                }
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.iter().position(|b| *b == b'\n') {
                        buf.truncate(end);
                        return String::from_utf8(buf)
                            .map(Some)
                            .map_err(|_| "request is not UTF-8".into());
                    }
                    if buf.len() > MAX_REQUEST_BYTES {
                        return Err(format!("request longer than {MAX_REQUEST_BYTES} bytes"));
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err("request not received within 2 s".into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Ok(None),
            }
        }
    }

    fn serve_connection(&mut self, stream: TcpStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
        let reply = match Self::read_request(&stream) {
            Ok(None) => return,
            Ok(Some(line)) => match serde_json::from_str::<Request>(line.trim()) {
                Ok(request) => self.handle(request),
                Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
            },
            Err(e) => json!({"ok": false, "error": e}),
        };
        let mut out = &stream;
        let _ = writeln!(out, "{reply}");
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
        let mut last_check = Instant::now() - check;
        loop {
            match listener.accept() {
                Ok((stream, _)) => self.serve_connection(stream),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => eprintln!("pika serve: accept: {e}"),
            }
            if last_check.elapsed() >= check {
                last_check = Instant::now();
                self.check();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Request;

    #[test]
    fn requests_parse_with_defaults() {
        let r: Request = serde_json::from_str(r#"{"op":"osc","chip":1,"freq":5000}"#).unwrap();
        match r {
            Request::Osc {
                chip,
                freq,
                cab,
                allow_clock,
                passes,
                tolerance,
            } => {
                assert_eq!(
                    (chip, freq, cab, allow_clock, passes),
                    (1, 5000.0, 1, false, 3)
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
    }
}
