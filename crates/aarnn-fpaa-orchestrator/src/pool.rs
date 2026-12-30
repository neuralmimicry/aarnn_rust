// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Every FPAA a node can reach, as one [`FpaaBoard`].
//!
//! - **Members:** a `pika serve` on this host (only when no gateway fronts
//!   it), any gateways listed explicitly, and the gateways the AMES hub
//!   registry lists (`GET /api/ames/v1/fpaa/boards`, re-read in the
//!   background). Members join; they are never renumbered.
//! - **Chip numbering:** each member's chips get global ids, assigned once,
//!   so the orchestrator core addresses `(global chip, cab)` as before and
//!   [`FpaaBoard::locate`] maps an id back to `(board, local chip)`.
//! - **Choice:** slots are offered with a rank: a board on this host first
//!   (0), then remote boards by measured round trip (1000 + ms), unusable
//!   boards last. The orchestrator's slot table picks the best-ranked free
//!   slot.
//! - **Failure:** a member that cannot be reached, needs a heal, or lost a
//!   lease fails its slots' operations at once (no network wait) until a
//!   later probe finds it usable again; the orchestrator backs those chips
//!   off and the layers fall back to software, the existing path.
//! - **Determinism:** the first discovery and probes run synchronously on
//!   the orchestrator thread, so a run against healthy boards makes the
//!   same decisions every time; later probes only change ranks or
//!   usability.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::board::{
    BoardError, BoardLink, BoardStatus, ChipLocation, FpaaBoard, FpaaSlot, Measurement,
    PikaServeBoard, RhythmApplied, SlotOffer,
};
use crate::catalogue::Catalogue;
use crate::gateway::{short_host, valid_name};
use crate::lease::LeaseMode;
use crate::remote::{ClientConfig, RemoteBoardConfig, RemoteFpaaBoard};

/// One explicitly listed gateway, optionally limited to some of its chips
/// (`http://pika-host:7980#0+1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayTarget {
    pub endpoint: String,
    pub chips: Option<BTreeSet<usize>>,
}

fn valid_url(raw: &str) -> bool {
    (raw.starts_with("http://") || raw.starts_with("https://"))
        && raw.len() <= 512
        && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl GatewayTarget {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let (url, chips) = match raw.split_once('#') {
            Some((u, c)) => (u, Some(c)),
            None => (raw, None),
        };
        let endpoint = url.trim().trim_end_matches('/').to_string();
        if !valid_url(&endpoint) {
            return Err(format!("gateway {raw:?}: an http[s]:// URL"));
        }
        let chips = match chips {
            Some(c) => Some(
                c.split('+')
                    .map(|n| {
                        n.trim()
                            .parse::<usize>()
                            .map_err(|_| format!("gateway {raw:?}: chips are N+N+..."))
                    })
                    .collect::<Result<BTreeSet<usize>, String>>()?,
            ),
            None => None,
        };
        Ok(Self { endpoint, chips })
    }
}

/// A comma-separated list of gateways.
pub fn parse_gateway_list(raw: &str) -> Result<Vec<GatewayTarget>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(GatewayTarget::parse)
        .collect()
}

/// The arguments of `AARNN_FPAA_ORCHESTRATOR=pool[:ARGS]`: `;`-separated
/// `hub=URL`, `gateways=URL[#CHIPS],...` and `local=ADDR` (a `pika serve`
/// on this host that no gateway fronts); a bare URL is the hub.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolSpec {
    pub hub: Option<String>,
    pub gateways: Vec<GatewayTarget>,
    pub local: Option<String>,
}

impl PoolSpec {
    pub fn parse(arg: &str) -> Result<Self, String> {
        let mut spec = Self::default();
        for item in arg.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(v) = item.strip_prefix("hub=") {
                spec.hub = Some(v.trim().trim_end_matches('/').to_string());
            } else if let Some(v) = item.strip_prefix("gateways=") {
                spec.gateways.extend(parse_gateway_list(v)?);
            } else if let Some(v) = item.strip_prefix("local=") {
                spec.local = Some(v.trim().to_string());
            } else if valid_url(item) {
                spec.hub = Some(item.trim_end_matches('/').to_string());
            } else {
                return Err(format!(
                    "pool argument {item:?}: hub=URL | gateways=URL[#CHIPS],... | local=ADDR | URL"
                ));
            }
        }
        if let Some(h) = &spec.hub
            && !valid_url(h)
        {
            return Err(format!("hub {h:?}: an http[s]:// URL"));
        }
        if let Some(l) = &spec.local {
            let loopback = std::net::ToSocketAddrs::to_socket_addrs(l.as_str())
                .map(|mut a| a.all(|a| a.ip().is_loopback()))
                .unwrap_or(false);
            if !loopback {
                return Err(format!(
                    "local={l:?}: pika serve listens on loopback only; reach a remote board \
                     through its gateway"
                ));
            }
        }
        Ok(spec)
    }
}

#[derive(Debug, Clone)]
pub struct LocalPika {
    pub addr: String,
    pub allow_band: bool,
    pub slots: Vec<FpaaSlot>,
}

#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub node_id: String,
    pub node_host: String,
    pub hub_url: Option<String>,
    pub hub_token_file: Option<PathBuf>,
    pub gateways: Vec<GatewayTarget>,
    pub local_pika: Option<LocalPika>,
    pub client: ClientConfig,
    pub kernel: String,
    pub hub_refresh: Duration,
    pub probe_every: Duration,
    pub max_boards: usize,
    /// Exclusive leases (default), or shared ones that join a running
    /// circuit within `tolerance_pct` of the value wanted.
    pub mode: LeaseMode,
    pub tolerance_pct: f64,
}

impl PoolConfig {
    pub fn new(node_id: impl Into<String>, node_host: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            node_host: short_host(&node_host.into()),
            hub_url: None,
            hub_token_file: None,
            gateways: Vec::new(),
            local_pika: None,
            client: ClientConfig::default(),
            kernel: crate::catalogue::KernelId::FpaaRhythm.id().into(),
            hub_refresh: Duration::from_secs(30),
            probe_every: Duration::from_secs(5),
            max_boards: 64,
            mode: LeaseMode::Exclusive,
            tolerance_pct: 2.0,
        }
    }
}

/// One board in the hub's registry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryBoard {
    pub board_id: String,
    pub host: String,
    pub endpoint: String,
    pub live: bool,
}

/// Parse the hub's registry (`[...]` or `{"boards": [...]}`); malformed
/// entries are skipped.
pub fn parse_registry(v: &Value) -> Vec<RegistryBoard> {
    let items = match v {
        Value::Array(a) => a.as_slice(),
        Value::Object(o) => o
            .get("boards")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice),
        _ => &[],
    };
    items
        .iter()
        .filter_map(|b| {
            let s = |k: &str| b.get(k).and_then(Value::as_str).map(str::trim);
            let board_id = s("board_id")?.to_string();
            let host = short_host(s("host")?);
            let endpoint = s("endpoint")?.trim_end_matches('/').to_string();
            if !valid_name(&board_id, 128) || !valid_name(&host, 253) || !valid_url(&endpoint) {
                return None;
            }
            let live = match (b.get("live"), b.get("stale"), s("status")) {
                (Some(Value::Bool(l)), _, _) => *l,
                (_, Some(Value::Bool(stale)), _) => !stale,
                (_, _, Some(status)) => !status.eq_ignore_ascii_case("stale"),
                _ => true,
            };
            Some(RegistryBoard {
                board_id,
                host,
                endpoint,
                live,
            })
        })
        .collect()
}

fn read_token(path: &Option<PathBuf>) -> Option<String> {
    path.as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn fetch_registry(
    hub: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<Vec<RegistryBoard>, String> {
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = http.get(format!("{hub}/api/ames/v1/fpaa/boards"));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("hub registry answered {}", resp.status()));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(resp, 1 << 20), &mut bytes)
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Ok(parse_registry(&v))
}

#[derive(Default)]
struct Discovered {
    generation: u64,
    boards: Vec<RegistryBoard>,
    last_error: Option<String>,
}

enum MemberBoard {
    Remote(Box<RemoteFpaaBoard>),
    Local(PikaServeBoard),
}

impl MemberBoard {
    fn board(&mut self) -> &mut dyn FpaaBoard {
        match self {
            Self::Remote(b) => b.as_mut(),
            Self::Local(b) => b,
        }
    }
}

struct Member {
    board: MemberBoard,
    endpoint: Option<String>,
    board_id: String,
    host: String,
    same_host: bool,
    hardware: bool,
    primary: Option<String>,
    chips_filter: Option<BTreeSet<usize>>,
    /// Offered slots on the member's own chips; empty until first probed.
    slots: Vec<FpaaSlot>,
    numbered: bool,
    usable: Result<(), String>,
    next_probe: Instant,
    failures: u32,
    rtt_ms: Option<f64>,
}

impl Member {
    fn rank(&self) -> u32 {
        let base = if self.same_host {
            0
        } else {
            1_000
                + self
                    .rtt_ms
                    .map_or(60_000, |r| (r.ceil() as u32).clamp(1, 59_000))
        };
        if self.usable.is_ok() {
            base
        } else {
            base + 100_000
        }
    }

    fn backoff(&mut self, base: Duration) {
        self.failures = (self.failures + 1).min(6);
        let wait = (base * (1 << (self.failures - 1))).min(Duration::from_secs(60));
        self.next_probe = Instant::now() + wait;
    }
}

/// Every FPAA this node can reach.
pub struct FpaaPool {
    cfg: PoolConfig,
    members: Vec<Member>,
    /// Global chip -> (member, the member's own chip).
    chips: BTreeMap<usize, (usize, usize)>,
    next_chip: usize,
    started: bool,
    discovered: Option<Arc<Mutex<Discovered>>>,
    hub_stop: Option<Arc<AtomicBool>>,
    seen_generation: u64,
    offers: Vec<SlotOffer>,
    /// The circuit the pool's kernel needs, and whether it needs the
    /// chip's measured output.
    circuit: String,
    needs_measured_output: bool,
}

impl FpaaPool {
    /// No I/O happens here: the first `status` call (on the orchestrator
    /// thread) discovers and probes.
    pub fn new(cfg: PoolConfig) -> Self {
        let demand = Catalogue::parse_id(&cfg.kernel)
            .and_then(|id| Catalogue::builtin(1.0, (0.5, 120.0)).get(id).cloned())
            .and_then(|k| k.resources);
        let circuit = demand
            .as_ref()
            .and_then(|d| d.circuit.clone())
            .unwrap_or_else(|| crate::catalogue::SINE_OSCILLATOR.into());
        let needs_measured_output = demand.as_ref().is_none_or(|d| d.needs_measured_output);
        Self {
            circuit,
            needs_measured_output,
            cfg,
            members: Vec::new(),
            chips: BTreeMap::new(),
            next_chip: 0,
            started: false,
            discovered: None,
            hub_stop: None,
            seen_generation: 0,
            offers: Vec::new(),
        }
    }

    pub fn config(&self) -> &PoolConfig {
        &self.cfg
    }

    fn same_host(&self, host: &str, endpoint: Option<&str>) -> bool {
        if short_host(host) == self.cfg.node_host {
            return true;
        }
        endpoint.is_some_and(|e| {
            let rest = e.split("://").nth(1).unwrap_or("");
            let h = rest
                .rsplit_once(':')
                .map_or(rest, |(h, _)| h)
                .trim_matches(|c| c == '[' || c == ']');
            h == "localhost"
                || h.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    }

    fn knows(&self, endpoint: &str, board_id: Option<&str>) -> bool {
        self.members.iter().any(|m| {
            m.endpoint.as_deref() == Some(endpoint) || board_id.is_some_and(|b| b == m.board_id)
        })
    }

    fn add_remote(
        &mut self,
        endpoint: &str,
        chips: Option<BTreeSet<usize>>,
        hint: Option<&RegistryBoard>,
    ) {
        if self.members.len() >= self.cfg.max_boards
            || self.knows(endpoint, hint.map(|h| h.board_id.as_str()))
        {
            return;
        }
        let board = RemoteFpaaBoard::new(RemoteBoardConfig {
            endpoint: endpoint.to_string(),
            node_id: self.cfg.node_id.clone(),
            node_host: self.cfg.node_host.clone(),
            kernel: self.cfg.kernel.clone(),
            client: self.cfg.client.clone(),
            mode: self.cfg.mode,
            tolerance_pct: self.cfg.tolerance_pct,
        });
        let host = hint.map_or_else(String::new, |h| h.host.clone());
        self.members.push(Member {
            same_host: self.same_host(&host, Some(endpoint)),
            board: MemberBoard::Remote(Box::new(board)),
            endpoint: Some(endpoint.to_string()),
            board_id: hint.map_or_else(|| endpoint.to_string(), |h| h.board_id.clone()),
            host,
            hardware: false,
            primary: None,
            chips_filter: chips,
            slots: Vec::new(),
            numbered: false,
            usable: Err("not probed yet".into()),
            next_probe: Instant::now(),
            failures: 0,
            rtt_ms: None,
        });
    }

    fn start(&mut self) {
        self.started = true;
        if let Some(local) = self.cfg.local_pika.clone() {
            self.members.push(Member {
                board: MemberBoard::Local(PikaServeBoard::new(
                    &local.addr,
                    Duration::from_secs(15),
                    local.allow_band,
                )),
                endpoint: None,
                board_id: format!("{}:local", self.cfg.node_host),
                host: self.cfg.node_host.clone(),
                same_host: true,
                hardware: true,
                primary: None,
                chips_filter: None,
                slots: local.slots.clone(),
                numbered: false,
                usable: Err("not probed yet".into()),
                next_probe: Instant::now(),
                failures: 0,
                rtt_ms: None,
            });
        }
        for t in self.cfg.gateways.clone() {
            self.add_remote(&t.endpoint, t.chips.clone(), None);
        }
        if let Some(hub) = self.cfg.hub_url.clone() {
            let token = read_token(&self.cfg.hub_token_file);
            // The first read is synchronous so a run starts with what the
            // hub knows; later reads run in the background.
            let first = fetch_registry(&hub, token.as_deref(), Duration::from_secs(3));
            let shared = Arc::new(Mutex::new(Discovered::default()));
            match first {
                Ok(boards) => {
                    for b in boards.iter().filter(|b| b.live) {
                        self.add_remote(&b.endpoint, None, Some(b));
                    }
                }
                Err(e) => {
                    shared.lock().unwrap_or_else(|p| p.into_inner()).last_error = Some(e);
                }
            }
            let stop = Arc::new(AtomicBool::new(false));
            let (sh, sp) = (Arc::clone(&shared), Arc::clone(&stop));
            let every = self.cfg.hub_refresh;
            let token_file = self.cfg.hub_token_file.clone();
            let _ = std::thread::Builder::new()
                .name("fpaa-pool-hub".into())
                .spawn(move || {
                    let mut last = Instant::now();
                    while !sp.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(100));
                        if last.elapsed() < every {
                            continue;
                        }
                        last = Instant::now();
                        let token = read_token(&token_file);
                        let r = fetch_registry(&hub, token.as_deref(), Duration::from_secs(3));
                        let mut d = sh.lock().unwrap_or_else(|p| p.into_inner());
                        match r {
                            Ok(boards) => {
                                d.generation += 1;
                                d.boards = boards;
                                d.last_error = None;
                            }
                            Err(e) => d.last_error = Some(e),
                        }
                    }
                });
            self.discovered = Some(shared);
            self.hub_stop = Some(stop);
        }
    }

    fn absorb_discovery(&mut self) {
        let Some(d) = &self.discovered else {
            return;
        };
        let (generation, boards) = {
            let d = d.lock().unwrap_or_else(|p| p.into_inner());
            (d.generation, d.boards.clone())
        };
        if generation == self.seen_generation {
            return;
        }
        self.seen_generation = generation;
        for b in boards.iter().filter(|b| b.live) {
            self.add_remote(&b.endpoint, None, Some(b));
        }
    }

    fn probe_due(&mut self) {
        let now = Instant::now();
        let base = self.cfg.probe_every;
        let circuit = self.circuit.clone();
        let needs_measured = self.needs_measured_output;
        for m in &mut self.members {
            if now < m.next_probe {
                continue;
            }
            match &mut m.board {
                MemberBoard::Remote(b) => match b.status() {
                    Ok(s) => {
                        let info = b.info().cloned().unwrap_or_default();
                        m.board_id = info.gateway_id.clone();
                        m.host = info.host.clone();
                        // The gateway's own host name decides locality (a
                        // loopback endpoint may be a tunnel to another host).
                        m.same_host = short_host(&info.host) == self.cfg.node_host;
                        m.hardware = info.hardware;
                        m.primary = s.primary.clone();
                        m.rtt_ms = b.rtt_ms();
                        if m.slots.is_empty() {
                            // The CABs holding the kernel's circuit (with a
                            // measured output when it needs one).
                            m.slots = info
                                .slots
                                .iter()
                                .filter(|s| {
                                    s.circuit == circuit
                                        && (!needs_measured || s.measurable)
                                        && m.chips_filter
                                            .as_ref()
                                            .is_none_or(|f| f.contains(&s.slot.chip))
                                })
                                .map(|s| s.slot)
                                .collect();
                        }
                        m.usable = s.usable();
                        m.failures = 0;
                        m.next_probe = now + base;
                    }
                    Err(e) => {
                        if let Some(i) = b.info() {
                            m.board_id = i.gateway_id.clone();
                            m.host = i.host.clone();
                        }
                        m.rtt_ms = b.rtt_ms();
                        m.usable = Err(e.to_string());
                        m.backoff(base);
                    }
                },
                MemberBoard::Local(b) => {
                    // A local status is cheap: read it every time.
                    match b.status() {
                        Ok(s) => {
                            m.primary = s.primary.clone();
                            m.usable = s.usable();
                            m.failures = 0;
                        }
                        Err(e) => m.usable = Err(e.to_string()),
                    }
                }
            }
        }
        // Number the chips of newly probed members, best first.
        let mut fresh: Vec<usize> = (0..self.members.len())
            .filter(|&i| !self.members[i].numbered && !self.members[i].slots.is_empty())
            .collect();
        fresh.sort_by(|&a, &b| {
            let (ma, mb) = (&self.members[a], &self.members[b]);
            (!ma.same_host, ma.rtt_ms.unwrap_or(f64::MAX), &ma.board_id)
                .partial_cmp(&(!mb.same_host, mb.rtt_ms.unwrap_or(f64::MAX), &mb.board_id))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for i in fresh {
            let local: BTreeSet<usize> = self.members[i].slots.iter().map(|s| s.chip).collect();
            for chip in local {
                self.chips.insert(self.next_chip, (i, chip));
                self.next_chip += 1;
            }
            self.members[i].numbered = true;
        }
    }

    fn global_of(&self, member: usize, local_chip: usize) -> Option<usize> {
        self.chips
            .iter()
            .find(|(_, (m, c))| *m == member && *c == local_chip)
            .map(|(g, _)| *g)
    }

    fn route(&mut self, chip: usize) -> Result<(usize, usize), BoardError> {
        let (m, local) = *self
            .chips
            .get(&chip)
            .ok_or_else(|| BoardError::Refused(format!("no chip {chip} in the pool")))?;
        if let Err(why) = &self.members[m].usable {
            return Err(BoardError::Refused(format!(
                "{}: {why}",
                self.members[m].board_id
            )));
        }
        // One board of a gateway's stack may be down while the others run.
        if let MemberBoard::Remote(b) = &self.members[m].board
            && let Some(i) = b.info()
            && let Err(why) = i.chip_usable(local)
        {
            return Err(BoardError::Refused(why));
        }
        Ok((m, local))
    }

    /// A member's data path failed in a way that says the member is down:
    /// fail its other slots at once until the next probe.
    fn note(&mut self, m: usize, e: &BoardError) {
        if matches!(e, BoardError::Unreachable(_)) {
            let base = self.cfg.probe_every;
            let member = &mut self.members[m];
            member.usable = Err(e.to_string());
            member.backoff(base);
        }
    }

    fn with_member<T>(
        &mut self,
        chip: usize,
        f: impl FnOnce(&mut dyn FpaaBoard, usize) -> Result<T, BoardError>,
    ) -> Result<T, BoardError> {
        let (m, local) = self.route(chip)?;
        let r = f(self.members[m].board.board(), local);
        if let Err(e) = &r {
            self.note(m, e);
        }
        r
    }

    fn current_offers(&self) -> Vec<SlotOffer> {
        let mut out = Vec::new();
        for (i, m) in self.members.iter().enumerate() {
            let rank = m.rank();
            let (info, mine): (_, BTreeSet<FpaaSlot>) = match &m.board {
                MemberBoard::Remote(b) => (
                    b.info(),
                    b.held_leases().into_iter().map(|(s, _)| s).collect(),
                ),
                MemberBoard::Local(_) => (None, BTreeSet::new()),
            };
            for s in &m.slots {
                // Free CABs (and our own leases) first; a circuit other
                // nodes share next (in shared mode); a CAB another node
                // holds after that; last, a CAB held under this node's id
                // by a lease this pool does not hold: another link of this
                // process (one per managed network, all under the node's
                // id) or a lease this node's previous run left until it
                // expires. The gateway refuses it like any held CAB, and a
                // sibling renews it for as long as it runs, so asking for it
                // would queue a layer behind its own process while other
                // CABs are free.
                let seen = info.and_then(|i| i.slots.iter().find(|x| x.slot == *s));
                let holders = seen.map_or(&[][..], |x| x.nodes.as_slice());
                let ours = mine.contains(s);
                let others = holders.iter().any(|n| *n != self.cfg.node_id);
                let sibling = !ours && holders.contains(&self.cfg.node_id);
                let occupancy = match seen {
                    _ if ours || (!others && !sibling) => 0,
                    Some(x) if x.shared && self.cfg.mode == LeaseMode::Shared => 100,
                    _ if others => 500,
                    _ => 900,
                };
                if let Some(g) = self.global_of(i, s.chip) {
                    out.push(SlotOffer {
                        slot: FpaaSlot {
                            chip: g,
                            cab: s.cab,
                        },
                        rank: rank + occupancy,
                        pin: seen.and_then(|x| x.pin),
                    });
                }
            }
        }
        out.sort_by_key(|o| o.slot);
        out
    }
}

impl Drop for FpaaPool {
    fn drop(&mut self) {
        if let Some(stop) = &self.hub_stop {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

impl FpaaBoard for FpaaPool {
    fn status(&mut self) -> Result<BoardStatus, BoardError> {
        if !self.started {
            self.start();
        }
        self.absorb_discovery();
        self.probe_due();
        if self.members.is_empty() {
            let why = self
                .discovered
                .as_ref()
                .and_then(|d| {
                    d.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .last_error
                        .clone()
                })
                .map(|e| format!(" (hub: {e})"))
                .unwrap_or_default();
            return Err(BoardError::Unreachable(format!(
                "no FPAA boards in the pool: none listed and none discovered{why}"
            )));
        }
        if self.members.iter().any(|m| m.usable.is_ok()) {
            return Ok(BoardStatus {
                ready: true,
                needs_heal: false,
                primary: None,
            });
        }
        let why: Vec<String> = self
            .members
            .iter()
            .map(|m| {
                format!(
                    "{}: {}",
                    m.board_id,
                    m.usable.clone().err().unwrap_or_default()
                )
            })
            .collect();
        Err(BoardError::Refused(format!(
            "no usable FPAA board in the pool ({})",
            why.join("; ")
        )))
    }

    fn prepare(&mut self, slot: FpaaSlot, lo_hz: f64, hi_hz: f64) -> Result<(), BoardError> {
        self.with_member(slot.chip, |b, local| {
            b.prepare(
                FpaaSlot {
                    chip: local,
                    cab: slot.cab,
                },
                lo_hz,
                hi_hz,
            )
        })
    }

    fn set_rhythm(&mut self, slot: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError> {
        self.with_member(slot.chip, |b, local| {
            b.set_rhythm(
                FpaaSlot {
                    chip: local,
                    cab: slot.cab,
                },
                hz,
            )
        })
    }

    fn measure(&mut self, slot: FpaaSlot, expected_hz: f64) -> Result<Measurement, BoardError> {
        self.with_member(slot.chip, |b, local| {
            b.measure(
                FpaaSlot {
                    chip: local,
                    cab: slot.cab,
                },
                expected_hz,
            )
        })
    }

    fn describe(&self) -> String {
        let list: Vec<String> = self
            .members
            .iter()
            .map(|m| {
                format!(
                    "{} on {}{}",
                    m.board_id,
                    m.host,
                    if m.hardware { "" } else { " (simulated)" }
                )
            })
            .collect();
        format!(
            "FPAA pool of {} boards for node {}: {}",
            self.members.len(),
            self.cfg.node_id,
            if list.is_empty() {
                "none yet".into()
            } else {
                list.join(", ")
            }
        )
    }

    fn is_hardware(&self) -> bool {
        self.members.iter().any(|m| m.hardware)
    }

    fn release(&mut self, slot: FpaaSlot) {
        if let Some(&(m, local)) = self.chips.get(&slot.chip) {
            self.members[m].board.board().release(FpaaSlot {
                chip: local,
                cab: slot.cab,
            });
        }
    }

    fn inventory(&mut self) -> Option<Vec<SlotOffer>> {
        let offers = self.current_offers();
        if offers == self.offers {
            return None;
        }
        self.offers = offers.clone();
        Some(offers)
    }

    fn locate(&self, chip: usize) -> Option<ChipLocation> {
        let &(m, local) = self.chips.get(&chip)?;
        let member = &self.members[m];
        match &member.board {
            MemberBoard::Remote(b) => b.locate(local),
            MemberBoard::Local(b) => Some(ChipLocation {
                board_id: member.board_id.clone(),
                host: member.host.clone(),
                endpoint: None,
                local_chip: local,
                hardware: member.hardware,
                primary: member.primary.clone(),
                description: b.describe(),
            }),
        }
    }

    fn links(&self) -> Vec<BoardLink> {
        self.members
            .iter()
            .flat_map(|m| match &m.board {
                MemberBoard::Remote(b) => {
                    let mut links = b.links();
                    for l in &mut links {
                        l.same_host = m.same_host;
                        l.usable = l.usable && m.usable.is_ok();
                    }
                    if links.is_empty() {
                        links.push(BoardLink {
                            board_id: m.board_id.clone(),
                            host: m.host.clone(),
                            endpoint: m.endpoint.clone(),
                            same_host: m.same_host,
                            rtt_ms: m.rtt_ms,
                            usable: false,
                            hardware: m.hardware,
                            slots: 0,
                        });
                    }
                    links
                }
                MemberBoard::Local(_) => vec![BoardLink {
                    board_id: m.board_id.clone(),
                    host: m.host.clone(),
                    endpoint: None,
                    same_host: true,
                    rtt_ms: None,
                    usable: m.usable.is_ok(),
                    hardware: m.hardware,
                    slots: m.slots.len(),
                }],
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spec_and_gateway_lists_parse() {
        let s = PoolSpec::parse("http://ames-web:8096/").unwrap();
        assert_eq!(s.hub.as_deref(), Some("http://ames-web:8096"));
        let s = PoolSpec::parse(
            "hub=https://hub.example/ames;gateways=http://pika-host:7980#0+1, http://cpu-d:7980;local=127.0.0.1:7979",
        )
        .unwrap();
        assert_eq!(s.gateways.len(), 2);
        assert_eq!(s.gateways[0].chips, Some([0usize, 1].into_iter().collect()));
        assert_eq!(s.gateways[1].chips, None);
        assert_eq!(s.local.as_deref(), Some("127.0.0.1:7979"));
        assert!(PoolSpec::parse("local=10.0.0.5:7979").is_err());
        assert!(PoolSpec::parse("gateways=ftp://x").is_err());
        assert!(PoolSpec::parse("nonsense").is_err());
        assert!(GatewayTarget::parse("http://x:1#a").is_err());
        assert_eq!(PoolSpec::parse("").unwrap(), PoolSpec::default());
    }

    #[test]
    fn registry_parses_both_shapes_and_skips_bad_entries() {
        let v = json!({"boards": [
            {"board_id": "pika-host:0", "host": "pika-host.lan", "endpoint": "http://pika-host:7980/", "live": true},
            {"board_id": "cpu-d:0", "host": "cpu-d", "endpoint": "http://cpu-d:7980", "status": "stale"},
            {"board_id": "bad id", "host": "x", "endpoint": "http://x:1"},
            {"board_id": "noendpoint", "host": "x"},
        ]});
        let r = parse_registry(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].host, "pika-host");
        assert_eq!(r[0].endpoint, "http://pika-host:7980");
        assert!(r[0].live && !r[1].live);
        let r = parse_registry(
            &json!([{"board_id": "a", "host": "h", "endpoint": "http://h:1", "stale": true}]),
        );
        assert!(!r[0].live);
        assert!(parse_registry(&json!("nope")).is_empty());
    }

    #[test]
    fn ranks_prefer_this_host_then_the_lowest_round_trip() {
        let mut pool = FpaaPool::new(PoolConfig::new("n1", "cpu-b"));
        pool.add_remote("http://cpu-d:7980", None, None);
        pool.add_remote("http://127.0.0.1:7980", None, None);
        assert!(!pool.members[0].same_host);
        assert!(pool.members[1].same_host, "loopback endpoint is this host");
        pool.members[0].rtt_ms = Some(2.4);
        pool.members[0].usable = Ok(());
        pool.members[1].usable = Ok(());
        assert_eq!(pool.members[1].rank(), 0);
        assert_eq!(pool.members[0].rank(), 1_003);
        pool.members[0].usable = Err("down".into());
        assert_eq!(pool.members[0].rank(), 101_003);
        assert!(pool.same_host("cpu-b.lan", None));
        assert!(!pool.same_host("cpu-c", Some("http://cpu-c:7980")));
    }
}
