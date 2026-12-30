// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `fpaa-gateway`: one per FPAA host. It puts the host's FPAA boards on the
//! network for AARNN nodes anywhere, without giving the network the boards.
//!
//! - **Boards.** A host may carry a stack of Pi.Ka HATs (up to
//!   `FPAA_GATEWAY_STACK_MAX`, 8 by default). Each board has its own
//!   `pika serve` (or one service addresses several, when it declares
//!   that), its own worker thread and its own health. Board ids are
//!   `host:index`; the gateway numbers chips across its boards (board `b`'s
//!   chip `c` is gateway chip `b * chips_per_board + c`) and every slot it
//!   reports names its board and local chip.
//! - **Safety.** Every `pika serve` stays loopback-only and keeps owning its
//!   board, its safety rules and its local auto-heal; the gateway refuses a
//!   non-loopback address. Only four operations are ever forwarded:
//!   `status`, `band` (when allowed), `rhythm` and `measure`. There is no
//!   route, and no internal operation, for programming, healing, sweeping
//!   or raw updates.
//! - **Resources.** Capacity is counted in CABs with the circuit each holds
//!   (configurable, listed in the status), so several circuits, different
//!   or identical, run on one chip for several nodes at once
//!   ([`crate::lease`]: packing, shared leases with agreement, explicit
//!   time division).
//! - **Leases.** A node drives CABs only through a lease: TTL with
//!   renewal, released explicitly or on expiry, queued fairly.
//! - **Access.** Every request is authenticated with the `service_access`
//!   contract (`fpaa:observe`, `fpaa:use`, `fpaa:control`;
//!   [`crate::access`]), rate-limited, size-capped and validated.
//! - **Visibility (spec INV-017).** Leases are listed in the status and in
//!   the heartbeats to the AMES hub; `fpaa:control` can revoke any lease or
//!   stop all leasing.
//! - **Bounded work.** A request waits in its board's bounded queue; one
//!   that cannot start within its deadline is refused and never sent late,
//!   and a write whose lease ended while it queued is dropped.
//! - **The hub** gets one heartbeat per board on its own task with a
//!   timeout: a missing hub never blocks the gateway.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aarnn_an231::client::PikaClient;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::access::{AuthError, AuthMode, Authenticator, Level, Principal, parse_dev_tokens};
use crate::board::FpaaSlot;
use crate::catalogue::{Catalogue, FPAA_MEASURE_SD_FRACTION, SINE_OSCILLATOR};
use crate::lease::{
    CABS_PER_CHIP, CabSpec, Io5Pin, LeaseError, LeaseMode, LeasePolicy, LeaseRequest, LeaseTable,
};
use crate::mock_pika::{MockPika, MockPikaConfig};

pub const DEFAULT_LISTEN: &str = "0.0.0.0:7980";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Pi.Ka HATs one Raspberry Pi can stack (owner's figure; configurable).
pub const DEFAULT_STACK_MAX: usize = 8;

/// `raw` is a usable node, host, board or circuit name: 1..=`max`
/// characters of `[A-Za-z0-9._:-]`.
pub fn valid_name(raw: &str, max: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
}

fn valid_lease_id(raw: &str) -> bool {
    raw.len() == 33
        && raw.starts_with('L')
        && raw[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// This machine's name (`/proc/sys/kernel/hostname`, `HOSTNAME`, or
/// `localhost`), lower case and without the domain.
pub fn local_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|h| short_host(&h))
        .filter(|h| valid_name(h, 253))
        .unwrap_or_else(|| "localhost".into())
}

/// A host name without its domain, lower case.
pub fn short_host(raw: &str) -> String {
    let h = raw.trim().to_ascii_lowercase();
    if h.parse::<std::net::IpAddr>().is_ok() {
        return h;
    }
    h.split('.').next().unwrap_or("").to_string()
}

fn unix_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn new_lease_id() -> String {
    let mut buf = [0u8; 16];
    if getrandom::fill(&mut buf).is_err() {
        // No OS randomness: still unique, and a lease id is never the
        // credential (the owning principal is checked on every use).
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        buf = t.to_le_bytes();
    }
    let mut s = String::with_capacity(33);
    s.push('L');
    for b in buf {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Backend {
    /// The host's `pika serve` instances (hardware).
    Pika,
    /// Built-in stand-ins for `pika serve` with the simulated board's error
    /// model, one per board; the gateway reports itself as simulated.
    Simulated { seed: u64, boards: usize },
}

/// One `pika serve` the gateway forwards to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PikaTarget {
    pub addr: String,
    /// The board index on a service that addresses several boards (sent as
    /// `"board"` in every request); `None`: the service owns one board.
    pub service_board: Option<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubConfig {
    pub url: String,
    pub token_file: Option<PathBuf>,
    pub interval: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthConfig {
    /// `service_access` (default), `dev_token` or `off`.
    pub mode: String,
    pub customers_api_base: Option<String>,
    pub dev_token_file: Option<PathBuf>,
    pub customers_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GatewayConfig {
    pub listen: SocketAddr,
    /// One per board, in stack order.
    pub pika: Vec<PikaTarget>,
    /// The `pika serve` build accepts a `"board"` field (one service for
    /// several boards). Off until that exists: an older service would
    /// ignore the field and drive board 0.
    pub multiboard_service: bool,
    pub backend: Backend,
    pub host: String,
    pub advertise_url: Option<String>,
    /// The CAB layout of each board (local chips), the same on every board.
    pub cabs: Vec<CabSpec>,
    pub stack_max: usize,
    pub reach_hz: (f64, f64),
    pub allow_band: bool,
    pub lease: LeasePolicy,
    pub auth: AuthConfig,
    pub rate_per_s: f64,
    pub rate_burst: f64,
    pub body_limit: usize,
    pub pika_timeout: Duration,
    /// How long a request may wait for its board before it is refused.
    pub queue_wait: Duration,
    pub queue_depth: usize,
    pub status_every: Duration,
    pub hub: Option<HubConfig>,
}

/// The Pi.Ka primary today: one measured sine oscillator in CAB 1 of each
/// of the four chips.
pub fn default_cabs() -> Vec<CabSpec> {
    (0..4)
        .map(|chip| CabSpec {
            slot: FpaaSlot { chip, cab: 1 },
            circuit: SINE_OSCILLATOR.into(),
            measurable: true,
            pin: None,
        })
        .collect()
}

/// The two-slot primary (`aarnn_an231::routing::two_slot_primary`): on
/// each of `chips` chips a measured sine oscillator in CAB 2 on IO5P and
/// one in CAB 3 on IO5N, so a Pi.Ka offers eight measured rhythms.
pub fn two_slot_cabs(chips: usize) -> Vec<CabSpec> {
    (0..chips)
        .flat_map(|chip| {
            [(2, Io5Pin::P), (3, Io5Pin::N)].map(|(cab, pin)| CabSpec {
                slot: FpaaSlot { chip, cab },
                circuit: SINE_OSCILLATOR.into(),
                measurable: true,
                pin: Some(pin),
            })
        })
        .collect()
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN.parse().expect("default listen address"),
            pika: vec![PikaTarget {
                addr: aarnn_an231::client::DEFAULT_ADDR.into(),
                service_board: None,
            }],
            multiboard_service: false,
            backend: Backend::Pika,
            host: local_hostname(),
            advertise_url: None,
            cabs: default_cabs(),
            stack_max: DEFAULT_STACK_MAX,
            reach_hz: (0.5, 120.0),
            allow_band: false,
            lease: LeasePolicy::default(),
            auth: AuthConfig {
                mode: "service_access".into(),
                customers_api_base: None,
                dev_token_file: None,
                customers_timeout: Duration::from_millis(3000),
            },
            rate_per_s: 20.0,
            rate_burst: 60.0,
            body_limit: 16 * 1024,
            pika_timeout: Duration::from_secs(15),
            queue_wait: Duration::from_secs(3),
            queue_depth: 16,
            status_every: Duration::from_secs(2),
            hub: None,
        }
    }
}

/// `chip:cab[=circuit[:measured|:io5p|:io5n]]`, comma-separated (a bare
/// `chip:cab` is a measured sine oscillator; `io5p`/`io5n` name the pin a
/// measured CAB is read on, needed for a second measured CAB on a chip), or
/// `two-slot` for [`two_slot_cabs`] on four chips.
pub fn parse_cabs(raw: &str) -> Result<Vec<CabSpec>, String> {
    if matches!(raw.trim(), "two-slot" | "two_slot") {
        return Ok(two_slot_cabs(4));
    }
    let mut out = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (pos, circuit) = match item.split_once('=') {
            Some((p, c)) => (p, Some(c)),
            None => (item, None),
        };
        let (chip, cab) = pos.split_once(':').unwrap_or((pos, "1"));
        let chip: usize = chip
            .trim()
            .parse()
            .map_err(|_| format!("CAB {item:?}: chip must be a number"))?;
        let cab: u8 = cab
            .trim()
            .parse()
            .map_err(|_| format!("CAB {item:?}: CAB must be a number"))?;
        if chip >= 64 || !(1..=CABS_PER_CHIP as u8).contains(&cab) {
            return Err(format!("CAB {item:?}: chip 0-63, CAB 1-4"));
        }
        let (circuit, measurable, pin) = match circuit {
            None => (SINE_OSCILLATOR.to_string(), true, None),
            Some(c) => match c.trim().split_once(':') {
                Some((name, "measured")) => (name.to_string(), true, None),
                Some((name, flag)) => match flag.parse::<Io5Pin>() {
                    Ok(pin) => (name.to_string(), true, Some(pin)),
                    Err(_) => {
                        return Err(format!(
                            "CAB {item:?}: unknown flag {flag:?} (measured, io5p, io5n)"
                        ));
                    }
                },
                None => (c.trim().to_string(), false, None),
            },
        };
        if !valid_name(&circuit, 64) {
            return Err(format!("CAB {item:?}: circuit name [A-Za-z0-9._:-]"));
        }
        out.push(CabSpec {
            slot: FpaaSlot { chip, cab },
            circuit,
            measurable,
            pin,
        });
    }
    Ok(out)
}

/// `ADDR[#board=K]`, comma-separated.
pub fn parse_pika_targets(raw: &str) -> Result<Vec<PikaTarget>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| {
            let (addr, rest) = match item.split_once('#') {
                Some((a, r)) => (a.trim(), Some(r.trim())),
                None => (item, None),
            };
            let service_board = match rest {
                None => None,
                Some(r) => Some(
                    r.strip_prefix("board=")
                        .and_then(|k| k.parse::<u8>().ok())
                        .ok_or_else(|| format!("pika target {item:?}: ADDR[#board=K]"))?,
                ),
            };
            Ok(PikaTarget {
                addr: addr.to_string(),
                service_board,
            })
        })
        .collect()
}

fn parse_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn secs(raw: &str, name: &str) -> Result<Duration, String> {
    let v: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("{name}: not a number of seconds"))?;
    if !(v.is_finite() && v > 0.0 && v < 86_400.0) {
        return Err(format!("{name}: must be between 0 and 86400 s"));
    }
    Ok(Duration::from_secs_f64(v))
}

fn number<T: std::str::FromStr>(raw: &str, name: &str) -> Result<T, String> {
    raw.trim()
        .parse()
        .map_err(|_| format!("{name}: not a valid number"))
}

fn is_loopback_addr(addr: &str) -> bool {
    match addr.to_socket_addrs() {
        Ok(addrs) => {
            let addrs: Vec<SocketAddr> = addrs.collect();
            !addrs.is_empty() && addrs.iter().all(|a| a.ip().is_loopback())
        }
        Err(_) => false,
    }
}

impl GatewayConfig {
    /// From the process environment (see the crate README for the names).
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut c = Self::default();
        if let Some(v) = get("FPAA_GATEWAY_LISTEN") {
            c.listen = v
                .trim()
                .parse()
                .map_err(|_| format!("FPAA_GATEWAY_LISTEN: not an address: {v:?}"))?;
        }
        if let Some(v) = get("FPAA_GATEWAY_PIKA_ADDRS") {
            c.pika = parse_pika_targets(&v)?;
        } else if let Some(v) = get("FPAA_GATEWAY_PIKA_ADDR") {
            c.pika = parse_pika_targets(&v)?;
        }
        if let Some(v) = get("FPAA_GATEWAY_PIKA_MULTIBOARD") {
            c.multiboard_service = parse_bool(&v);
        }
        let sim_boards = match get("FPAA_GATEWAY_SIM_BOARDS") {
            Some(v) => number(&v, "FPAA_GATEWAY_SIM_BOARDS")?,
            None => 1,
        };
        if let Some(v) = get("FPAA_GATEWAY_BACKEND") {
            let v = v.trim().to_ascii_lowercase();
            c.backend = match v.split_once(':').unwrap_or((v.as_str(), "")) {
                ("pika", _) => Backend::Pika,
                ("sim", seed) => Backend::Simulated {
                    seed: if seed.is_empty() {
                        1
                    } else {
                        number(seed, "FPAA_GATEWAY_BACKEND sim:SEED")?
                    },
                    boards: sim_boards,
                },
                _ => {
                    return Err(format!(
                        "FPAA_GATEWAY_BACKEND: pika | sim[:SEED], not {v:?}"
                    ));
                }
            };
        }
        if let Some(v) = get("FPAA_GATEWAY_HOST") {
            c.host = short_host(&v);
        }
        if let Some(v) = get("FPAA_GATEWAY_ADVERTISE_URL") {
            c.advertise_url = Some(v.trim().trim_end_matches('/').to_string());
        }
        if let Some(v) = get("FPAA_GATEWAY_CABS") {
            c.cabs = parse_cabs(&v)?;
        } else if let Some(v) = get("FPAA_GATEWAY_SLOTS") {
            c.cabs = parse_cabs(&v)?;
        }
        if let Some(v) = get("FPAA_GATEWAY_STACK_MAX") {
            c.stack_max = number(&v, "FPAA_GATEWAY_STACK_MAX")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_REACH_HZ") {
            let (lo, hi) = v.split_once(',').ok_or("FPAA_GATEWAY_REACH_HZ: LO,HI")?;
            c.reach_hz = (
                number(lo, "FPAA_GATEWAY_REACH_HZ")?,
                number(hi, "FPAA_GATEWAY_REACH_HZ")?,
            );
        }
        if let Some(v) = get("FPAA_GATEWAY_ALLOW_BAND") {
            c.allow_band = parse_bool(&v);
        }
        if let Some(v) = get("FPAA_GATEWAY_LEASE_TTL_S") {
            c.lease.ttl_ms = secs(&v, "FPAA_GATEWAY_LEASE_TTL_S")?.as_millis() as u64;
        }
        if let Some(v) = get("FPAA_GATEWAY_RENEW_S") {
            c.lease.renew_ms = secs(&v, "FPAA_GATEWAY_RENEW_S")?.as_millis() as u64;
        }
        if let Some(v) = get("FPAA_GATEWAY_RESERVE_S") {
            c.lease.reserve_ms = secs(&v, "FPAA_GATEWAY_RESERVE_S")?.as_millis() as u64;
        }
        if let Some(v) = get("FPAA_GATEWAY_MAX_SLOTS_PER_NODE") {
            c.lease.max_slots_per_node = number(&v, "FPAA_GATEWAY_MAX_SLOTS_PER_NODE")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_SHARE_REUSE_MS") {
            c.lease.share_measure_reuse_ms = number(&v, "FPAA_GATEWAY_SHARE_REUSE_MS")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_TDM") {
            c.lease.tdm_enabled = parse_bool(&v);
        }
        if let Some(v) = get("FPAA_GATEWAY_TDM_MAX_OVERHEAD") {
            c.lease.tdm_max_overhead = number(&v, "FPAA_GATEWAY_TDM_MAX_OVERHEAD")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_AUTH_MODE") {
            c.auth.mode = v.trim().to_ascii_lowercase();
        }
        c.auth.customers_api_base = get("FPAA_GATEWAY_CUSTOMERS_API_BASE")
            .map(|v| v.trim().trim_end_matches('/').to_string());
        c.auth.dev_token_file = get("FPAA_GATEWAY_DEV_TOKEN_FILE").map(PathBuf::from);
        if let Some(v) = get("FPAA_GATEWAY_CUSTOMERS_TIMEOUT_MS") {
            c.auth.customers_timeout =
                Duration::from_millis(number(&v, "FPAA_GATEWAY_CUSTOMERS_TIMEOUT_MS")?);
        }
        if let Some(v) = get("FPAA_GATEWAY_RATE_PER_S") {
            c.rate_per_s = number(&v, "FPAA_GATEWAY_RATE_PER_S")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_RATE_BURST") {
            c.rate_burst = number(&v, "FPAA_GATEWAY_RATE_BURST")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_BODY_LIMIT_BYTES") {
            c.body_limit = number(&v, "FPAA_GATEWAY_BODY_LIMIT_BYTES")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_PIKA_TIMEOUT_S") {
            c.pika_timeout = secs(&v, "FPAA_GATEWAY_PIKA_TIMEOUT_S")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_QUEUE_WAIT_S") {
            c.queue_wait = secs(&v, "FPAA_GATEWAY_QUEUE_WAIT_S")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_QUEUE_DEPTH") {
            c.queue_depth = number(&v, "FPAA_GATEWAY_QUEUE_DEPTH")?;
        }
        if let Some(v) = get("FPAA_GATEWAY_STATUS_S") {
            c.status_every = secs(&v, "FPAA_GATEWAY_STATUS_S")?;
        }
        if let Some(url) = get("AMES_HUB_URL") {
            c.hub = Some(HubConfig {
                url: url.trim().trim_end_matches('/').to_string(),
                token_file: get("AMES_HUB_TOKEN_FILE").map(PathBuf::from),
                interval: match get("FPAA_GATEWAY_HEARTBEAT_S") {
                    Some(v) => secs(&v, "FPAA_GATEWAY_HEARTBEAT_S")?,
                    None => Duration::from_secs(10),
                },
            });
        }
        if c.lease.max_slots_per_node == usize::MAX {
            c.lease.max_slots_per_node = c.cabs.len() * c.board_count();
        }
        c.validate()?;
        Ok(c)
    }

    /// Boards on this host.
    pub fn board_count(&self) -> usize {
        match &self.backend {
            Backend::Pika => self.pika.len(),
            Backend::Simulated { boards, .. } => *boards,
        }
    }

    /// `host:index`.
    pub fn board_id(&self, index: usize) -> String {
        format!("{}:{index}", self.host)
    }

    /// Chips per board (the layout's highest chip + 1).
    pub fn chips_per_board(&self) -> usize {
        self.cabs
            .iter()
            .map(|c| c.slot.chip)
            .max()
            .map_or(0, |m| m + 1)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.stack_max == 0 || self.stack_max > 64 {
            return Err("FPAA_GATEWAY_STACK_MAX: 1-64".into());
        }
        let boards = self.board_count();
        if boards == 0 || boards > self.stack_max {
            return Err(format!(
                "{boards} boards configured; 1 to FPAA_GATEWAY_STACK_MAX ({}) allowed",
                self.stack_max
            ));
        }
        if self.backend == Backend::Pika {
            for t in &self.pika {
                if !is_loopback_addr(&t.addr) {
                    return Err(format!(
                        "pika serve address {:?} is not loopback: pika serve owns its board and \
                         must stay on the board's host; run the gateway there",
                        t.addr
                    ));
                }
                if t.service_board.is_some() && !self.multiboard_service {
                    return Err(format!(
                        "{}#board=..: one pika serve for several boards needs a build that takes \
                         a board field (FPAA_GATEWAY_PIKA_MULTIBOARD=1); an older one would drive \
                         board 0 for every request",
                        t.addr
                    ));
                }
            }
            let distinct: BTreeSet<(&str, Option<u8>)> = self
                .pika
                .iter()
                .map(|t| (t.addr.as_str(), t.service_board))
                .collect();
            if distinct.len() != self.pika.len() {
                return Err("a pika serve target is listed twice".into());
            }
        }
        match self.auth.mode.as_str() {
            "off" if !self.listen.ip().is_loopback() => {
                return Err(
                    "FPAA_GATEWAY_AUTH_MODE=off is only accepted on a loopback listener".into(),
                );
            }
            "off" => {}
            "dev_token" if self.auth.dev_token_file.is_none() => {
                return Err("dev_token auth needs FPAA_GATEWAY_DEV_TOKEN_FILE".into());
            }
            "dev_token" => {}
            "service_access" => match &self.auth.customers_api_base {
                Some(b) if b.starts_with("http://") || b.starts_with("https://") => {}
                _ => {
                    return Err(
                        "service_access auth needs FPAA_GATEWAY_CUSTOMERS_API_BASE (http[s]://...)"
                            .into(),
                    );
                }
            },
            other => {
                return Err(format!(
                    "FPAA_GATEWAY_AUTH_MODE: service_access | dev_token | off, not {other:?}"
                ));
            }
        }
        if !valid_name(&self.host, 253) {
            return Err("host must be [A-Za-z0-9._:-]".into());
        }
        if self.cabs.is_empty() || self.cabs.len() > 64 {
            return Err("FPAA_GATEWAY_CABS: 1-64 CABs per board".into());
        }
        let mut measured = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for c in &self.cabs {
            if !seen.insert(c.slot) {
                return Err(format!(
                    "FPAA_GATEWAY_CABS lists chip {} CAB {} twice",
                    c.slot.chip, c.slot.cab
                ));
            }
            if let Some((chip, pin)) = c.output()
                && !measured.insert((chip, pin))
            {
                return Err(format!(
                    "chip {chip} has two measured CABs on {pin}; pika serve measures one \
                     oscillator per output (name the other's pin, io5n, for a two-slot primary)"
                ));
            }
        }
        let (lo, hi) = self.reach_hz;
        if !(lo.is_finite() && hi.is_finite() && lo > 0.0 && lo < hi && hi <= 100_000.0) {
            return Err("FPAA_GATEWAY_REACH_HZ: 0 < LO < HI".into());
        }
        if self.lease.ttl_ms < 100
            || self.lease.renew_ms == 0
            || self.lease.renew_ms >= self.lease.ttl_ms
        {
            return Err("lease TTL must exceed the renewal period (and be at least 0.1 s)".into());
        }
        if self.lease.max_slots_per_node == 0 {
            return Err("FPAA_GATEWAY_MAX_SLOTS_PER_NODE must be at least 1".into());
        }
        if !(0.0..=1.0).contains(&self.lease.tdm_max_overhead) {
            return Err("FPAA_GATEWAY_TDM_MAX_OVERHEAD: 0-1".into());
        }
        if self.body_limit < 256 || self.body_limit > 1 << 20 {
            return Err("FPAA_GATEWAY_BODY_LIMIT_BYTES: 256 B to 1 MiB".into());
        }
        if self.queue_depth == 0 || self.queue_depth > 1024 {
            return Err("FPAA_GATEWAY_QUEUE_DEPTH: 1-1024".into());
        }
        if let Some(h) = &self.hub
            && !(h.url.starts_with("http://") || h.url.starts_with("https://"))
        {
            return Err("AMES_HUB_URL must be http[s]://".into());
        }
        Ok(())
    }

    /// The URL nodes reach this gateway at.
    pub fn endpoint(&self, bound: SocketAddr) -> String {
        if let Some(u) = &self.advertise_url {
            return u.clone();
        }
        let host = if bound.ip().is_unspecified() {
            self.host.clone()
        } else {
            match bound.ip() {
                std::net::IpAddr::V6(ip) => format!("[{ip}]"),
                ip => ip.to_string(),
            }
        };
        format!("http://{host}:{}", bound.port())
    }

    fn auth_mode(&self) -> Result<AuthMode, String> {
        Ok(match self.auth.mode.as_str() {
            "off" => AuthMode::Off,
            "dev_token" => {
                let path = self
                    .auth
                    .dev_token_file
                    .as_ref()
                    .ok_or("dev_token auth needs FPAA_GATEWAY_DEV_TOKEN_FILE")?;
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                AuthMode::DevTokens(parse_dev_tokens(&text)?)
            }
            _ => AuthMode::ServiceAccess {
                session_url: format!(
                    "{}/api/session",
                    self.auth.customers_api_base.clone().unwrap_or_default()
                ),
                timeout: self.auth.customers_timeout,
            },
        })
    }

    /// A summary without secrets (`fpaa-gateway --check`).
    pub fn summary(&self) -> Value {
        json!({
            "listen": self.listen.to_string(),
            "backend": match &self.backend {
                Backend::Pika => "pika serve".to_string(),
                Backend::Simulated { seed, boards } => format!("simulated ({boards} boards, seed {seed})"),
            },
            "boards": (0..self.board_count()).map(|i| json!({
                "board_id": self.board_id(i),
                "pika": (self.backend == Backend::Pika)
                    .then(|| self.pika.get(i))
                    .flatten()
                    .map(|t| json!({"addr": t.addr, "service_board": t.service_board})),
            })).collect::<Vec<_>>(),
            "stack_max": self.stack_max,
            "host": self.host,
            "advertise_url": self.advertise_url,
            "cabs_per_board": self.cabs,
            "reach_hz": [self.reach_hz.0, self.reach_hz.1],
            "allow_band": self.allow_band,
            "lease": self.lease,
            "auth_mode": self.auth.mode,
            "customers_api_base": self.auth.customers_api_base,
            "rate_per_s": self.rate_per_s,
            "rate_burst": self.rate_burst,
            "body_limit": self.body_limit,
            "queue_depth": self.queue_depth,
            "hub": self.hub.as_ref().map(|h| json!({
                "url": h.url, "interval_s": h.interval.as_secs_f64(),
                "token_file": h.token_file.as_ref().map(|p| p.display().to_string()),
            })),
        })
    }
}

// ---------------------------------------------------------------------------
// Board workers
// ---------------------------------------------------------------------------

/// The only operations the gateway can send to `pika serve` (chips are the
/// board's own).
#[derive(Debug, Clone, Copy)]
enum PikaOp {
    Status,
    Band {
        chip: usize,
        cab: u8,
        lo: f64,
        hi: f64,
    },
    Rhythm {
        chip: usize,
        cab: u8,
        hz: f64,
    },
    Measure {
        chip: usize,
        /// The CAB whose oscillator is measured; the service reads the pin
        /// its record routes that CAB to (a service older than routes
        /// ignores it and reads IO5P).
        cab: u8,
        /// The pin the gateway's configuration expects; the service refuses
        /// when its record disagrees.
        pin: Option<Io5Pin>,
        expected_hz: f64,
    },
}

impl PikaOp {
    fn name(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Band { .. } => "band",
            Self::Rhythm { .. } => "rhythm",
            Self::Measure { .. } => "measure",
        }
    }

    fn request(&self, board: Option<u8>) -> Value {
        let mut v = match *self {
            Self::Status => json!({"op": "status"}),
            Self::Band { chip, cab, lo, hi } => {
                json!({"op": "band", "chip": chip, "cab": cab, "lo": lo, "hi": hi})
            }
            Self::Rhythm { chip, cab, hz } => {
                json!({"op": "rhythm", "chip": chip, "cab": cab, "freq": hz})
            }
            Self::Measure {
                chip,
                cab,
                pin,
                expected_hz,
            } => {
                let mut v =
                    json!({"op": "measure", "chip": chip, "cab": cab, "expected_hz": expected_hz});
                if let (Some(pin), Some(o)) = (pin, v.as_object_mut()) {
                    o.insert("pin".into(), json!(pin));
                }
                v
            }
        };
        if let (Some(b), Some(o)) = (board, v.as_object_mut()) {
            o.insert("board".into(), json!(b));
        }
        v
    }
}

struct PikaJob {
    op: PikaOp,
    lease: Option<String>,
    start_by: Instant,
    reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

#[derive(Debug)]
enum PortError {
    Busy,
    Failed(String),
    TimedOut,
}

struct PikaPort {
    tx: SyncSender<PikaJob>,
}

fn pika_worker(
    rx: Receiver<PikaJob>,
    target: PikaTarget,
    timeout: Duration,
    leases: Arc<Mutex<LeaseTable>>,
    epoch: Instant,
) {
    let mut client = PikaClient::new(&target.addr, timeout);
    while let Ok(job) = rx.recv() {
        if Instant::now() > job.start_by {
            let _ = job
                .reply
                .send(Err("waited too long for the board; not sent".into()));
            continue;
        }
        if let Some(id) = &job.lease {
            let now_ms = epoch.elapsed().as_millis() as u64;
            let live = leases
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .live(id, now_ms);
            if !live {
                let _ = job
                    .reply
                    .send(Err("lease ended before the board was free; not sent".into()));
                continue;
            }
        }
        let result = client
            .request(&job.op.request(target.service_board))
            .map_err(|e| format!("{}: {e}", job.op.name()));
        let _ = job.reply.send(result);
    }
}

impl PikaPort {
    async fn call(
        &self,
        op: PikaOp,
        lease: Option<String>,
        queue_wait: Duration,
        exec: Duration,
    ) -> Result<Value, PortError> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        let job = PikaJob {
            op,
            lease,
            start_by: Instant::now() + queue_wait,
            reply,
        };
        match self.tx.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(PortError::Busy),
            Err(TrySendError::Disconnected(_)) => {
                return Err(PortError::Failed("board worker stopped".into()));
            }
        }
        match tokio::time::timeout(queue_wait + exec + Duration::from_secs(1), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(PortError::Failed(e)),
            Ok(Err(_)) => Err(PortError::Failed("board worker dropped the request".into())),
            Err(_) => Err(PortError::TimedOut),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct BoardCache {
    checked: Option<Instant>,
    unix_s: f64,
    ready: bool,
    needs_heal: bool,
    primary: Option<String>,
    error: Option<String>,
}

impl BoardCache {
    fn usable(&self) -> Result<(), String> {
        if self.checked.is_none() {
            return Err("board status not read yet".into());
        }
        if let Some(e) = &self.error {
            return Err(format!("pika serve unreachable: {e}"));
        }
        if !self.ready {
            return Err("board not ready (chips not configured or not clocked)".into());
        }
        if self.needs_heal {
            return Err("board needs a heal (pika serve heals it locally)".into());
        }
        Ok(())
    }
}

/// One Pi.Ka on this host.
struct BoardUnit {
    index: usize,
    board_id: String,
    backend: String,
    chip_offset: usize,
    chips: usize,
    port: PikaPort,
    cache: Mutex<BoardCache>,
}

impl BoardUnit {
    fn cache(&self) -> BoardCache {
        self.cache.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn holds(&self, chip: usize) -> bool {
        chip >= self.chip_offset && chip < self.chip_offset + self.chips
    }
}

// ---------------------------------------------------------------------------
// State, limits and metrics
// ---------------------------------------------------------------------------

struct RateLimiter {
    per_s: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl RateLimiter {
    fn new(per_s: f64, burst: f64) -> Self {
        Self {
            per_s,
            burst: burst.max(1.0),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    fn allow(&self, key: &str) -> bool {
        if self.per_s <= 0.0 {
            return true;
        }
        let now = Instant::now();
        let mut b = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        if b.len() > 4096 {
            b.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(60));
            if b.len() > 4096 {
                b.clear();
            }
        }
        let (tokens, last) = b.entry(key.to_string()).or_insert((self.burst, now));
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * self.per_s).min(self.burst);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
struct Metrics {
    ops: Mutex<BTreeMap<(String, String), u64>>,
    auth_denied: Mutex<BTreeMap<String, u64>>,
    rate_limited: AtomicU64,
    queue_rejected: AtomicU64,
    pika_errors: AtomicU64,
    hub_ok: AtomicU64,
    hub_failed: AtomicU64,
}

impl Metrics {
    fn op(&self, op: &str, outcome: &str) {
        *self
            .ops
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry((op.to_string(), outcome.to_string()))
            .or_default() += 1;
    }

    fn denied(&self, why: &str) {
        *self
            .auth_denied
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(why.to_string())
            .or_default() += 1;
    }
}

/// Packing figures for one board, or the whole host.
#[derive(Debug, Clone, Default)]
struct Packing {
    cabs: usize,
    cabs_physical: usize,
    in_use: usize,
    consumers: usize,
    shared_leases: usize,
    waiting: usize,
}

impl Packing {
    fn efficiency(&self) -> f64 {
        if self.cabs == 0 {
            0.0
        } else {
            self.in_use as f64 / self.cabs as f64
        }
    }
}

pub struct GatewayState {
    cfg: GatewayConfig,
    endpoint: String,
    auth: Authenticator,
    leases: Arc<Mutex<LeaseTable>>,
    epoch: Instant,
    boards: Vec<BoardUnit>,
    catalogue: Catalogue,
    metrics: Metrics,
    ip_limiter: RateLimiter,
    principal_limiter: RateLimiter,
    hardware: bool,
    hub_client: reqwest::Client,
    _mocks: Vec<MockPika>,
}

impl GatewayState {
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn table(&self) -> std::sync::MutexGuard<'_, LeaseTable> {
        self.leases.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn board_of(&self, chip: usize) -> Option<&BoardUnit> {
        self.boards.iter().find(|b| b.holds(chip))
    }

    /// The kernels some CAB here (on `board`, when given) can serve.
    fn kernels_available(&self, t: &LeaseTable, board: Option<&BoardUnit>) -> Vec<String> {
        self.catalogue
            .kernels
            .iter()
            .filter_map(|k| {
                let r = k.resources.as_ref()?;
                let circuit = r.circuit.as_ref()?;
                t.cabs()
                    .iter()
                    .filter(|c| board.is_none_or(|b| b.holds(c.slot.chip)))
                    .any(|c| &c.circuit == circuit && (!r.needs_measured_output || c.measurable))
                    .then(|| k.id.id().to_string())
            })
            .collect()
    }

    async fn refresh_board(&self, b: &BoardUnit) {
        let r = b
            .port
            .call(
                PikaOp::Status,
                None,
                self.cfg.queue_wait,
                self.cfg.pika_timeout,
            )
            .await;
        let mut c = b.cache.lock().unwrap_or_else(|p| p.into_inner());
        c.checked = Some(Instant::now());
        c.unix_s = unix_s();
        match r {
            Ok(v) => {
                c.ready = v.get("ready").and_then(Value::as_bool) == Some(true);
                c.needs_heal = v.get("needs_heal").and_then(Value::as_bool) == Some(true);
                c.primary = v.get("primary").and_then(Value::as_str).map(str::to_string);
                c.error = None;
            }
            // A busy queue says nothing about the board: keep what we knew.
            Err(PortError::Busy) => {}
            Err(PortError::Failed(e)) => {
                self.metrics.pika_errors.fetch_add(1, Ordering::Relaxed);
                c.error = Some(e);
            }
            Err(PortError::TimedOut) => {
                self.metrics.pika_errors.fetch_add(1, Ordering::Relaxed);
                c.error = Some("status timed out".into());
            }
        }
    }

    /// Read every board's status (each through its own worker) and take
    /// unusable boards' chips out of leasing.
    async fn refresh_all(&self) {
        let pending: Vec<_> = self
            .boards
            .iter()
            .map(|b| Box::pin(self.refresh_board(b)))
            .collect();
        for p in pending {
            p.await;
        }
        self.sync_usability();
    }

    async fn ensure_checked(&self) {
        if self.boards.iter().any(|b| b.cache().checked.is_none()) {
            self.refresh_all().await;
        }
    }

    fn sync_usability(&self) {
        let mut down = BTreeMap::new();
        for b in &self.boards {
            if let Err(why) = b.cache().usable() {
                for chip in b.chip_offset..b.chip_offset + b.chips {
                    down.insert(chip, format!("{}: {why}", b.board_id));
                }
            }
        }
        self.table().set_unavailable(down);
    }

    fn expire(&self) {
        let gone = self.table().expire(self.now_ms());
        for l in gone {
            eprintln!(
                "fpaa-gateway: lease {} of node {} ({}) expired; CABs {:?} freed",
                l.lease_id, l.node_id, l.principal, l.slots
            );
        }
    }

    fn packing(&self, t: &LeaseTable, board: Option<&BoardUnit>) -> Packing {
        let on = |chip: usize| board.is_none_or(|b| b.holds(chip));
        let cabs: Vec<&CabSpec> = t.cabs().iter().filter(|c| on(c.slot.chip)).collect();
        let chips: BTreeSet<usize> = cabs.iter().map(|c| c.slot.chip).collect();
        let mut in_use = 0;
        let mut consumers = 0;
        for c in &cabs {
            let h = t.holders(c.slot).len();
            consumers += h;
            in_use += usize::from(h > 0);
        }
        Packing {
            cabs: cabs.len(),
            cabs_physical: chips.len() * CABS_PER_CHIP,
            in_use,
            consumers,
            shared_leases: t
                .leases()
                .filter(|l| l.mode == LeaseMode::Shared && l.slots.iter().any(|s| on(s.chip)))
                .count(),
            waiting: t
                .waiters()
                .iter()
                .filter(|w| w.slots.iter().any(|s| on(s.chip)))
                .count(),
        }
    }

    fn slot_json(&self, t: &LeaseTable, c: &CabSpec) -> Value {
        let holders = t.holders(c.slot);
        let b = self.board_of(c.slot.chip);
        json!({
            "chip": c.slot.chip,
            "cab": c.slot.cab,
            "board_id": b.map(|b| b.board_id.clone()),
            "board": b.map(|b| b.index),
            "local_chip": b.map(|b| c.slot.chip - b.chip_offset),
            "circuit": c.circuit,
            "measurable": c.measurable,
            // The output a measurement of this CAB reads (IO5P unless the
            // configuration names IO5N); its presence also tells clients
            // that this gateway takes `cab` in a measure request.
            "pin": c.output().map(|(_, pin)| pin),
            "state": if holders.is_empty() {
                "free"
            } else if holders.iter().any(|l| l.mode == LeaseMode::Shared) {
                "shared"
            } else {
                "exclusive"
            },
            "leased": !holders.is_empty(),
            "consumers": holders.len(),
            "node_id": holders.first().map(|l| l.node_id.clone()),
            "nodes": holders.iter().map(|l| l.node_id.clone()).collect::<Vec<_>>(),
            "setpoint_hz": t.circuit_state(c.slot).setpoint_hz,
        })
    }

    fn status_json(&self) -> Value {
        let now = self.now_ms();
        let caches: Vec<BoardCache> = self.boards.iter().map(BoardUnit::cache).collect();
        let t = self.table();
        let slots: Vec<Value> = t.cabs().iter().map(|c| self.slot_json(&t, c)).collect();
        let leases: Vec<Value> = t
            .leases()
            .map(|l| {
                json!({
                    "lease_id": l.lease_id, "node_id": l.node_id, "host": l.host,
                    "principal": l.principal, "slots": l.slots,
                    "boards": l.slots.iter().filter_map(|s| self.board_of(s.chip).map(|b| b.board_id.clone())).collect::<BTreeSet<_>>(),
                    "band_hz": [l.band_hz.0, l.band_hz.1],
                    "kernel": l.kernel, "mode": l.mode, "accept_hz": l.accept_hz,
                    "since_unix_s": l.since_unix_s,
                    "ttl_s": t.policy().ttl_ms as f64 / 1000.0,
                    "expires_in_s": l.expires_ms.saturating_sub(now) as f64 / 1000.0,
                    "renewals": l.renewals,
                })
            })
            .collect();
        let waiting: Vec<Value> = t
            .waiters()
            .iter()
            .map(|w| json!({"node_id": w.node_id, "slots": w.slots, "waiting_s": now.saturating_sub(w.since_ms) as f64 / 1000.0}))
            .collect();
        let boards: Vec<Value> = self
            .boards
            .iter()
            .zip(&caches)
            .map(|(b, c)| {
                let p = self.packing(&t, Some(b));
                json!({
                    "board_id": b.board_id, "index": b.index, "backend": b.backend,
                    "chips": b.chips, "chip_offset": b.chip_offset,
                    "ready": c.ready, "needs_heal": c.needs_heal, "primary": c.primary,
                    "error": c.error, "usable": c.usable().is_ok(), "checked_unix_s": c.unix_s,
                    "cabs": p.cabs, "cabs_in_use": p.in_use, "consumers": p.consumers,
                    "packing_efficiency": p.efficiency(),
                    "kernels_available": self.kernels_available(&t, Some(b)),
                })
            })
            .collect();
        let all = self.packing(&t, None);
        let any_usable = caches.iter().any(|c| c.usable().is_ok());
        let first_err = caches.iter().find_map(|c| c.error.clone());
        json!({
            "gateway_id": self.cfg.host,
            "host": self.cfg.host,
            "endpoint": self.endpoint,
            "hardware": self.hardware,
            "version": VERSION,
            "auth_mode": self.auth.mode().name(),
            "boards": boards,
            "stack_positions_used": self.boards.len(),
            "stack_positions_max": self.cfg.stack_max,
            // Host summary: usable while any board is.
            "board": {
                "ready": caches.iter().any(|c| c.ready),
                "needs_heal": !any_usable && caches.iter().any(|c| c.needs_heal),
                "primary": caches.first().and_then(|c| c.primary.clone()),
                "error": if caches.iter().all(|c| c.error.is_some()) { first_err } else { None },
                "usable": any_usable,
            },
            "chips": t.chips().len(),
            "slots": slots,
            "slots_total": all.cabs,
            "slots_in_use": all.in_use,
            "resources_total": {"cabs": all.cabs, "cabs_physical": all.cabs_physical},
            "resources_in_use": {"cabs": all.in_use},
            "consumers": all.consumers,
            "packing_efficiency": all.efficiency(),
            "shared_leases": all.shared_leases,
            "leases": leases,
            "waiting": waiting,
            "stopped": t.stopped(),
            "reach_hz": [self.cfg.reach_hz.0, self.cfg.reach_hz.1],
            "allow_band": self.cfg.allow_band,
            "ttl_s": t.policy().ttl_ms as f64 / 1000.0,
            "renew_every_s": t.policy().renew_ms as f64 / 1000.0,
            "max_slots_per_node": t.policy().max_slots_per_node,
            "tdm": {
                "enabled": t.policy().tdm_enabled,
                "max_overhead": t.policy().tdm_max_overhead,
            },
            "kernels_available": self.kernels_available(&t, None),
            "counters": t.counters,
        })
    }

    /// One heartbeat per board: the hub contract's fields (v1.1), the
    /// packing fields (v1.2) and the stacking fields, then additive ones.
    pub fn heartbeat_bodies(&self) -> Vec<Value> {
        let interval_s = self
            .cfg
            .hub
            .as_ref()
            .map_or(0.0, |h| h.interval.as_secs_f64());
        let caches: Vec<BoardCache> = self.boards.iter().map(BoardUnit::cache).collect();
        let t = self.table();
        let ttl_s = t.policy().ttl_ms as f64 / 1000.0;
        let circuits = t.circuits();
        self.boards
            .iter()
            .zip(&caches)
            .map(|(b, c)| {
                let p = self.packing(&t, Some(b));
                let local = |chip: usize| chip - b.chip_offset;
                let leases: Vec<Value> = t
                    .leases()
                    .flat_map(|l| {
                        l.slots.iter().filter(|s| b.holds(s.chip)).map(move |s| {
                            json!({
                                "lease_id": l.lease_id, "node_id": l.node_id,
                                "chip": local(s.chip), "cab": s.cab,
                                "since_unix_s": l.since_unix_s, "ttl_s": ttl_s,
                                "mode": l.mode,
                            })
                        })
                    })
                    .collect();
                let board_circuits: Vec<Value> = circuits
                    .iter()
                    .filter(|u| b.holds(u.chip))
                    .map(|u| {
                        json!({
                            "chip": local(u.chip), "cab": u.cab, "kernel": u.kernel,
                            "consumers": u.consumers, "shared": u.shared,
                            "circuit": u.circuit, "nodes": u.nodes,
                            "setpoint_hz": u.setpoint_hz,
                        })
                    })
                    .collect();
                json!({
                    "board_id": b.board_id,
                    "host": self.cfg.host,
                    "endpoint": self.endpoint,
                    "chips": b.chips,
                    "slots_total": p.cabs,
                    "slots_in_use": p.in_use,
                    "leases": leases,
                    "kernels_available": self.kernels_available(&t, Some(b)),
                    "healthy": c.usable().is_ok(),
                    "needs_heal": c.needs_heal,
                    "interval_s": interval_s,
                    "version": VERSION,
                    // v1.2: packing.
                    "resources_total": {
                        "cabs": p.cabs, "opamps": null, "cap_banks": null,
                        "comparators": null, "io": null,
                    },
                    "resources_in_use": {
                        "cabs": p.in_use, "opamps": null, "cap_banks": null,
                        "comparators": null, "io": null,
                    },
                    "circuits": board_circuits,
                    "consumers": p.consumers,
                    "packing_efficiency": p.efficiency(),
                    "shared_leases": p.shared_leases,
                    // Stacking.
                    "stack_index": b.index,
                    "stack_positions_used": self.boards.len(),
                    "stack_positions_max": self.cfg.stack_max,
                    "gateway_id": self.cfg.host,
                    // Additive.
                    "cabs_physical": p.cabs_physical,
                    "physical_utilisation": if p.cabs_physical > 0 {
                        p.in_use as f64 / p.cabs_physical as f64
                    } else {
                        0.0
                    },
                    "waiting_nodes": p.waiting,
                    "gateway_refused_capacity_total": t.counters.refused_capacity,
                    "hardware": self.hardware,
                    "reach_hz": [self.cfg.reach_hz.0, self.cfg.reach_hz.1],
                    "auth_mode": self.auth.mode().name(),
                    "stopped": t.stopped(),
                    "tdm_enabled": t.policy().tdm_enabled,
                })
            })
            .collect()
    }

    fn metrics_text(&self) -> String {
        use std::fmt::Write as _;
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', " ")
        };
        let labels = format!("host=\"{}\"", esc(&self.cfg.host));
        let caches: Vec<BoardCache> = self.boards.iter().map(BoardUnit::cache).collect();
        let t = self.table();
        let mut out = String::new();
        let head = |out: &mut String, name: &str, kind: &str, help: &str| {
            let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        };
        head(
            &mut out,
            "fpaa_gateway_up",
            "gauge",
            "The gateway is serving.",
        );
        let _ = writeln!(out, "fpaa_gateway_up{{{labels}}} 1");
        head(
            &mut out,
            "fpaa_gateway_hardware",
            "gauge",
            "1 when the boards are physical.",
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_hardware{{{labels}}} {}",
            u8::from(self.hardware)
        );
        head(
            &mut out,
            "fpaa_gateway_stack_positions",
            "gauge",
            "Boards stacked on this host, and the most it can take.",
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_stack_positions{{{labels},kind=\"used\"}} {}",
            self.boards.len()
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_stack_positions{{{labels},kind=\"max\"}} {}",
            self.cfg.stack_max
        );
        type BoardFigure = fn(&BoardCache, &Packing) -> f64;
        let figures: [(&str, &str, BoardFigure); 7] = [
            (
                "fpaa_gateway_board_usable",
                "The board is ready and needs no heal.",
                |c, _| f64::from(u8::from(c.usable().is_ok())),
            ),
            (
                "fpaa_gateway_board_needs_heal",
                "pika serve reports a rejected update not yet healed.",
                |c, _| f64::from(u8::from(c.needs_heal)),
            ),
            ("fpaa_gateway_slots_total", "CABs offered.", |_, p| {
                p.cabs as f64
            }),
            ("fpaa_gateway_slots_in_use", "CABs under lease.", |_, p| {
                p.in_use as f64
            }),
            (
                "fpaa_gateway_consumers",
                "Consumers of the board's running circuits.",
                |_, p| p.consumers as f64,
            ),
            (
                "fpaa_gateway_packing_efficiency",
                "CABs in use / CABs offered.",
                |_, p| p.efficiency(),
            ),
            (
                "fpaa_gateway_waiting_nodes",
                "Nodes queued for a CAB on the board.",
                |_, p| p.waiting as f64,
            ),
        ];
        for (name, help, f) in figures {
            head(&mut out, name, "gauge", help);
            for (b, c) in self.boards.iter().zip(&caches) {
                let p = self.packing(&t, Some(b));
                let _ = writeln!(
                    out,
                    "{name}{{{labels},board=\"{}\"}} {}",
                    esc(&b.board_id),
                    f(c, &p)
                );
            }
        }
        head(
            &mut out,
            "fpaa_gateway_circuit_consumers",
            "gauge",
            "Consumers of each running circuit.",
        );
        for u in t.circuits() {
            let board = self
                .board_of(u.chip)
                .map(|b| esc(&b.board_id))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "fpaa_gateway_circuit_consumers{{{labels},board=\"{board}\",chip=\"{}\",cab=\"{}\",kernel=\"{}\",shared=\"{}\"}} {}",
                u.chip,
                u.cab,
                esc(&u.kernel),
                u.shared,
                u.consumers
            );
        }
        head(
            &mut out,
            "fpaa_gateway_stopped",
            "gauge",
            "1 while leasing is stopped (emergency stop).",
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_stopped{{{labels}}} {}",
            u8::from(t.stopped())
        );
        let c = t.counters.clone();
        drop(t);
        head(
            &mut out,
            "fpaa_gateway_leases_total",
            "counter",
            "Lease events.",
        );
        for (event, n) in [
            ("granted", c.granted),
            ("renewed", c.renewed),
            ("released", c.released),
            ("expired", c.expired),
            ("revoked", c.revoked),
            ("refused", c.refused),
            ("refused_capacity", c.refused_capacity),
            ("joined_shared", c.joined_shared),
            ("share_conflict", c.share_conflicts),
            ("measurement_reused", c.measurements_reused),
        ] {
            let _ = writeln!(
                out,
                "fpaa_gateway_leases_total{{{labels},event=\"{event}\"}} {n}"
            );
        }
        head(
            &mut out,
            "fpaa_gateway_ops_total",
            "counter",
            "Requests by operation and outcome.",
        );
        for ((op, outcome), n) in self
            .metrics
            .ops
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
        {
            let _ = writeln!(
                out,
                "fpaa_gateway_ops_total{{{labels},op=\"{}\",outcome=\"{}\"}} {n}",
                esc(op),
                esc(outcome)
            );
        }
        head(
            &mut out,
            "fpaa_gateway_auth_denied_total",
            "counter",
            "Requests refused by authentication.",
        );
        for (why, n) in self
            .metrics
            .auth_denied
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
        {
            let _ = writeln!(
                out,
                "fpaa_gateway_auth_denied_total{{{labels},reason=\"{}\"}} {n}",
                esc(why)
            );
        }
        for (name, help, v) in [
            (
                "fpaa_gateway_rate_limited_total",
                "Requests refused by rate limits.",
                self.metrics.rate_limited.load(Ordering::Relaxed),
            ),
            (
                "fpaa_gateway_queue_rejected_total",
                "Requests refused because a board queue was full.",
                self.metrics.queue_rejected.load(Ordering::Relaxed),
            ),
            (
                "fpaa_gateway_pika_errors_total",
                "Errors from pika serve.",
                self.metrics.pika_errors.load(Ordering::Relaxed),
            ),
        ] {
            head(&mut out, name, "counter", help);
            let _ = writeln!(out, "{name}{{{labels}}} {v}");
        }
        head(
            &mut out,
            "fpaa_gateway_hub_heartbeats_total",
            "counter",
            "Heartbeats to the AMES hub.",
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_hub_heartbeats_total{{{labels},outcome=\"ok\"}} {}",
            self.metrics.hub_ok.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "fpaa_gateway_hub_heartbeats_total{{{labels},outcome=\"error\"}} {}",
            self.metrics.hub_failed.load(Ordering::Relaxed)
        );
        out
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

struct ApiError {
    status: StatusCode,
    code: &'static str,
    detail: String,
    extra: Value,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
            extra: Value::Null,
        }
    }

    fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", detail)
    }

    fn auth(e: AuthError) -> Self {
        Self::new(
            e.status(),
            e.code(),
            match e {
                AuthError::Unauthenticated => "a bearer token with fpaa service access is required",
                AuthError::Forbidden => {
                    "this principal lacks the fpaa access level for this operation"
                }
                AuthError::Unavailable => "the identity service could not be reached",
            },
        )
    }

    fn lease(e: LeaseError) -> Self {
        let detail = e.to_string();
        match e {
            LeaseError::Invalid(_) => Self::invalid(detail),
            LeaseError::Busy {
                slot,
                reserved,
                queue_position,
                retry_after_ms,
            } => Self {
                extra: json!({
                    "chip": slot.chip, "cab": slot.cab, "reserved": reserved,
                    "queue_position": queue_position,
                    "retry_after_s": retry_after_ms as f64 / 1000.0,
                }),
                ..Self::new(StatusCode::CONFLICT, "slot_busy", detail)
            },
            LeaseError::NoCircuit(_) => Self::new(StatusCode::CONFLICT, "no_circuit", detail),
            LeaseError::ShareConflict { alternative, .. } => Self {
                extra: json!({"alternative": alternative}),
                ..Self::new(StatusCode::CONFLICT, "share_conflict", detail)
            },
            LeaseError::TdmRefused(_) => Self::new(StatusCode::CONFLICT, "tdm_refused", detail),
            LeaseError::NodeLimit { .. } => Self::new(StatusCode::CONFLICT, "node_limit", detail),
            LeaseError::FairShare { .. } => Self::new(StatusCode::CONFLICT, "fair_share", detail),
            LeaseError::TooManyLeases => {
                Self::new(StatusCode::SERVICE_UNAVAILABLE, "too_many_leases", detail)
            }
            LeaseError::Unavailable(_) => {
                Self::new(StatusCode::SERVICE_UNAVAILABLE, "board_unusable", detail)
            }
            LeaseError::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found", detail),
            LeaseError::Gone(_) => Self::new(StatusCode::GONE, "lease_gone", detail),
            LeaseError::NotLeased(_) => Self::new(StatusCode::FORBIDDEN, "not_leased", detail),
            LeaseError::Stopped => Self::new(StatusCode::SERVICE_UNAVAILABLE, "stopped", detail),
        }
    }

    fn port(e: PortError) -> Self {
        match e {
            PortError::Busy => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "the board queue is full; try later",
            ),
            PortError::Failed(e) => Self::new(StatusCode::BAD_GATEWAY, "board_refused", e),
            PortError::TimedOut => Self::new(
                StatusCode::GATEWAY_TIMEOUT,
                "board_timeout",
                "the board did not answer in time; the request may still have been applied",
            ),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"error": self.code, "detail": self.detail});
        if let (Some(b), Value::Object(extra)) = (body.as_object_mut(), self.extra) {
            b.extend(extra);
        }
        (self.status, Json(body)).into_response()
    }
}

type Shared = Arc<GatewayState>;

async fn guard(
    st: &GatewayState,
    peer: SocketAddr,
    headers: &HeaderMap,
    required: Level,
    op: &str,
) -> Result<Principal, ApiError> {
    if !st.ip_limiter.allow(&peer.ip().to_string()) {
        st.metrics.rate_limited.fetch_add(1, Ordering::Relaxed);
        st.metrics.op(op, "rate_limited");
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests from this address",
        ));
    }
    let p = match st.auth.authorize(headers, required).await {
        Ok(p) => p,
        Err(e) => {
            st.metrics.denied(e.code());
            st.metrics.op(op, e.code());
            return Err(ApiError::auth(e));
        }
    };
    if !st.principal_limiter.allow(&p.subject) {
        st.metrics.rate_limited.fetch_add(1, Ordering::Relaxed);
        st.metrics.op(op, "rate_limited");
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests from this principal",
        ));
    }
    Ok(p)
}

fn parse<T: for<'de> Deserialize<'de>>(body: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| ApiError::invalid(format!("body: {e}")))
}

fn check_id(id: &str) -> Result<(), ApiError> {
    if valid_lease_id(id) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such lease",
        ))
    }
}

fn finite_in(v: f64, (lo, hi): (f64, f64)) -> bool {
    v.is_finite() && v >= lo && v <= hi
}

fn board_for(st: &GatewayState, chip: usize) -> Result<&BoardUnit, ApiError> {
    let b = st
        .board_of(chip)
        .ok_or_else(|| ApiError::invalid(format!("no chip {chip} on this gateway")))?;
    b.cache()
        .usable()
        .map_err(|e| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "board_unusable", e))?;
    Ok(b)
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseBody {
    node_id: String,
    host: String,
    #[serde(default)]
    slots: Vec<FpaaSlot>,
    #[serde(default)]
    count: usize,
    /// Pack only onto this board (its stack index).
    #[serde(default)]
    board: Option<usize>,
    band_hz: [f64; 2],
    kernel: String,
    #[serde(default)]
    mode: LeaseMode,
    #[serde(default)]
    target_hz: Option<f64>,
    #[serde(default)]
    tolerance_pct: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BandBody {
    chip: usize,
    cab: u8,
    lo_hz: f64,
    hi_hz: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RhythmBody {
    chip: usize,
    cab: u8,
    hz: f64,
    #[serde(default)]
    tolerance_pct: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MeasureBody {
    chip: usize,
    /// Which measured CAB of the lease on `chip` (needed when the lease
    /// holds both of a chip's measured outputs; a gateway older than pins
    /// refuses the field, so clients send it only to one whose status
    /// lists pins).
    #[serde(default)]
    cab: Option<u8>,
    expected_hz: f64,
}

async fn healthz() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn metrics(State(st): State<Shared>) -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        st.metrics_text(),
    )
        .into_response()
}

async fn status(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    guard(&st, peer, &headers, Level::Observe, "status").await?;
    // Never answer "not ready" only because the first check has not run.
    st.ensure_checked().await;
    st.expire();
    st.metrics.op("status", "ok");
    Ok(Json(st.status_json()))
}

async fn create_lease(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let p = guard(&st, peer, &headers, Level::Use, "lease").await?;
    let result = create_lease_inner(&st, &p, &body).await;
    st.metrics.op(
        "lease",
        match &result {
            Ok(_) => "ok",
            Err(e) => e.code,
        },
    );
    result
}

async fn create_lease_inner(
    st: &GatewayState,
    p: &Principal,
    body: &Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let b: LeaseBody = parse(body)?;
    if !valid_name(&b.node_id, 128) {
        return Err(ApiError::invalid("node_id: 1-128 of [A-Za-z0-9._:-]"));
    }
    if !valid_name(&b.host, 253) {
        return Err(ApiError::invalid("host: 1-253 of [A-Za-z0-9._:-]"));
    }
    let kernel = Catalogue::parse_id(&b.kernel)
        .and_then(|id| st.catalogue.get(id))
        .ok_or_else(|| ApiError::invalid(format!("unknown kernel {:?}", b.kernel)))?;
    let Some(demand) = kernel.resources.clone() else {
        return Err(ApiError::invalid(format!(
            "kernel {} runs in software only",
            b.kernel
        )));
    };
    let Some(circuit) = demand.circuit.clone() else {
        st.table().counters.refused_capacity += 1;
        return Err(ApiError::lease(LeaseError::NoCircuit(format!(
            "kernel {} needs its own primary configuration ({}); remote programming is never \
             offered, so it needs a primary that composes it with other circuits",
            b.kernel, demand.basis
        ))));
    };
    if b.slots.len() > 16 || (b.slots.is_empty() && !(1..=16).contains(&b.count)) {
        return Err(ApiError::invalid(
            "name 1-16 slots, or ask for a count of 1-16",
        ));
    }
    let [lo, hi] = b.band_hz;
    if !(finite_in(lo, st.cfg.reach_hz) && finite_in(hi, st.cfg.reach_hz) && lo < hi) {
        return Err(ApiError::invalid(format!(
            "band_hz must lie within the board's reach {:?} with lo < hi",
            st.cfg.reach_hz
        )));
    }
    let tolerance_pct = b.tolerance_pct.unwrap_or(2.0);
    if !(tolerance_pct.is_finite() && (0.0..=50.0).contains(&tolerance_pct)) {
        return Err(ApiError::invalid("tolerance_pct: 0-50"));
    }
    if let Some(t) = b.target_hz
        && !finite_in(t, st.cfg.reach_hz)
    {
        return Err(ApiError::invalid("target_hz outside the board's reach"));
    }
    if b.mode == LeaseMode::Shared && !demand.shareable {
        return Err(ApiError::invalid(format!(
            "kernel {} cannot be shared",
            b.kernel
        )));
    }
    let within_chips = match b.board {
        Some(i) => {
            let unit = st
                .boards
                .get(i)
                .ok_or_else(|| ApiError::invalid(format!("no board {i} on this host")))?;
            Some((unit.chip_offset..unit.chip_offset + unit.chips).collect())
        }
        None => None,
    };
    st.ensure_checked().await;
    let req = LeaseRequest {
        node_id: b.node_id,
        host: short_host(&b.host),
        slots: b.slots,
        count: b.count,
        band_hz: (lo, hi),
        kernel: b.kernel,
        circuit,
        needs_measured_output: demand.needs_measured_output,
        mode: b.mode,
        target_hz: b.target_hz,
        tolerance_pct,
        tdm: demand.tdm,
        within_chips,
    };
    let id = new_lease_id();
    let lease = st
        .table()
        .grant(&req, &p.subject, id, st.now_ms(), unix_s())
        .map_err(|e| {
            eprintln!(
                "fpaa-gateway: lease refused to node {} ({}): {e}",
                req.node_id, p.subject
            );
            ApiError::lease(e)
        })?;
    let placement: Vec<Value> = lease
        .slots
        .iter()
        .map(|s| {
            let b = st.board_of(s.chip);
            json!({
                "chip": s.chip, "cab": s.cab,
                "board_id": b.map(|b| b.board_id.clone()),
                "local_chip": b.map(|b| s.chip - b.chip_offset),
            })
        })
        .collect();
    eprintln!(
        "fpaa-gateway: lease {} ({:?}) granted to node {} on {} ({} {}): CABs {:?}, band {:?} Hz",
        lease.lease_id,
        lease.mode,
        lease.node_id,
        lease.host,
        p.identity_type,
        p.subject,
        lease.slots,
        lease.band_hz
    );
    let policy = st.table().policy().clone();
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "lease_id": lease.lease_id,
            "node_id": lease.node_id,
            "host": lease.host,
            "slots": lease.slots,
            "placement": placement,
            "band_hz": [lease.band_hz.0, lease.band_hz.1],
            "kernel": lease.kernel,
            "mode": lease.mode,
            "accept_hz": lease.accept_hz,
            "ttl_s": policy.ttl_ms as f64 / 1000.0,
            "renew_every_s": policy.renew_ms as f64 / 1000.0,
            "expires_in_s": policy.ttl_ms as f64 / 1000.0,
            "gateway_id": st.cfg.host,
            "board_host": st.cfg.host,
            "hardware": st.hardware,
        })),
    ))
}

async fn renew_lease(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let p = guard(&st, peer, &headers, Level::Use, "renew").await?;
    check_id(&id)?;
    let now = st.now_ms();
    let result = st.table().renew(&id, &p.subject, now);
    st.metrics
        .op("renew", if result.is_ok() { "ok" } else { "refused" });
    let lease = result.map_err(ApiError::lease)?;
    let policy = st.table().policy().clone();
    Ok(Json(json!({
        "lease_id": lease.lease_id,
        "expires_in_s": lease.expires_ms.saturating_sub(now) as f64 / 1000.0,
        "ttl_s": policy.ttl_ms as f64 / 1000.0,
        "renew_every_s": policy.renew_ms as f64 / 1000.0,
    })))
}

async fn release_lease(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let p = guard(&st, peer, &headers, Level::Use, "release").await?;
    check_id(&id)?;
    let control = p.level >= Level::Control;
    let result = st.table().release(&id, &p.subject, control, st.now_ms());
    st.metrics
        .op("release", if result.is_ok() { "ok" } else { "refused" });
    let lease = result.map_err(ApiError::lease)?;
    let revoked = lease.principal != p.subject;
    eprintln!(
        "fpaa-gateway: lease {} of node {} {} by {}; CABs {:?} freed",
        lease.lease_id,
        lease.node_id,
        if revoked { "revoked" } else { "released" },
        p.subject,
        lease.slots
    );
    Ok(Json(
        json!({"released": lease.lease_id, "revoked": revoked}),
    ))
}

/// The board's reply with the time spent in the gateway, or the error.
fn finish(
    st: &GatewayState,
    op: &str,
    board_id: &str,
    r: Result<Value, PortError>,
    t0: Instant,
) -> Result<Value, ApiError> {
    match r {
        Ok(v) => {
            st.metrics.op(op, "ok");
            let mut out = match v {
                Value::Object(o) => Value::Object(o),
                other => json!({"result": other}),
            };
            if let Some(o) = out.as_object_mut() {
                o.insert("gateway_ms".into(), json!(ms_since(t0)));
                o.insert("board_id".into(), json!(board_id));
            }
            Ok(out)
        }
        Err(e) => {
            match &e {
                PortError::Busy => {
                    st.metrics.queue_rejected.fetch_add(1, Ordering::Relaxed);
                }
                _ => {
                    st.metrics.pika_errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            let api = ApiError::port(e);
            st.metrics.op(op, api.code);
            Err(api)
        }
    }
}

async fn lease_band(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let t0 = Instant::now();
    let p = guard(&st, peer, &headers, Level::Use, "band").await?;
    check_id(&id)?;
    let b: BandBody = parse(&body)?;
    let slot = FpaaSlot {
        chip: b.chip,
        cab: b.cab,
    };
    st.table()
        .check(&id, &p.subject, st.now_ms(), Some(slot), None)
        .map_err(ApiError::lease)?;
    if !(finite_in(b.lo_hz, st.cfg.reach_hz)
        && finite_in(b.hi_hz, st.cfg.reach_hz)
        && b.lo_hz < b.hi_hz)
    {
        return Err(ApiError::invalid(format!(
            "band must lie within the board's reach {:?} with lo < hi",
            st.cfg.reach_hz
        )));
    }
    st.table().set_band(&id, (b.lo_hz, b.hi_hz));
    if !st.cfg.allow_band {
        st.metrics.op("band", "not_applied");
        return Ok(Json(json!({
            "applied": false,
            "reason": "band changes are disabled on this gateway (FPAA_GATEWAY_ALLOW_BAND); rhythms must fit the chip's clock band",
            "gateway_ms": ms_since(t0),
        })));
    }
    // The CAB clock is chip-wide.
    let allowed = st.table().band_allowed(&id, b.chip);
    if let Err(why) = allowed {
        st.metrics.op("band", "band_conflict");
        return Err(ApiError::new(StatusCode::CONFLICT, "band_conflict", why));
    }
    let unit = board_for(&st, b.chip)?;
    let r = unit
        .port
        .call(
            PikaOp::Band {
                chip: b.chip - unit.chip_offset,
                cab: b.cab,
                lo: b.lo_hz,
                hi: b.hi_hz,
            },
            Some(id),
            st.cfg.queue_wait,
            st.cfg.pika_timeout,
        )
        .await;
    finish(&st, "band", &unit.board_id, r, t0).map(|mut v| {
        if let Some(o) = v.as_object_mut() {
            o.insert("applied".into(), json!(true));
        }
        Json(v)
    })
}

async fn lease_rhythm(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let t0 = Instant::now();
    let p = guard(&st, peer, &headers, Level::Use, "rhythm").await?;
    check_id(&id)?;
    let b: RhythmBody = parse(&body)?;
    let slot = FpaaSlot {
        chip: b.chip,
        cab: b.cab,
    };
    let checked = st
        .table()
        .check(&id, &p.subject, st.now_ms(), Some(slot), None);
    let lease = checked.map_err(|e| {
        st.metrics.op("rhythm", "refused");
        ApiError::lease(e)
    })?;
    if !(finite_in(b.hz, lease.band_hz) && finite_in(b.hz, st.cfg.reach_hz)) {
        return Err(ApiError::invalid(format!(
            "{} Hz is outside the lease's band {:?}",
            b.hz, lease.band_hz
        )));
    }
    if let Some(t) = b.tolerance_pct
        && !(t.is_finite() && (0.0..=50.0).contains(&t))
    {
        return Err(ApiError::invalid("tolerance_pct: 0-50"));
    }
    let unit = board_for(&st, b.chip)?;
    // A shared circuit changes only with every holder's agreement.
    let proposed = st.table().propose(&id, slot, b.hz, b.tolerance_pct);
    let write = proposed.map_err(|e| {
        st.metrics.op("rhythm", "share_conflict");
        ApiError::lease(e)
    })?;
    if !write {
        let sp = st.table().circuit_state(slot).setpoint_hz;
        st.metrics.op("rhythm", "kept_shared");
        return Ok(Json(json!({
            "kept_shared_setpoint": true,
            "expected_hz": sp,
            "detail": "the shared circuit already runs within this consumer's tolerance; another holder does not accept the change",
            "gateway_ms": ms_since(t0),
            "board_id": unit.board_id,
        })));
    }
    let r = unit
        .port
        .call(
            PikaOp::Rhythm {
                chip: b.chip - unit.chip_offset,
                cab: b.cab,
                hz: b.hz,
            },
            Some(id),
            st.cfg.queue_wait,
            st.cfg.pika_timeout,
        )
        .await;
    let out = finish(&st, "rhythm", &unit.board_id, r, t0)?;
    st.table().set_setpoint(slot, b.hz);
    Ok(Json(out))
}

async fn lease_measure(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let t0 = Instant::now();
    let p = guard(&st, peer, &headers, Level::Use, "measure").await?;
    check_id(&id)?;
    let b: MeasureBody = parse(&body)?;
    let checked = st
        .table()
        .check(&id, &p.subject, st.now_ms(), None, Some(b.chip));
    let lease = checked.map_err(|e| {
        st.metrics.op("measure", "refused");
        ApiError::lease(e)
    })?;
    if !finite_in(b.expected_hz, st.cfg.reach_hz) {
        return Err(ApiError::invalid("expected_hz outside the board's reach"));
    }
    // The measured CAB of the lease on this chip: the one named, or the
    // only one.
    let measured: Vec<CabSpec> = {
        let t = st.table();
        lease
            .slots
            .iter()
            .filter(|s| s.chip == b.chip && b.cab.is_none_or(|cab| s.cab == cab))
            .filter_map(|s| t.cab(*s).filter(|c| c.measurable).cloned())
            .collect()
    };
    let spec = match measured.as_slice() {
        [one] => one.clone(),
        [] => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "not_leased",
                match b.cab {
                    Some(cab) => {
                        format!("the lease holds no measured CAB {cab} on chip {}", b.chip)
                    }
                    None => format!("the lease holds no measured CAB on chip {}", b.chip),
                },
            ));
        }
        _ => {
            return Err(ApiError::invalid(
                "the lease holds two measured CABs on this chip: name one with cab",
            ));
        }
    };
    let slot = spec.slot;
    let unit = board_for(&st, b.chip)?;
    let reuse = st.table().reusable_measurement(slot, st.now_ms());
    if let Some((hz, unc, age_ms)) = reuse {
        st.metrics.op("measure", "reused");
        return Ok(Json(json!({
            "chip": b.chip, "hz": hz, "freq_hz": hz, "uncertainty_hz": unc,
            "cached_age_ms": age_ms, "gateway_ms": ms_since(t0),
            "board_id": unit.board_id,
        })));
    }
    let r = unit
        .port
        .call(
            PikaOp::Measure {
                chip: b.chip - unit.chip_offset,
                cab: slot.cab,
                pin: spec.pin,
                expected_hz: b.expected_hz,
            },
            Some(id),
            st.cfg.queue_wait,
            st.cfg.pika_timeout,
        )
        .await;
    let mut v = finish(&st, "measure", &unit.board_id, r, t0)?;
    // A configured pin must be the one the service read: a service older
    // than pins reads IO5P whatever was asked.
    if let Some(pin) = spec.pin
        && aarnn_an231::client::reply_pin(&v) != Some(pin)
    {
        st.metrics.op("measure", "wrong_pin");
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "board_refused",
            format!(
                "chip {} CAB {} is configured on {pin}, the service read {} (pika serve too old for pins?)",
                b.chip,
                slot.cab,
                v.get("pin").map_or("no pin".to_string(), Value::to_string)
            ),
        ));
    }
    let hz = v.get("freq_hz").and_then(Value::as_f64).unwrap_or(f64::NAN);
    if !(hz.is_finite() && hz > 0.0) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "board_refused",
            format!("measured {hz} Hz"),
        ));
    }
    let unc = FPAA_MEASURE_SD_FRACTION * hz;
    st.table().record_measurement(slot, hz, unc, st.now_ms());
    if let Some(o) = v.as_object_mut() {
        o.insert("chip".into(), json!(b.chip));
        o.insert("cab".into(), json!(slot.cab));
        o.insert("hz".into(), json!(hz));
        o.insert("uncertainty_hz".into(), json!(unc));
    }
    Ok(Json(v))
}

async fn admin_stop(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let p = guard(&st, peer, &headers, Level::Control, "stop").await?;
    let revoked = st.table().stop();
    eprintln!(
        "fpaa-gateway: EMERGENCY STOP by {}: {} leases revoked, leasing refused until resumed",
        p.subject,
        revoked.len()
    );
    st.metrics.op("stop", "ok");
    Ok(Json(json!({
        "stopped": true,
        "revoked": revoked.iter().map(|l| l.lease_id.clone()).collect::<Vec<_>>(),
    })))
}

async fn admin_resume(
    State(st): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let p = guard(&st, peer, &headers, Level::Control, "resume").await?;
    st.table().resume();
    eprintln!("fpaa-gateway: leasing resumed by {}", p.subject);
    st.metrics.op("resume", "ok");
    Ok(Json(json!({"stopped": false})))
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such route")
}

/// The router (exactly these routes; nothing else reaches a board).
pub fn router(state: Shared) -> Router {
    let limit = state.cfg.body_limit;
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .route("/fpaa/v1/status", get(status))
        .route("/fpaa/v1/leases", post(create_lease))
        .route("/fpaa/v1/leases/{id}", delete(release_lease))
        .route("/fpaa/v1/leases/{id}/renew", post(renew_lease))
        .route("/fpaa/v1/leases/{id}/band", post(lease_band))
        .route("/fpaa/v1/leases/{id}/rhythm", post(lease_rhythm))
        .route("/fpaa/v1/leases/{id}/measure", post(lease_measure))
        .route("/fpaa/v1/admin/stop", post(admin_stop))
        .route("/fpaa/v1/admin/resume", post(admin_resume))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(limit))
        .with_state(state)
}

/// Build the gateway's state (starts a worker per board, and the simulated
/// `pika serve`s for `Backend::Simulated`). `endpoint` is the URL nodes
/// reach it at.
pub fn build(cfg: GatewayConfig, endpoint: String) -> Result<Shared, String> {
    cfg.validate()?;
    let auth = Authenticator::new(cfg.auth_mode()?);
    let n = cfg.board_count();
    let chips = cfg.chips_per_board();
    let (mocks, targets, hardware) = match &cfg.backend {
        Backend::Pika => (Vec::new(), cfg.pika.clone(), true),
        Backend::Simulated { seed, .. } => {
            let cabs: BTreeSet<u8> = cfg.cabs.iter().map(|c| c.slot.cab).collect();
            // The simulated record routes the CABs the configuration names
            // a pin for (the same on every chip).
            let routes: BTreeSet<(u8, Io5Pin)> = cfg
                .cabs
                .iter()
                .filter_map(|c| Some((c.slot.cab, c.pin.filter(|_| c.measurable)?)))
                .collect();
            let mut mocks = Vec::new();
            for i in 0..n {
                mocks.push(
                    MockPika::start(MockPikaConfig {
                        seed: seed.wrapping_add(i as u64 * 7919),
                        chips,
                        cabs: cabs.iter().copied().collect(),
                        routes: routes.iter().copied().collect(),
                        ..MockPikaConfig::default()
                    })
                    .map_err(|e| format!("simulated pika serve: {e}"))?,
                );
            }
            let targets = mocks
                .iter()
                .map(|m| PikaTarget {
                    addr: m.addr(),
                    service_board: None,
                })
                .collect();
            (mocks, targets, false)
        }
    };
    // Every board has the same CAB layout; gateway chips are numbered
    // across the stack.
    let mut cabs = Vec::new();
    for i in 0..n {
        for c in &cfg.cabs {
            cabs.push(CabSpec {
                slot: FpaaSlot {
                    chip: i * chips + c.slot.chip,
                    cab: c.slot.cab,
                },
                ..c.clone()
            });
        }
    }
    let epoch = Instant::now();
    let leases = Arc::new(Mutex::new(LeaseTable::with_cabs(cabs, cfg.lease.clone())));
    let mut boards = Vec::new();
    for (i, target) in targets.into_iter().enumerate() {
        let (tx, rx) = sync_channel::<PikaJob>(cfg.queue_depth);
        let worker_leases = Arc::clone(&leases);
        let timeout = cfg.pika_timeout;
        let backend = if hardware {
            format!(
                "pika serve at {}{}",
                target.addr,
                target
                    .service_board
                    .map(|b| format!(" board {b}"))
                    .unwrap_or_default()
            )
        } else {
            format!("SIMULATED board {i}: no hardware")
        };
        let t = target.clone();
        std::thread::Builder::new()
            .name(format!("fpaa-gateway-board{i}"))
            .spawn(move || pika_worker(rx, t, timeout, worker_leases, epoch))
            .map_err(|e| format!("board worker: {e}"))?;
        boards.push(BoardUnit {
            index: i,
            board_id: cfg.board_id(i),
            backend,
            chip_offset: i * chips,
            chips,
            port: PikaPort { tx },
            cache: Mutex::new(BoardCache::default()),
        });
    }
    let hub_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("hub client: {e}"))?;
    Ok(Arc::new(GatewayState {
        endpoint,
        auth,
        leases,
        epoch,
        boards,
        catalogue: Catalogue::builtin(1.0, cfg.reach_hz),
        metrics: Metrics::default(),
        ip_limiter: RateLimiter::new(cfg.rate_per_s * 4.0, cfg.rate_burst * 4.0),
        principal_limiter: RateLimiter::new(cfg.rate_per_s, cfg.rate_burst),
        hardware,
        hub_client,
        _mocks: mocks,
        cfg,
    }))
}

async fn heartbeat_once(st: &GatewayState, hub: &HubConfig) -> Result<(), String> {
    let token = match &hub.token_file {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .map_err(|e| format!("hub token {}: {e}", path.display()))?
                .trim()
                .to_string(),
        ),
        None => None,
    };
    for body in st.heartbeat_bodies() {
        let mut req = st
            .hub_client
            .post(format!("{}/api/ames/v1/fpaa/boards/heartbeat", hub.url))
            .json(&body)
            .timeout(Duration::from_secs(3));
        if let Some(t) = &token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
        let status = resp.status();
        if !status.is_success() {
            // The hub says why (its `detail`); keep it short and printable
            // so a contract mismatch is diagnosable from this log alone.
            let detail: String = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(240)
                .collect();
            return Err(if detail.is_empty() {
                format!("hub answered {status}")
            } else {
                format!("hub answered {status}: {detail}")
            });
        }
    }
    Ok(())
}

fn spawn_background(st: &Shared) -> Vec<tokio::task::JoinHandle<()>> {
    let mut tasks = Vec::new();
    let s = Arc::clone(st);
    tasks.push(tokio::spawn(async move {
        loop {
            s.refresh_all().await;
            s.expire();
            tokio::time::sleep(s.cfg.status_every).await;
        }
    }));
    if let Some(hub) = st.cfg.hub.clone() {
        let s = Arc::clone(st);
        tasks.push(tokio::spawn(async move {
            let mut warned = false;
            loop {
                match heartbeat_once(&s, &hub).await {
                    Ok(()) => {
                        s.metrics.hub_ok.fetch_add(1, Ordering::Relaxed);
                        warned = false;
                    }
                    Err(e) => {
                        s.metrics.hub_failed.fetch_add(1, Ordering::Relaxed);
                        if !warned {
                            eprintln!("fpaa-gateway: heartbeat to the AMES hub failed: {e}");
                            warned = true;
                        }
                    }
                }
                tokio::time::sleep(hub.interval).await;
            }
        }));
    }
    tasks
}

/// Serve on `listener` until `shutdown` completes.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    cfg: GatewayConfig,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let endpoint = cfg.endpoint(bound);
    let state = build(cfg, endpoint.clone())?;
    eprintln!(
        "fpaa-gateway {VERSION}: host {} at {endpoint}, {} of {} stack positions ({}), auth {}, \
         {} CABs per board",
        state.cfg.host,
        state.boards.len(),
        state.cfg.stack_max,
        state
            .boards
            .iter()
            .map(|b| format!("{}: {}", b.board_id, b.backend))
            .collect::<Vec<_>>()
            .join("; "),
        state.auth.mode().name(),
        state.cfg.cabs.len()
    );
    if matches!(state.auth.mode(), AuthMode::DevTokens(_)) {
        eprintln!("fpaa-gateway: WARNING: static development tokens in use; not for production");
    }
    let tasks = spawn_background(&state);
    let app = router(Arc::clone(&state));
    let served = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .map_err(|e| e.to_string());
    for t in tasks {
        t.abort();
    }
    served
}

/// A gateway on its own thread and runtime (tests and embedding).
pub struct RunningGateway {
    pub addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl RunningGateway {
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for RunningGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start a gateway on `cfg.listen` (port 0 picks one) on its own thread.
pub fn spawn(cfg: GatewayConfig) -> Result<RunningGateway, String> {
    cfg.validate()?;
    let listener = std::net::TcpListener::bind(cfg.listen).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let thread = std::thread::Builder::new()
        .name("fpaa-gateway".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(listener) {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return Err(e.to_string());
                    }
                };
                let _ = ready_tx.send(Ok(()));
                serve_on(listener, cfg, async move {
                    let _ = rx.await;
                })
                .await
            })
        })
        .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "gateway thread ended".to_string())??;
    Ok(RunningGateway {
        addr,
        shutdown: Some(tx),
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn config_from_env_and_its_safety_checks() {
        let c = GatewayConfig::from_lookup(env(&[
            ("FPAA_GATEWAY_LISTEN", "0.0.0.0:7980"),
            ("FPAA_GATEWAY_CUSTOMERS_API_BASE", "http://customers:5010/"),
            ("FPAA_GATEWAY_HOST", "pika-host.lan"),
            ("FPAA_GATEWAY_PIKA_ADDRS", "127.0.0.1:7979,127.0.0.1:7989"),
            (
                "FPAA_GATEWAY_CABS",
                "0:1,0:2=sine_oscillator,0:4=biquad_filter,1:1=sine_oscillator:measured",
            ),
            ("FPAA_GATEWAY_LEASE_TTL_S", "30"),
            ("FPAA_GATEWAY_RENEW_S", "10"),
            ("AMES_HUB_URL", "http://ames-web:8096/"),
        ]))
        .unwrap();
        assert_eq!(c.host, "pika-host");
        assert_eq!(c.board_count(), 2);
        assert_eq!(c.board_id(1), "pika-host:1");
        assert_eq!(c.cabs.len(), 4);
        assert!(c.cabs[0].measurable && !c.cabs[1].measurable);
        assert_eq!(c.cabs[2].circuit, "biquad_filter");
        assert_eq!(c.chips_per_board(), 2);
        assert_eq!(c.lease.max_slots_per_node, 8, "all CABs of both boards");
        assert_eq!(c.stack_max, DEFAULT_STACK_MAX);
        assert_eq!(c.hub.as_ref().unwrap().url, "http://ames-web:8096");
        assert_eq!(c.auth_mode().unwrap().name(), "service_access");
        assert_eq!(
            c.endpoint("0.0.0.0:7980".parse().unwrap()),
            "http://pika-host:7980"
        );
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut all = vec![("FPAA_GATEWAY_CUSTOMERS_API_BASE", "http://c")];
            all.extend_from_slice(extra);
            GatewayConfig::from_lookup(env(&all))
        };
        // pika serve must stay on loopback.
        assert!(
            with(&[("FPAA_GATEWAY_PIKA_ADDR", "10.0.0.5:7979")])
                .unwrap_err()
                .contains("loopback")
        );
        // One service for several boards only when it says it can.
        let multi = "127.0.0.1:7979#board=0,127.0.0.1:7979#board=1";
        assert!(
            with(&[("FPAA_GATEWAY_PIKA_ADDRS", multi)])
                .unwrap_err()
                .contains("MULTIBOARD")
        );
        assert!(
            with(&[
                ("FPAA_GATEWAY_PIKA_ADDRS", multi),
                ("FPAA_GATEWAY_PIKA_MULTIBOARD", "1"),
            ])
            .is_ok()
        );
        // The stack has a ceiling.
        assert!(
            with(&[
                (
                    "FPAA_GATEWAY_PIKA_ADDRS",
                    "127.0.0.1:1,127.0.0.1:2,127.0.0.1:3"
                ),
                ("FPAA_GATEWAY_STACK_MAX", "2"),
            ])
            .is_err()
        );
        // One measured CAB per output: two on one chip only on two pins.
        assert!(
            with(&[("FPAA_GATEWAY_CABS", "0:1,0:2=sine_oscillator:measured")])
                .unwrap_err()
                .contains("two measured CABs on IO5P")
        );
        assert!(
            with(&[(
                "FPAA_GATEWAY_CABS",
                "0:2=sine_oscillator:io5p,0:3=sine_oscillator:io5p"
            )])
            .is_err()
        );
        let two = with(&[(
            "FPAA_GATEWAY_CABS",
            "0:2=sine_oscillator:io5p,0:3=sine_oscillator:io5n",
        )])
        .unwrap();
        assert_eq!(
            two.cabs.iter().map(CabSpec::output).collect::<Vec<_>>(),
            vec![Some((0, Io5Pin::P)), Some((0, Io5Pin::N))]
        );
        let preset = with(&[("FPAA_GATEWAY_CABS", "two-slot")]).unwrap();
        assert_eq!(preset.cabs, two_slot_cabs(4));
        assert_eq!(preset.cabs.len(), 8);
        assert!(
            with(&[("FPAA_GATEWAY_CABS", "0:2=sine_oscillator:io5x")])
                .unwrap_err()
                .contains("unknown flag")
        );
        // No auth only on loopback.
        assert!(
            GatewayConfig::from_lookup(env(&[("FPAA_GATEWAY_AUTH_MODE", "off")]))
                .unwrap_err()
                .contains("loopback")
        );
        assert!(
            GatewayConfig::from_lookup(env(&[
                ("FPAA_GATEWAY_AUTH_MODE", "off"),
                ("FPAA_GATEWAY_LISTEN", "127.0.0.1:0"),
            ]))
            .is_ok()
        );
        // service_access needs Customers.
        assert!(GatewayConfig::from_lookup(env(&[])).is_err());
        assert!(
            with(&[
                ("FPAA_GATEWAY_LEASE_TTL_S", "5"),
                ("FPAA_GATEWAY_RENEW_S", "10")
            ])
            .is_err(),
            "renewal must come before expiry"
        );
        let sim = with(&[
            ("FPAA_GATEWAY_BACKEND", "sim:7"),
            ("FPAA_GATEWAY_SIM_BOARDS", "3"),
            ("FPAA_GATEWAY_PIKA_ADDR", "10.0.0.5:7979"),
        ])
        .unwrap();
        assert_eq!(sim.board_count(), 3, "a simulated stack has no pika serve");
    }

    #[test]
    fn lease_ids_names_and_requests_are_well_formed() {
        let a = new_lease_id();
        let b = new_lease_id();
        assert_ne!(a, b);
        assert!(valid_lease_id(&a), "{a}");
        assert!(!valid_lease_id("L123"));
        assert!(!valid_lease_id(&a.to_uppercase()));
        assert!(valid_name("cpu_b_mpi3", 128));
        assert!(valid_name("pika-host:1", 128));
        assert!(!valid_name("a b", 128));
        assert!(!valid_name("", 128));
        assert_eq!(short_host("cpu-b.neuralmimicry.lan"), "cpu-b");
        assert_eq!(short_host("10.0.0.5"), "10.0.0.5");
        assert!(parse_cabs("0:5").is_err());
        assert!(parse_cabs("0:1=x:loud").is_err());
        assert_eq!(
            parse_pika_targets("127.0.0.1:1#board=3").unwrap()[0].service_board,
            Some(3)
        );
        assert!(parse_pika_targets("127.0.0.1:1#b=3").is_err());
        let req = PikaOp::Measure {
            chip: 2,
            cab: 1,
            pin: None,
            expected_hz: 8.0,
        }
        .request(Some(1));
        assert_eq!(req["board"], 1);
        assert_eq!(req["op"], "measure");
        assert_eq!(req["cab"], 1);
        assert!(req.get("pin").is_none());
        let req = PikaOp::Measure {
            chip: 0,
            cab: 3,
            pin: Some(Io5Pin::N),
            expected_hz: 8.0,
        }
        .request(None);
        assert_eq!(
            (req["cab"].as_u64(), req["pin"].as_str()),
            (Some(3), Some("N"))
        );
        assert!(PikaOp::Status.request(None).get("board").is_none());
    }

    #[test]
    fn rate_limiter_refills() {
        let r = RateLimiter::new(1000.0, 2.0);
        assert!(r.allow("a") && r.allow("a"));
        assert!(!r.allow("a"));
        assert!(r.allow("b"));
        std::thread::sleep(Duration::from_millis(5));
        assert!(r.allow("a"));
    }
}
