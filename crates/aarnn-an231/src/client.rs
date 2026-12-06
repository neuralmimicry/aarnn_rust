// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Client for `pika serve` (the JSON-lines service that owns a Pi.Ka), for
//! programs that drive the FPAA without owning the board: AMES experiments
//! and AARNN networks. Builds on every platform (no GPIO/SPI code).
//!
//! The connection is kept open across requests. When the service had
//! already closed it (it closes idle or long-held connections between
//! requests), the request is re-sent once on a new connection: the closed
//! connection never delivered it. A request that times out is NOT re-sent:
//! the service may still be working on it (calibrate, program and heal are
//! not idempotent), and the connection is dropped so a late reply is never
//! read as the answer to the next request.
//!
//! The service listens on loopback with no authentication; reach a remote
//! board through an SSH tunnel (`ssh -L 7979:127.0.0.1:7979 host`).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;

/// Where `pika serve` listens by default.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7979";

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("pika serve at {addr}: {source}")]
    Io {
        addr: String,
        source: std::io::Error,
    },
    #[error("pika serve sent an unreadable reply: {0}")]
    Protocol(String),
    #[error("pika serve refused the request: {0}")]
    Refused(String),
}

pub struct PikaClient {
    addr: String,
    timeout: Duration,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
}

impl PikaClient {
    /// A client for the service at `addr` (nothing is opened until the first
    /// request). `timeout` bounds connecting and each reply; closed-loop
    /// requests at low frequencies take seconds, so allow for them.
    pub fn new(addr: &str, timeout: Duration) -> Self {
        Self {
            addr: addr.to_string(),
            timeout,
            conn: None,
        }
    }

    fn io(&self, source: std::io::Error) -> ClientError {
        ClientError::Io {
            addr: self.addr.clone(),
            source,
        }
    }

    fn connect(&mut self) -> Result<(), ClientError> {
        let target = self
            .addr
            .to_socket_addrs()
            .map_err(|e| self.io(e))?
            .next()
            .ok_or_else(|| self.io(std::io::Error::other("no address")))?;
        let stream = TcpStream::connect_timeout(&target, self.timeout).map_err(|e| self.io(e))?;
        stream
            .set_read_timeout(Some(self.timeout))
            .and_then(|_| stream.set_write_timeout(Some(self.timeout)))
            .and_then(|_| stream.set_nodelay(true))
            .map_err(|e| self.io(e))?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| self.io(e))?);
        self.conn = Some((reader, stream));
        Ok(())
    }

    fn exchange(&mut self, line: &str) -> Result<String, std::io::Error> {
        let (reader, writer) = self
            .conn
            .as_mut()
            .ok_or_else(|| std::io::Error::other("not connected"))?;
        // One write for the line and its newline: with Nagle off, two writes
        // are two segments, and a service timing the request could see the
        // line without its end.
        let mut framed = Vec::with_capacity(line.len() + 1);
        framed.extend_from_slice(line.as_bytes());
        framed.push(b'\n');
        writer.write_all(&framed)?;
        let mut reply = String::new();
        if reader.read_line(&mut reply)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
        Ok(reply)
    }

    /// Send one request and return its `result`, or the service's error.
    pub fn request(&mut self, request: &Value) -> Result<Value, ClientError> {
        let line = request.to_string();
        if self.conn.is_none() {
            self.connect()?;
        }
        let reply = match self.exchange(&line) {
            Ok(r) => r,
            Err(e) if closed_before_reply(&e) => {
                // The service had closed this connection: it never saw the
                // request. Reopen once and re-send.
                self.conn = None;
                self.connect()?;
                self.exchange(&line).map_err(|e| {
                    self.conn = None;
                    self.io(e)
                })?
            }
            Err(e) => {
                self.conn = None;
                return Err(self.io(e));
            }
        };
        let value: Value =
            serde_json::from_str(reply.trim()).map_err(|e| ClientError::Protocol(e.to_string()))?;
        match value.get("ok").and_then(Value::as_bool) {
            Some(true) => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            Some(false) => Err(ClientError::Refused(
                value
                    .get("error")
                    .map(|e| e.as_str().map(str::to_string).unwrap_or(e.to_string()))
                    .unwrap_or_default(),
            )),
            None => Err(ClientError::Protocol(reply)),
        }
    }

    /// Status pins, readiness and the update count.
    pub fn status(&mut self) -> Result<Value, ClientError> {
        self.request(&json!({"op": "status"}))
    }

    /// Whether the chips are configured, clocked and out of reset.
    pub fn ready(&mut self) -> Result<bool, ClientError> {
        Ok(self.status()?.get("ready").and_then(Value::as_bool) == Some(true))
    }

    /// One clock for `lo..=hi` Hz on `chip` (slow; once per band).
    pub fn band(&mut self, chip: usize, cab: u8, lo: f64, hi: f64) -> Result<Value, ClientError> {
        self.request(&json!({"op": "band", "chip": chip, "cab": cab, "lo": lo, "hi": hi}))
    }

    /// Open-loop, capacitor-only move of the oscillator to `freq` Hz (fast).
    pub fn rhythm(&mut self, chip: usize, cab: u8, freq: f64) -> Result<Value, ClientError> {
        self.request(&json!({"op": "rhythm", "chip": chip, "cab": cab, "freq": freq}))
    }

    /// Closed-loop retune to `freq` Hz within `tolerance` (slow, accurate).
    pub fn tune(
        &mut self,
        chip: usize,
        cab: u8,
        freq: f64,
        allow_clock: bool,
        tolerance: f64,
    ) -> Result<Value, ClientError> {
        self.request(&json!({
            "op": "osc", "chip": chip, "cab": cab, "freq": freq,
            "allow_clock": allow_clock, "tolerance": tolerance,
        }))
    }

    /// Measured frequency (Hz) of `chip`'s output, sampled for a signal near
    /// `expected_hz` (about six periods).
    pub fn measure(&mut self, chip: usize, expected_hz: f64) -> Result<f64, ClientError> {
        let r =
            self.request(&json!({"op": "measure", "chip": chip, "expected_hz": expected_hz}))?;
        r.get("freq_hz")
            .and_then(Value::as_f64)
            .ok_or_else(|| ClientError::Protocol(r.to_string()))
    }
}

/// The connection was closed by the service (EOF or reset) rather than the
/// reply being late.
fn closed_before_reply(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A one-thread stand-in for `pika serve`: answers `n_per_conn` requests
    /// per connection, then closes it.
    fn fake_service(n_per_conn: usize, conns: usize) -> (String, std::thread::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let mut answered = 0;
            for _ in 0..conns {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                for _ in 0..n_per_conn {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(line.trim()).unwrap();
                    let reply = match req["op"].as_str() {
                        Some("measure") => json!({"ok": true, "result": {"freq_hz": 8.01}}),
                        Some("rhythm") => json!({"ok": false, "error": "outside band"}),
                        _ => json!({"ok": true, "result": {"ready": true}}),
                    };
                    writeln!(out, "{reply}").unwrap();
                    answered += 1;
                }
            }
            answered
        });
        (addr, handle)
    }

    #[test]
    fn requests_share_a_connection_and_survive_a_server_close() {
        // Two requests per connection, two connections: the third request
        // finds the first connection closed and must reconnect and re-send.
        let (addr, server) = fake_service(2, 2);
        let mut client = PikaClient::new(&addr, Duration::from_secs(5));
        assert!(client.ready().unwrap());
        assert!((client.measure(0, 8.0).unwrap() - 8.01).abs() < 1e-9);
        assert!(client.ready().unwrap());
        match client.rhythm(0, 1, 500.0) {
            Err(ClientError::Refused(e)) => assert_eq!(e, "outside band"),
            other => panic!("{other:?}"),
        }
        drop(client);
        assert_eq!(server.join().unwrap(), 4);
    }

    #[test]
    fn a_request_that_times_out_is_not_sent_again() {
        // The service reads the request but is still busy when the client
        // gives up: the client must not send it a second time.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(1500)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut seen = 0;
            let mut line = String::new();
            while matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                seen += 1;
                line.clear();
            }
            seen
        });
        let mut client = PikaClient::new(&addr, Duration::from_millis(300));
        assert!(matches!(
            client.request(&json!({"op": "calibrate", "chip": 0})),
            Err(ClientError::Io { .. })
        ));
        drop(client);
        assert_eq!(server.join().unwrap(), 1);
    }

    #[test]
    fn an_absent_service_is_an_io_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let mut client = PikaClient::new(&addr, Duration::from_millis(500));
        assert!(matches!(client.status(), Err(ClientError::Io { .. })));
    }
}
