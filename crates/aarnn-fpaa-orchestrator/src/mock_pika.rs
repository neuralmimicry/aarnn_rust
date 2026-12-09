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
//!
//! With `routes` the stand-in's record routes those CABs to IO5 pins (the
//! two-slot primary: CAB 2 on IO5P, CAB 3 on IO5N), lists them as `slots`
//! in its status and measures by `cab` or `pin` as the real service does,
//! naming the pin in the reply. Without routes it answers as a service
//! with Okika `4osc`: every measurement reads CAB 1 on IO5P.
//! Every operation received is recorded ([`MockPika::ops`]), including
//! ones the real service has and a gateway must never forward (`program`,
//! `heal`, `sweep`, ...): those are refused here.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use aarnn_an231::routing::Io5Pin;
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
    /// Oscillator CABs routed to a measured pin, the same on every chip
    /// (empty: no routes, CAB 1 on IO5P).
    pub routes: Vec<(u8, Io5Pin)>,
    /// Answer as a service older than pins: `measure` ignores `cab` and
    /// `pin`, reads the first of `cabs` (the one on IO5P) and names no pin;
    /// the status lists no slots.
    pub legacy: bool,
}

impl Default for MockPikaConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            chips: 4,
            cabs: vec![1],
            reject_probability: 0.0,
            band_hz: (1.0, 100.0),
            routes: Vec::new(),
            legacy: false,
        }
    }
}

struct State {
    chips: Vec<SimulatedBoard>,
    routes: Vec<(u8, Io5Pin)>,
    /// `Some(cab)`: a service older than pins, reading `cab` (IO5P).
    legacy: Option<u8>,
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
        let named_cab = req
            .get("cab")
            .and_then(Value::as_u64)
            .and_then(|c| u8::try_from(c).ok());
        let cab = || named_cab.unwrap_or(1);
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
                "slots": (0..if self.legacy.is_some() { 0 } else { self.chips.len() })
                    .flat_map(|chip| {
                        self.routes
                            .iter()
                            .map(move |(cab, pin)| json!({"chip": chip, "pin": pin, "cab": cab}))
                    })
                    .collect::<Vec<_>>(),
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
                if let Some(cab) = self.legacy {
                    let board = self.chips.get_mut(chip).ok_or("no such chip")?;
                    let m = board
                        .measure(FpaaSlot { chip, cab }, expected)
                        .map_err(|e| e.to_string())?;
                    return Ok(json!({"chip": chip, "freq_hz": m.hz, "elapsed_ms": 0}));
                }
                let pin = match req.get("pin") {
                    None | Some(Value::Null) => None,
                    Some(p) => Some(
                        serde_json::from_value::<Io5Pin>(p.clone())
                            .map_err(|e| format!("bad request: pin: {e}"))?,
                    ),
                };
                let (cab, pin) = self.measured_slot(named_cab, pin)?;
                let board = self.chips.get_mut(chip).ok_or("no such chip")?;
                let m = board
                    .measure(FpaaSlot { chip, cab }, expected)
                    .map_err(|e| e.to_string())?;
                Ok(json!({"chip": chip, "cab": cab, "pin": pin, "freq_hz": m.hz, "elapsed_ms": 0}))
            }
            other => Err(format!("bad request: unknown variant `{other}`")),
        }
    }

    /// The oscillator CAB and pin a measurement reads, as the service
    /// resolves them through its record.
    fn measured_slot(&self, cab: Option<u8>, pin: Option<Io5Pin>) -> Result<(u8, Io5Pin), String> {
        if self.routes.is_empty() {
            // Okika 4osc: IO5P is CAB1's analogue output.
            return match (cab.unwrap_or(1), pin.unwrap_or_default()) {
                (1, Io5Pin::P) => Ok((1, Io5Pin::P)),
                (1, Io5Pin::N) => Err("no oscillator is routed to IO5N".into()),
                (c, _) => Err(format!("CAB {c} reaches no IO5 pin in this design")),
            };
        }
        let by_cab = cab.map(|c| {
            self.routes
                .iter()
                .find(|(rc, _)| *rc == c)
                .copied()
                .ok_or_else(|| format!("CAB {c} is not routed to a measured pin"))
        });
        let by_pin = |p: Io5Pin| {
            self.routes
                .iter()
                .find(|(_, rp)| *rp == p)
                .copied()
                .ok_or_else(|| format!("no oscillator is routed to {p}"))
        };
        match (by_cab, pin) {
            (Some(r), None) => r,
            (Some(r), Some(p)) => {
                let r = r?;
                if r.1 == p {
                    Ok(r)
                } else {
                    Err(format!("CAB {} is on {}, not {p}", r.0, r.1))
                }
            }
            (None, p) => by_pin(p.unwrap_or_default()),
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
            routes: cfg.routes.clone(),
            legacy: cfg.legacy.then(|| cfg.cabs.first().copied().unwrap_or(1)),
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
        // Without routes, CAB 1 on IO5P only.
        assert_eq!(c.measure_cab(1, 1, 10.0).unwrap().1, Some(Io5Pin::P));
        assert!(c.measure_pin(1, Io5Pin::N, 10.0).is_err());
        assert!(c.request(&json!({"op": "program", "file": "x"})).is_err());
        assert_eq!(
            mock.ops(),
            vec![
                "status", "rhythm", "measure", "measure", "measure", "measure", "program"
            ]
        );
        mock.set_ready(false);
        assert!(!c.ready().unwrap());
    }

    #[test]
    fn two_routed_oscillators_per_chip_are_measured_apart() {
        let mock = MockPika::start(MockPikaConfig {
            cabs: vec![2, 3],
            routes: vec![(2, Io5Pin::P), (3, Io5Pin::N)],
            ..MockPikaConfig::default()
        })
        .unwrap();
        let mut c = PikaClient::new(&mock.addr(), Duration::from_secs(2));
        assert_eq!(c.slots().unwrap().len(), 8);
        c.rhythm(0, 2, 10.0).unwrap();
        c.rhythm(0, 3, 40.0).unwrap();
        let p = c.measure_pin(0, Io5Pin::P, 10.0).unwrap();
        let n = c.measure_pin(0, Io5Pin::N, 40.0).unwrap();
        assert!(
            (p / 10.0 - 1.0).abs() < 0.03 && (n / 40.0 - 1.0).abs() < 0.03,
            "{p} {n}"
        );
        let (hz, pin) = c.measure_cab(0, 3, 40.0).unwrap();
        assert_eq!(pin, Some(Io5Pin::N));
        assert!((hz / 40.0 - 1.0).abs() < 0.03);
        // A CAB without a route, or a pin that disagrees with the CAB: refused.
        assert!(c.measure_cab(0, 1, 10.0).is_err());
        assert!(
            c.request(
                &json!({"op": "measure", "chip": 0, "cab": 2, "pin": "N", "expected_hz": 10.0})
            )
            .is_err()
        );
    }
}
