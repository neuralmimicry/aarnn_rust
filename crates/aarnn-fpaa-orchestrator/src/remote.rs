// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! An FPAA on another host, through its `fpaa-gateway`
//! ([`crate::gateway`]), as an [`FpaaBoard`].
//!
//! - A slot is leased on first use (`prepare`) and the lease is renewed on
//!   a background thread at the period the gateway asks for. A lease the
//!   gateway no longer knows (expired, revoked) is marked lost: the next
//!   write on that slot fails, so the orchestrator backs the chip off and
//!   moves the layer to software, the existing fallback path.
//! - Every request has a timeout. Writes (lease, band, rhythm) are never
//!   re-sent: a write that timed out may still have reached the board.
//!   Reads (status, measure, renew) are re-sent once after a connection
//!   failure, never after a timeout.
//! - A measurement is as old, when it arrives, as the network made it: the
//!   transport time (round trip minus the time spent in the gateway),
//!   rounded up to `staleness_quantum_ms`, is returned as
//!   [`Measurement::age_ms`] and added to the command's staleness. The
//!   conversion to ticks assumes the Runner runs in real time, which is
//!   the only regime in which a physical oscillator's frequency means
//!   anything to it.
//! - Calls block; the orchestrator makes them from its worker thread only.
//!   The HTTP client is created there, on first use, never inside an async
//!   runtime.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::board::{
    BoardError, BoardLink, BoardStatus, ChipLocation, FpaaBoard, FpaaSlot, Measurement,
    RhythmApplied, parse_rhythm,
};
use crate::catalogue::FPAA_MEASURE_SD_FRACTION;
use crate::lease::LeaseMode;

const MAX_REPLY_BYTES: u64 = 256 * 1024;

/// How a node talks to gateways.
#[derive(Clone)]
pub struct ClientConfig {
    /// Bearer token with `fpaa:use` (a Customers service-account token).
    pub token: Option<String>,
    /// Lease, renew, band, rhythm and status.
    pub op_timeout: Duration,
    /// A measurement takes about six periods of the signal on the board.
    pub measure_timeout: Duration,
    pub connect_timeout: Duration,
    /// Transport time is rounded up to a multiple of this (ms) before it
    /// becomes a measurement's age: an honest upper bound that does not
    /// jitter with every packet.
    pub staleness_quantum_ms: f64,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .field("op_timeout", &self.op_timeout)
            .field("measure_timeout", &self.measure_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("staleness_quantum_ms", &self.staleness_quantum_ms)
            .finish()
    }
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            token: None,
            op_timeout: Duration::from_secs(5),
            measure_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(2),
            staleness_quantum_ms: 5.0,
        }
    }
}

/// `ms` rounded up to a multiple of `quantum` (0 stays 0).
pub fn quantise_up(ms: f64, quantum: f64) -> f64 {
    if !(ms.is_finite() && ms > 0.0) {
        return 0.0;
    }
    if quantum > 0.0 {
        (ms / quantum).ceil() * quantum
    } else {
        ms
    }
}

#[derive(Debug, Clone)]
pub struct RemoteBoardConfig {
    /// The gateway's base URL (`http://pika-host:7980`).
    pub endpoint: String,
    pub node_id: String,
    pub node_host: String,
    /// The kernel leases are taken for.
    pub kernel: String,
    pub client: ClientConfig,
    /// `Exclusive` (default) or `Shared`: a shared lease joins a running
    /// circuit whose value is within `tolerance_pct` of what this node
    /// wants, and changes it only with the other holders' agreement.
    pub mode: LeaseMode,
    pub tolerance_pct: f64,
}

/// One CAB a gateway offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotInfo {
    /// The gateway's chip numbering (across its stack).
    pub slot: FpaaSlot,
    pub board_id: String,
    pub local_chip: usize,
    pub circuit: String,
    pub measurable: bool,
    /// The IO5 pin a measurement of this CAB reads. Gateways older than
    /// pins do not list it (and refuse a `cab` in a measure request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<aarnn_an231::routing::Io5Pin>,
    /// Nodes holding it now.
    pub nodes: Vec<String>,
    pub shared: bool,
}

/// One board of a gateway's stack.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StackBoard {
    pub board_id: String,
    pub usable: bool,
    pub why: Option<String>,
    pub primary: Option<String>,
}

/// What a gateway said about itself in its last status.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GatewayInfo {
    /// The gateway (the host's id).
    pub gateway_id: String,
    pub host: String,
    pub hardware: bool,
    pub slots: Vec<SlotInfo>,
    pub boards: Vec<StackBoard>,
    /// Some board is usable.
    pub ready: bool,
    pub needs_heal: bool,
    pub primary: Option<String>,
    /// Every board's service is unreachable.
    pub board_error: Option<String>,
    pub stopped: bool,
    pub reach_hz: Option<(f64, f64)>,
}

impl GatewayInfo {
    pub fn slot(&self, chip: usize) -> Option<&SlotInfo> {
        self.slots.iter().find(|s| s.slot.chip == chip)
    }

    pub fn board(&self, board_id: &str) -> Option<&StackBoard> {
        self.boards.iter().find(|b| b.board_id == board_id)
    }

    /// Whether the board holding gateway chip `chip` is usable.
    pub fn chip_usable(&self, chip: usize) -> Result<(), String> {
        let Some(s) = self.slot(chip) else {
            return Err(format!("no chip {chip} on gateway {}", self.gateway_id));
        };
        match self.board(&s.board_id) {
            Some(b) if !b.usable => Err(format!(
                "{}: {}",
                b.board_id,
                b.why.clone().unwrap_or_else(|| "not usable".into())
            )),
            _ => Ok(()),
        }
    }
}

/// Parse `GET /fpaa/v1/status`.
pub fn parse_gateway_status(v: &Value) -> Result<GatewayInfo, String> {
    use crate::gateway::valid_name;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let host = s("host").ok_or("status without host")?;
    let gateway_id = s("gateway_id")
        .or_else(|| s("board_id"))
        .unwrap_or_else(|| host.clone());
    let default_board = format!("{host}:0");
    let board = v.get("board").cloned().unwrap_or(Value::Null);
    let slots: Vec<SlotInfo> = v
        .get("slots")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let chip = x.get("chip")?.as_u64()? as usize;
                    let board_id = x
                        .get("board_id")
                        .and_then(Value::as_str)
                        .unwrap_or(&default_board)
                        .to_string();
                    if !valid_name(&board_id, 128) {
                        return None;
                    }
                    Some(SlotInfo {
                        slot: FpaaSlot {
                            chip,
                            cab: u8::try_from(x.get("cab")?.as_u64()?).ok()?,
                        },
                        board_id,
                        local_chip: x
                            .get("local_chip")
                            .and_then(Value::as_u64)
                            .map_or(chip, |c| c as usize),
                        circuit: x
                            .get("circuit")
                            .and_then(Value::as_str)
                            .unwrap_or(crate::catalogue::SINE_OSCILLATOR)
                            .to_string(),
                        measurable: x.get("measurable").and_then(Value::as_bool).unwrap_or(true),
                        pin: x
                            .get("pin")
                            .and_then(|p| serde_json::from_value(p.clone()).ok()),
                        nodes: x
                            .get("nodes")
                            .and_then(Value::as_array)
                            .map(|n| {
                                n.iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        shared: x.get("state").and_then(Value::as_str) == Some("shared"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let boards: Vec<StackBoard> = v
        .get("boards")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|b| {
                    let board_id = b.get("board_id")?.as_str()?.to_string();
                    let usable = b.get("usable").and_then(Value::as_bool).unwrap_or(false);
                    let why = if usable {
                        None
                    } else {
                        Some(
                            b.get("error")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    if b.get("needs_heal").and_then(Value::as_bool) == Some(true) {
                                        "needs a heal".into()
                                    } else {
                                        "not ready".into()
                                    }
                                }),
                        )
                    };
                    Some(StackBoard {
                        board_id,
                        usable,
                        why,
                        primary: b.get("primary").and_then(Value::as_str).map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let info = GatewayInfo {
        gateway_id,
        host,
        hardware: v.get("hardware").and_then(Value::as_bool).unwrap_or(false),
        slots,
        boards,
        ready: board.get("ready").and_then(Value::as_bool) == Some(true),
        needs_heal: board.get("needs_heal").and_then(Value::as_bool) == Some(true),
        primary: board
            .get("primary")
            .and_then(Value::as_str)
            .map(str::to_string),
        board_error: board
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string),
        stopped: v.get("stopped").and_then(Value::as_bool) == Some(true),
        reach_hz: v
            .get("reach_hz")
            .and_then(Value::as_array)
            .and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))),
    };
    if !valid_name(&info.gateway_id, 128) || !valid_name(&info.host, 253) {
        return Err("status with an invalid gateway id or host".into());
    }
    Ok(info)
}

/// Counters of one remote board.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteStats {
    pub requests: u64,
    pub failures: u64,
    pub timeouts: u64,
    pub leases_granted: u64,
    pub leases_refused: u64,
    pub leases_lost: u64,
    pub renewals: u64,
    pub renewal_failures: u64,
    pub releases: u64,
}

#[derive(Debug, Clone)]
struct Held {
    id: String,
    expires: Instant,
    lost: Option<String>,
}

#[derive(Debug)]
struct Book {
    held: BTreeMap<FpaaSlot, Held>,
    ttl: Duration,
    renew_every: Duration,
    stats: RemoteStats,
}

fn lock(book: &Mutex<Book>) -> std::sync::MutexGuard<'_, Book> {
    book.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Debug)]
enum CallError {
    Timeout,
    Transport(String),
    Status {
        code: u16,
        error: String,
        detail: String,
    },
    Protocol(String),
}

impl CallError {
    fn lease_gone(&self) -> bool {
        matches!(
            self,
            Self::Status {
                code: 404 | 410,
                ..
            }
        )
    }
}

fn http_client(connect_timeout: Duration) -> Result<reqwest::blocking::Client, BoardError> {
    reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        // A fresh connection per request: a pooled keep-alive connection the
        // gateway has just closed fails a write ambiguously (IncompleteMessage),
        // and writes are never re-sent blind. Writes are rare and LAN-local.
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| BoardError::Unreachable(format!("http client: {e}")))
}

fn send(
    http: &reqwest::blocking::Client,
    method: Method,
    url: &str,
    token: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<(Value, f64), CallError> {
    let t0 = Instant::now();
    let mut req = http.request(method, url).timeout(timeout);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req.send().map_err(|e| {
        if e.is_timeout() {
            CallError::Timeout
        } else {
            CallError::Transport(e.without_url().to_string())
        }
    })?;
    let code = resp.status().as_u16();
    if resp.content_length().is_some_and(|n| n > MAX_REPLY_BYTES) {
        return Err(CallError::Protocol("reply too large".into()));
    }
    let mut bytes = Vec::new();
    resp.take(MAX_REPLY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                CallError::Timeout
            } else {
                CallError::Transport(e.to_string())
            }
        })?;
    if bytes.len() as u64 > MAX_REPLY_BYTES {
        return Err(CallError::Protocol("reply too large".into()));
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let v: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|e| CallError::Protocol(format!("unreadable reply ({code}): {e}")))?
    };
    if (200..300).contains(&code) {
        Ok((v, elapsed_ms))
    } else {
        Err(CallError::Status {
            code,
            error: v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_string(),
            detail: v
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
    }
}

/// One gateway as an FPAA board.
pub struct RemoteFpaaBoard {
    cfg: RemoteBoardConfig,
    http: Option<reqwest::blocking::Client>,
    book: Arc<Mutex<Book>>,
    renewer_stop: Option<Arc<AtomicBool>>,
    /// Joined on drop, so the leases are given back before the process
    /// can exit (a detached thread dies with it, leaving them to expire).
    renewer: Option<std::thread::JoinHandle<()>>,
    info: Option<GatewayInfo>,
    rtt_ms: Option<f64>,
    /// Shared mode: the band asked for at `prepare`, leased at the first
    /// write (sharing depends on the value wanted).
    pending_band: BTreeMap<FpaaSlot, (f64, f64)>,
}

impl RemoteFpaaBoard {
    pub fn new(cfg: RemoteBoardConfig) -> Self {
        let mut cfg = cfg;
        cfg.endpoint = cfg.endpoint.trim().trim_end_matches('/').to_string();
        Self {
            cfg,
            http: None,
            book: Arc::new(Mutex::new(Book {
                held: BTreeMap::new(),
                ttl: Duration::from_secs(30),
                renew_every: Duration::from_secs(10),
                stats: RemoteStats::default(),
            })),
            renewer_stop: None,
            renewer: None,
            info: None,
            rtt_ms: None,
            pending_band: BTreeMap::new(),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.cfg.endpoint
    }

    /// The gateway's last status (after [`Self::probe`]).
    pub fn info(&self) -> Option<&GatewayInfo> {
        self.info.as_ref()
    }

    /// Smoothed round trip to the gateway.
    pub fn rtt_ms(&self) -> Option<f64> {
        self.rtt_ms
    }

    pub fn stats(&self) -> RemoteStats {
        lock(&self.book).stats.clone()
    }

    /// Leases held now (slot, lease id).
    pub fn held_leases(&self) -> Vec<(FpaaSlot, String)> {
        lock(&self.book)
            .held
            .iter()
            .filter(|(_, h)| h.lost.is_none())
            .map(|(s, h)| (*s, h.id.clone()))
            .collect()
    }

    fn name(&self) -> String {
        self.info
            .as_ref()
            .map_or_else(|| self.cfg.endpoint.clone(), |i| i.gateway_id.clone())
    }

    fn call(
        &mut self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
        idempotent: bool,
    ) -> Result<(Value, f64), CallError> {
        if self.http.is_none() {
            self.http = Some(
                http_client(self.cfg.client.connect_timeout)
                    .map_err(|e| CallError::Transport(e.to_string()))?,
            );
        }
        let http = self.http.as_ref().expect("client built above");
        let url = format!("{}{path}", self.cfg.endpoint);
        let token = self.cfg.client.token.as_deref();
        lock(&self.book).stats.requests += 1;
        let mut result = send(http, method.clone(), &url, token, body, timeout);
        if idempotent && matches!(result, Err(CallError::Transport(_))) {
            // The connection failed before a reply: a read is safe to ask
            // again once. Never after a timeout.
            lock(&self.book).stats.requests += 1;
            result = send(http, method, &url, token, body, timeout);
        }
        if let Err(e) = &result {
            let mut b = lock(&self.book);
            b.stats.failures += 1;
            if matches!(e, CallError::Timeout) {
                b.stats.timeouts += 1;
            }
        }
        result
    }

    fn board_error(&self, op: &str, e: CallError, timeout: Duration) -> BoardError {
        let name = self.name();
        match e {
            CallError::Timeout => BoardError::Unreachable(format!(
                "{name}: {op} timed out after {:.1} s; not retried",
                timeout.as_secs_f64()
            )),
            CallError::Transport(m) => BoardError::Unreachable(format!("{name}: {op}: {m}")),
            CallError::Protocol(m) => BoardError::Protocol(format!("{name}: {op}: {m}")),
            CallError::Status {
                code: 504, detail, ..
            } => BoardError::Unreachable(format!("{name}: {op}: board timeout: {detail}")),
            CallError::Status {
                code,
                error,
                detail,
            } => BoardError::Refused(format!("{name}: {op} refused ({code} {error}): {detail}")),
        }
    }

    /// Read the gateway's status and time the round trip.
    pub fn probe(&mut self) -> Result<GatewayInfo, BoardError> {
        let timeout = self.cfg.client.op_timeout;
        let (v, ms) = self
            .call(Method::GET, "/fpaa/v1/status", None, timeout, true)
            .map_err(|e| self.board_error("status", e, timeout))?;
        let info = parse_gateway_status(&v)
            .map_err(|e| BoardError::Protocol(format!("{}: {e}", self.cfg.endpoint)))?;
        self.rtt_ms = Some(match self.rtt_ms {
            Some(old) => 0.7 * old + 0.3 * ms,
            None => ms,
        });
        self.info = Some(info.clone());
        Ok(info)
    }

    /// The live lease on `slot`; a lost one is dropped (the next prepare
    /// leases again).
    fn live(&self, slot: FpaaSlot) -> Result<String, BoardError> {
        let mut b = lock(&self.book);
        match b.held.get(&slot) {
            Some(h) if h.lost.is_none() && Instant::now() < h.expires => Ok(h.id.clone()),
            Some(h) => {
                let why = h
                    .lost
                    .clone()
                    .unwrap_or_else(|| "expired before renewal".into());
                b.held.remove(&slot);
                Err(BoardError::Refused(format!(
                    "{}: lease on chip {} CAB {} lost: {why}",
                    self.name(),
                    slot.chip,
                    slot.cab
                )))
            }
            None => Err(BoardError::Refused(format!(
                "{}: no lease on chip {} CAB {}",
                self.name(),
                slot.chip,
                slot.cab
            ))),
        }
    }

    fn mark_lost(&self, slot: FpaaSlot, why: &str) {
        let mut guard = lock(&self.book);
        let b = &mut *guard;
        if let Some(h) = b.held.get_mut(&slot)
            && h.lost.is_none()
        {
            h.lost = Some(why.to_string());
            b.stats.leases_lost += 1;
        }
    }

    /// Lease `slot` (with the value wanted, for a shared lease).
    fn take_lease(
        &mut self,
        slot: FpaaSlot,
        (lo_hz, hi_hz): (f64, f64),
        target_hz: Option<f64>,
    ) -> Result<String, BoardError> {
        let timeout = self.cfg.client.op_timeout;
        let mut body = json!({
            "node_id": self.cfg.node_id,
            "host": self.cfg.node_host,
            "slots": [{"chip": slot.chip, "cab": slot.cab}],
            "band_hz": [lo_hz, hi_hz],
            "kernel": self.cfg.kernel,
        });
        if self.cfg.mode == LeaseMode::Shared
            && let Some(o) = body.as_object_mut()
        {
            o.insert("mode".into(), json!("shared"));
            o.insert("target_hz".into(), json!(target_hz));
            o.insert("tolerance_pct".into(), json!(self.cfg.tolerance_pct));
        }
        let (v, _) = match self.call(Method::POST, "/fpaa/v1/leases", Some(&body), timeout, false) {
            Ok(r) => r,
            Err(e) => {
                lock(&self.book).stats.leases_refused += 1;
                return Err(self.board_error("lease", e, timeout));
            }
        };
        let id = v
            .get("lease_id")
            .and_then(Value::as_str)
            .filter(|id| id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric()))
            .ok_or_else(|| BoardError::Protocol(format!("{}: lease without an id", self.name())))?
            .to_string();
        let secs = |k: &str, d: f64| {
            v.get(k)
                .and_then(Value::as_f64)
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(d)
        };
        let ttl = Duration::from_secs_f64(secs("ttl_s", 30.0));
        let renew = Duration::from_secs_f64(secs("renew_every_s", 10.0));
        {
            let mut b = lock(&self.book);
            b.ttl = ttl;
            b.renew_every = renew.min(ttl / 2);
            b.held.insert(
                slot,
                Held {
                    id: id.clone(),
                    expires: Instant::now()
                        + Duration::from_secs_f64(secs("expires_in_s", ttl.as_secs_f64())),
                    lost: None,
                },
            );
            b.stats.leases_granted += 1;
        }
        self.pending_band.remove(&slot);
        self.ensure_renewer();
        Ok(id)
    }

    fn ensure_renewer(&mut self) {
        if self.renewer_stop.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = RenewCtx {
            book: Arc::clone(&self.book),
            endpoint: self.cfg.endpoint.clone(),
            token: self.cfg.client.token.clone(),
            op_timeout: self.cfg.client.op_timeout,
            connect_timeout: self.cfg.client.connect_timeout,
            stop: Arc::clone(&stop),
        };
        if let Ok(handle) = std::thread::Builder::new()
            .name("fpaa-lease-renew".into())
            .spawn(move || renew_loop(ctx))
        {
            self.renewer_stop = Some(stop);
            self.renewer = Some(handle);
        }
    }
}

struct RenewCtx {
    book: Arc<Mutex<Book>>,
    endpoint: String,
    token: Option<String>,
    op_timeout: Duration,
    connect_timeout: Duration,
    stop: Arc<AtomicBool>,
}

/// Renews every held lease at the gateway's period; on stop, gives them
/// all back.
fn renew_loop(ctx: RenewCtx) {
    let Ok(http) = http_client(ctx.connect_timeout) else {
        return;
    };
    let token = ctx.token.as_deref();
    let mut last = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(25));
        if ctx.stop.load(Ordering::Relaxed) {
            let held: Vec<Held> = std::mem::take(&mut lock(&ctx.book).held)
                .into_values()
                .collect();
            for h in held.into_iter().filter(|h| h.lost.is_none()) {
                let _ = send(
                    &http,
                    Method::DELETE,
                    &format!("{}/fpaa/v1/leases/{}", ctx.endpoint, h.id),
                    token,
                    None,
                    Duration::from_secs(1),
                );
            }
            return;
        }
        let every = lock(&ctx.book).renew_every;
        if last.elapsed() < every {
            continue;
        }
        last = Instant::now();
        let ids: Vec<(FpaaSlot, String)> = lock(&ctx.book)
            .held
            .iter()
            .filter(|(_, h)| h.lost.is_none())
            .map(|(s, h)| (*s, h.id.clone()))
            .collect();
        for (slot, id) in ids {
            let r = send(
                &http,
                Method::POST,
                &format!("{}/fpaa/v1/leases/{id}/renew", ctx.endpoint),
                token,
                None,
                ctx.op_timeout,
            );
            let mut guard = lock(&ctx.book);
            let b = &mut *guard;
            let ttl = b.ttl;
            let Some(h) = b.held.get_mut(&slot).filter(|h| h.id == id) else {
                continue;
            };
            match r {
                Ok((v, _)) => {
                    let left = v
                        .get("expires_in_s")
                        .and_then(Value::as_f64)
                        .filter(|s| s.is_finite() && *s > 0.0)
                        .map_or(ttl, Duration::from_secs_f64);
                    h.expires = Instant::now() + left;
                    b.stats.renewals += 1;
                }
                Err(e)
                    if e.lease_gone()
                        || matches!(
                            e,
                            CallError::Status {
                                code: 401 | 403,
                                ..
                            }
                        ) =>
                {
                    h.lost = Some(format!("renewal refused: {e:?}"));
                    b.stats.leases_lost += 1;
                    b.stats.renewal_failures += 1;
                }
                Err(_) => {
                    b.stats.renewal_failures += 1;
                    if Instant::now() >= h.expires {
                        h.lost = Some("expired: renewals failed".into());
                        b.stats.leases_lost += 1;
                    }
                }
            }
        }
    }
}

impl Drop for RemoteFpaaBoard {
    fn drop(&mut self) {
        // The renewal thread gives the leases back and exits; wait for it
        // (bounded: one 1 s DELETE per held lease) so a node that is
        // shutting down frees its slots now instead of at TTL expiry.
        if let Some(stop) = &self.renewer_stop {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.renewer.take() {
            let _ = handle.join();
        }
    }
}

impl FpaaBoard for RemoteFpaaBoard {
    fn status(&mut self) -> Result<BoardStatus, BoardError> {
        let info = self.probe()?;
        if let Some(e) = &info.board_error {
            return Err(BoardError::Unreachable(format!(
                "{}: pika serve behind the gateway is unreachable: {e}",
                info.gateway_id
            )));
        }
        if info.stopped {
            return Err(BoardError::Refused(format!(
                "{}: leasing stopped by an operator (emergency stop)",
                info.gateway_id
            )));
        }
        Ok(BoardStatus {
            ready: info.ready,
            needs_heal: info.needs_heal,
            primary: info.primary,
        })
    }

    fn prepare(&mut self, slot: FpaaSlot, lo_hz: f64, hi_hz: f64) -> Result<(), BoardError> {
        if self.live(slot).is_ok() {
            return Ok(());
        }
        if self.cfg.mode == LeaseMode::Shared {
            // Whether the CAB can be shared depends on the value wanted:
            // lease it at the first write.
            self.pending_band.insert(slot, (lo_hz, hi_hz));
            return Ok(());
        }
        let id = self.take_lease(slot, (lo_hz, hi_hz), None)?;
        let timeout = self.cfg.client.op_timeout;
        let band = json!({"chip": slot.chip, "cab": slot.cab, "lo_hz": lo_hz, "hi_hz": hi_hz});
        if let Err(e) = self.call(
            Method::POST,
            &format!("/fpaa/v1/leases/{id}/band"),
            Some(&band),
            timeout,
            false,
        ) {
            let err = self.board_error("band", e, timeout);
            self.release(slot);
            return Err(err);
        }
        Ok(())
    }

    fn set_rhythm(&mut self, slot: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError> {
        let id = match self.live(slot) {
            Ok(id) => id,
            Err(e) => match self.pending_band.get(&slot).copied() {
                Some(band) if self.cfg.mode == LeaseMode::Shared => {
                    self.take_lease(slot, band, Some(hz))?
                }
                _ => return Err(e),
            },
        };
        let timeout = self.cfg.client.op_timeout;
        let body = if self.cfg.mode == LeaseMode::Shared {
            json!({"chip": slot.chip, "cab": slot.cab, "hz": hz, "tolerance_pct": self.cfg.tolerance_pct})
        } else {
            json!({"chip": slot.chip, "cab": slot.cab, "hz": hz})
        };
        match self.call(
            Method::POST,
            &format!("/fpaa/v1/leases/{id}/rhythm"),
            Some(&body),
            timeout,
            false,
        ) {
            Ok((v, _)) => parse_rhythm(hz, &v),
            Err(e) => {
                if e.lease_gone() {
                    self.mark_lost(slot, "the gateway no longer knows the lease");
                }
                Err(self.board_error("rhythm", e, timeout))
            }
        }
    }

    fn measure(&mut self, slot: FpaaSlot, expected_hz: f64) -> Result<Measurement, BoardError> {
        let chip = slot.chip;
        let id = self.live(slot)?;
        let timeout = self.cfg.client.measure_timeout;
        // Name the CAB to a gateway that lists pins (it measures each of a
        // chip's two outputs apart); an older one refuses the field and has
        // one measured CAB per chip anyway.
        let pin_aware = self
            .info
            .as_ref()
            .and_then(|i| i.slots.iter().find(|x| x.slot == slot))
            .is_some_and(|x| x.pin.is_some());
        let body = if pin_aware {
            json!({"chip": chip, "cab": slot.cab, "expected_hz": expected_hz})
        } else {
            json!({"chip": chip, "expected_hz": expected_hz})
        };
        let (v, elapsed_ms) = match self.call(
            Method::POST,
            &format!("/fpaa/v1/leases/{id}/measure"),
            Some(&body),
            timeout,
            true,
        ) {
            Ok(r) => r,
            Err(e) => {
                if e.lease_gone() {
                    let slots: Vec<FpaaSlot> = lock(&self.book)
                        .held
                        .iter()
                        .filter(|(_, h)| h.id == id)
                        .map(|(s, _)| *s)
                        .collect();
                    for s in slots {
                        self.mark_lost(s, "the gateway no longer knows the lease");
                    }
                }
                return Err(self.board_error("measure", e, timeout));
            }
        };
        let hz = v
            .get("hz")
            .or_else(|| v.get("freq_hz"))
            .and_then(Value::as_f64)
            .filter(|h| h.is_finite() && *h > 0.0)
            .ok_or_else(|| BoardError::Protocol(format!("{}: measure reply {v}", self.name())))?;
        let uncertainty_hz = v
            .get("uncertainty_hz")
            .and_then(Value::as_f64)
            .filter(|u| u.is_finite() && *u >= 0.0)
            .unwrap_or(FPAA_MEASURE_SD_FRACTION * hz);
        let gateway_ms = v
            .get("gateway_ms")
            .and_then(Value::as_f64)
            .filter(|g| g.is_finite() && *g >= 0.0)
            .unwrap_or(0.0);
        let transport_ms = (elapsed_ms - gateway_ms).max(0.0);
        // A shared circuit's measurement may be reused from another
        // consumer's request: it is that much older.
        let cached_ms = v
            .get("cached_age_ms")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .unwrap_or(0.0);
        let transport_ms = transport_ms + cached_ms;
        Ok(Measurement {
            hz,
            uncertainty_hz,
            age_ms: quantise_up(
                transport_ms.max(f64::EPSILON),
                self.cfg.client.staleness_quantum_ms,
            ),
        })
    }

    fn describe(&self) -> String {
        match &self.info {
            Some(i) => format!(
                "FPAA gateway {} at {} (host {}{})",
                i.gateway_id,
                self.cfg.endpoint,
                i.host,
                if i.hardware { "" } else { ", SIMULATED" }
            ),
            None => format!("FPAA gateway at {}", self.cfg.endpoint),
        }
    }

    fn is_hardware(&self) -> bool {
        // Never claim hardware before the gateway has said so.
        self.info.as_ref().is_some_and(|i| i.hardware)
    }

    fn release(&mut self, slot: FpaaSlot) {
        self.pending_band.remove(&slot);
        let held = lock(&self.book).held.remove(&slot);
        let Some(h) = held else {
            return;
        };
        lock(&self.book).stats.releases += 1;
        if h.lost.is_some() {
            return;
        }
        let _ = self.call(
            Method::DELETE,
            &format!("/fpaa/v1/leases/{}", h.id),
            None,
            Duration::from_secs(1),
            false,
        );
    }

    fn locate(&self, chip: usize) -> Option<ChipLocation> {
        let i = self.info.as_ref()?;
        let s = i.slot(chip)?;
        Some(ChipLocation {
            board_id: s.board_id.clone(),
            host: i.host.clone(),
            endpoint: Some(self.cfg.endpoint.clone()),
            local_chip: s.local_chip,
            hardware: i.hardware,
            primary: i
                .board(&s.board_id)
                .and_then(|b| b.primary.clone())
                .or_else(|| i.primary.clone()),
            description: format!("{} ({})", s.board_id, self.describe()),
        })
    }

    fn links(&self) -> Vec<BoardLink> {
        let Some(i) = &self.info else {
            return Vec::new();
        };
        // One link per board of the stack: they share the gateway's round
        // trip.
        let mut boards: Vec<String> = i.boards.iter().map(|b| b.board_id.clone()).collect();
        for s in &i.slots {
            if !boards.contains(&s.board_id) {
                boards.push(s.board_id.clone());
            }
        }
        boards
            .into_iter()
            .map(|board_id| BoardLink {
                usable: !i.stopped
                    && i.board(&board_id)
                        .map_or(i.ready && !i.needs_heal, |b| b.usable),
                slots: i.slots.iter().filter(|s| s.board_id == board_id).count(),
                board_id,
                host: i.host.clone(),
                endpoint: Some(self.cfg.endpoint.clone()),
                same_host: crate::gateway::short_host(&self.cfg.node_host) == i.host,
                rtt_ms: self.rtt_ms,
                hardware: i.hardware,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staleness_rounds_up_to_the_quantum() {
        assert_eq!(quantise_up(0.0, 5.0), 0.0);
        assert_eq!(quantise_up(0.3, 5.0), 5.0);
        assert_eq!(quantise_up(5.0, 5.0), 5.0);
        assert_eq!(quantise_up(5.1, 5.0), 10.0);
        assert_eq!(quantise_up(2.5, 0.0), 2.5);
        assert_eq!(quantise_up(f64::NAN, 5.0), 0.0);
    }

    #[test]
    fn gateway_status_parses() {
        let v = json!({
            "gateway_id": "pika-host", "host": "pika-host", "hardware": true,
            "board": {"ready": true, "needs_heal": false, "primary": "fnv1a64:x", "error": null},
            "boards": [
                {"board_id": "pika-host:0", "usable": true, "primary": "p0"},
                {"board_id": "pika-host:1", "usable": false, "needs_heal": true},
            ],
            "slots": [
                {"chip": 0, "cab": 1, "board_id": "pika-host:0", "local_chip": 0,
                 "circuit": "sine_oscillator", "measurable": true, "state": "free"},
                {"chip": 4, "cab": 1, "board_id": "pika-host:1", "local_chip": 0,
                 "circuit": "sine_oscillator", "measurable": true, "state": "shared",
                 "nodes": ["cpu-b", "cpu-c"]},
            ],
            "reach_hz": [0.5, 120.0], "stopped": false
        });
        let i = parse_gateway_status(&v).unwrap();
        assert_eq!(i.gateway_id, "pika-host");
        assert_eq!(i.slots.len(), 2);
        assert!(
            i.slots.iter().all(|s| s.pin.is_none()),
            "an older gateway lists no pins"
        );
        assert!(i.hardware && i.ready && !i.needs_heal);
        assert_eq!(i.reach_hz, Some((0.5, 120.0)));
        assert_eq!(i.slot(4).unwrap().local_chip, 0);
        assert!(i.slot(4).unwrap().shared);
        assert_eq!(i.slot(4).unwrap().nodes.len(), 2);
        assert!(i.chip_usable(0).is_ok());
        assert!(i.chip_usable(4).unwrap_err().contains("heal"));
        assert!(i.chip_usable(9).is_err());
        // A single-board gateway without board fields still parses.
        let old = parse_gateway_status(&json!({
            "board_id": "x-pika", "host": "x", "slots": [{"chip": 2, "cab": 1}]
        }))
        .unwrap();
        assert_eq!(old.slot(2).unwrap().board_id, "x:0");
        assert!(parse_gateway_status(&json!({"board_id": "x"})).is_err());
        assert!(parse_gateway_status(&json!({"gateway_id": "a b", "host": "x"})).is_err());
        let cfg = ClientConfig {
            token: Some("secret-token".into()),
            ..ClientConfig::default()
        };
        assert!(!format!("{cfg:?}").contains("secret-token"));
    }
}
