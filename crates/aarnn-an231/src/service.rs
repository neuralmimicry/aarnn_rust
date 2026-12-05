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
//! longer configured and clocked (brown-out, a reset from elsewhere), the
//! service re-programs the recorded primary stream and replays the live
//! changes recorded since (`control::heal`), at most once per 30 s.
//! Listens on loopback by default; there is no authentication.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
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

pub struct Service {
    board: PikaBoard,
    state: Option<BoardState>,
    state_path: std::path::PathBuf,
    last_heal: Option<Instant>,
}

impl Service {
    pub fn new(spi_hz: u32, state_path: &Path) -> Result<Self, ControlError> {
        Ok(Self {
            board: PikaBoard::open(spi_hz)?,
            state: BoardState::load(state_path).ok(),
            state_path: state_path.to_path_buf(),
            last_heal: None,
        })
    }

    fn save(&self) {
        if let Some(state) = &self.state
            && let Err(e) = state.save(&self.state_path)
        {
            eprintln!("pika serve: saving {}: {e}", self.state_path.display());
        }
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
                self.save();
                Ok(json!(result.map_err(err)?))
            }
            Request::Duty {
                chip,
                duty,
                cab,
                passes,
            } => {
                let state = self
                    .state
                    .as_mut()
                    .ok_or("no board state: program the board first")?;
                let result = control::tune_comparator(&self.board, state, chip, duty, cab, passes);
                self.save();
                Ok(json!(result.map_err(err)?))
            }
            Request::Program { file } => {
                let text = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
                let raw = ahf_bytes(&text).map_err(|e| e.to_string())?;
                let stream = ConfigStream::parse(&raw).map_err(|e| e.to_string())?;
                let report = self
                    .board
                    .program_primary(
                        &stream.to_bytes().map_err(|e| e.to_string())?,
                        ClockSource::Local16MHz,
                    )
                    .map_err(|e| e.to_string())?;
                self.state =
                    Some(BoardState::from_primary(&stream, &raw).map_err(|e| e.to_string())?);
                self.save();
                Ok(json!(report))
            }
            Request::Heal => {
                let state = self.state.as_mut().ok_or("no board state to heal from")?;
                let report = control::heal(&self.board, state).map_err(err)?;
                self.last_heal = Some(Instant::now());
                Ok(json!(report))
            }
        }
    }

    /// Heal when the chips are no longer configured and clocked.
    pub fn check(&mut self) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let status = self.board.status();
        if control::ready(&status) {
            return;
        }
        if self.last_heal.is_some_and(|t| t.elapsed() < HEAL_BACKOFF) {
            return;
        }
        self.last_heal = Some(Instant::now());
        eprintln!("pika serve: board not ready ({status:?}); healing");
        match control::heal(&self.board, state) {
            Ok(report) => eprintln!(
                "pika serve: healed in {} ms ({} restore frames)",
                report.elapsed_ms, report.restore_frames
            ),
            Err(e) => eprintln!("pika serve: heal failed: {e}"),
        }
    }

    fn serve_connection(&mut self, stream: TcpStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        let mut reader = BufReader::new(&stream);
        let reply = match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => match serde_json::from_str::<Request>(line.trim()) {
                Ok(request) => self.handle(request),
                Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
            },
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
