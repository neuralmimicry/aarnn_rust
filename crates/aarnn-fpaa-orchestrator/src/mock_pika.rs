// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A stand-in for `pika serve`: the same JSON-lines protocol on a loopback
//! TCP port, answering `status`, `band`, `rhythm` and `measure` with the
//! simulated board's error model (calibration error, measurement noise,
//! drift, occasional rejected updates). It never touches hardware.
//!
//! Used by the tests, and by a gateway run without a Pi.Ka
//! (`FPAA_GATEWAY_BACKEND=sim`), which then reports itself as simulated
//! so nothing it produces is taken for hardware.
//!
//! Each chip has its own random stream, so a chip's answers depend only on
//! the requests for that chip, whatever other nodes do to other chips.
//! Every operation received is recorded ([`MockPika::ops`]), including
//! ones the real service has and a gateway must never forward (`program`,
//! `heal`, `sweep`, ...): those are refused here.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use crate::board::{FpaaBoard, FpaaSlot, SimulatedBoard, SimulatedBoardConfig};

#[derive(Debug, Clone)]
pub struct MockPikaConfig {
    pub seed: u64,
    pub chips: usize,
    pub cabs: Vec<u8>,
    pub reject_probability: f64,
    /// Band every CAB starts with (the real service keeps the chip's last
    /// clock band).
    pub band_hz: (f64, f64),
}

impl Default for MockPikaConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            chips: 4,
            cabs: vec![1],
            reject_probability: 0.0,
            band_hz: (1.0, 100.0),
        }
    }
}

struct State {
    chips: Vec<SimulatedBoard>,
    ready: bool,
    needs_heal: bool,
    updates: u64,
    ops: Vec<String>,
}

impl State {
    fn dispatch(&mut self, req: &Value) -> Result<Value, String> {
        let op = req
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.ops.push(op.clone());
        let chip = || {
            req.get("chip")
                .and_then(Value::as_u64)
                .map(|c| c as usize)
                .ok_or_else(|| "missing chip".to_string())
        };
        let cab = || {
            req.get("cab")
                .and_then(Value::as_u64)
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1)
        };
        let f = |k: &str| {
            req.get(k)
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("missing {k}"))
        };
        match op.as_str() {
            "status" => Ok(json!({
                "pins": {},
                "ready": self.ready,
                "updates_applied": self.updates,
                "auto_heals": 0,
                "needs_heal": self.needs_heal,
                "primary": "fnv1a64:simulated",
            })),
            "band" => {
                let (chip, cab, lo, hi) = (chip()?, cab(), f("lo")?, f("hi")?);
                let board = self.chips.get_mut(chip).ok_or("no such chip")?;
                board
                    .prepare(FpaaSlot { chip, cab }, lo, hi)
                    .map_err(|e| e.to_string())?;
                Ok(json!({"chip": chip, "cab": cab, "lo": lo, "hi": hi}))
            }
            "rhythm" => {
                if !self.ready {
                    return Err("chips not ready".into());
                }
                let (chip, cab, freq) = (chip()?, cab(), f("freq")?);
                let board = self.chips.get_mut(chip).ok_or("no such chip")?;
                let applied = board
                    .set_rhythm(FpaaSlot { chip, cab }, freq)
                    .map_err(|e| e.to_string())?;
                self.updates += 1;
                let cfg = applied.config;
                Ok(json!({
                    "chip": chip,
                    "cab": cab,
                    "target_hz": freq,
                    "expected_hz": applied.expected_hz,
                    "gain": 1.0,
                    "caps": cfg.map(|c| c.caps.to_vec()),
                    "clocks": cfg.and_then(|c| Some(vec![c.sys_code?, c.clock0_code?])),
                    "f_cab_hz": cfg.and_then(|c| c.f_cab_hz),
                    "sent_bytes": 8,
                    "synth_us": 0.0,
                    "write_us": applied.write_us,
                }))
            }
            "measure" => {
                let (chip, expected) = (chip()?, f("expected_hz")?);
                let board = self.chips.get_mut(chip).ok_or("no such chip")?;
                let m = board.measure(chip, expected).map_err(|e| e.to_string())?;
                Ok(json!({"chip": chip, "freq_hz": m.hz, "elapsed_ms": 0}))
            }
            other => Err(format!("bad request: unknown variant `{other}`")),
        }
    }
}

/// A running stand-in for `pika serve` on 127.0.0.1.
pub struct MockPika {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|p| p.into_inner())
}

impl MockPika {
    pub fn start(cfg: MockPikaConfig) -> std::io::Result<Self> {
        let chips = (0..cfg.chips)
            .map(|chip| {
                let mut b = SimulatedBoard::new(SimulatedBoardConfig {
                    seed: cfg
                        .seed
                        .wrapping_mul(0x9E37_79B9)
                        .wrapping_add(chip as u64 + 1),
                    chips: cfg.chips,
                    reject_probability: cfg.reject_probability,
                    ..SimulatedBoardConfig::default()
                });
                for &cab in &cfg.cabs {
                    let _ = b.prepare(FpaaSlot { chip, cab }, cfg.band_hz.0, cfg.band_hz.1);
                }
                b
            })
            .collect();
        let state = Arc::new(Mutex::new(State {
            chips,
            ready: true,
            needs_heal: false,
            updates: 0,
            ops: Vec::new(),
        }));
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (Arc::clone(&state), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name("mock-pika".into())
            .spawn(move || accept_loop(listener, st, sp))?;
        Ok(Self {
            addr,
            state,
            stop,
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> String {
        self.addr.to_string()
    }

    /// Every operation received, in order.
    pub fn ops(&self) -> Vec<String> {
        lock(&self.state).ops.clone()
    }

    pub fn set_ready(&self, ready: bool) {
        lock(&self.state).ready = ready;
    }

    pub fn set_needs_heal(&self, needs_heal: bool) {
        lock(&self.state).needs_heal = needs_heal;
    }

    /// The frequency `chip` is producing, for tests.
    pub fn true_hz(&self, chip: usize) -> Option<f64> {
        lock(&self.state)
            .chips
            .get(chip)
            .and_then(|b| b.true_hz(chip))
    }
}

impl Drop for MockPika {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn accept_loop(listener: TcpListener, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let (st, sp) = (Arc::clone(&state), Arc::clone(&stop));
                let _ = std::thread::Builder::new()
                    .name("mock-pika-conn".into())
                    .spawn(move || serve(stream, st, sp));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

fn serve(stream: TcpStream, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        match reader.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) => {
                let reply = match serde_json::from_str::<Value>(line.trim()) {
                    Ok(req) => match lock(&state).dispatch(&req) {
                        Ok(v) => json!({"ok": true, "result": v}),
                        Err(e) => json!({"ok": false, "error": e}),
                    },
                    Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
                };
                line.clear();
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aarnn_an231::client::PikaClient;

    #[test]
    fn speaks_the_pika_serve_protocol() {
        let mock = MockPika::start(MockPikaConfig::default()).unwrap();
        let mut c = PikaClient::new(&mock.addr(), Duration::from_secs(2));
        assert!(c.ready().unwrap());
        let r = c.rhythm(1, 1, 10.0).unwrap();
        assert!(r["expected_hz"].as_f64().is_some());
        assert_eq!(r["caps"].as_array().map(Vec::len), Some(8));
        let hz = c.measure(1, 10.0).unwrap();
        assert!((hz / 10.0 - 1.0).abs() < 0.03, "{hz}");
        assert!(c.measure(2, 10.0).is_err(), "idle chip");
        assert!(c.request(&json!({"op": "program", "file": "x"})).is_err());
        assert_eq!(
            mock.ops(),
            vec!["status", "rhythm", "measure", "measure", "program"]
        );
        mock.set_ready(false);
        assert!(!c.ready().unwrap());
    }
}
