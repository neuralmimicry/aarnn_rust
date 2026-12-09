// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Who may drive which FPAA resources on one host, for how long, and with
//! whom. Pure bookkeeping on a millisecond clock the caller supplies, so
//! every rule is testable without a network or a board.
//!
//! **Capacity is counted in resources, not chips.** Each chip has four
//! CABs; the gateway's configuration lists which CABs hold which circuit
//! (today the Pi.Ka primary puts one sine oscillator in CAB 1 of each chip;
//! composed primaries will put more circuits on a chip). A lease holds
//! CABs, so one chip can carry several different circuits, or several
//! identical ones for parallelism, for different nodes at once.
//!
//! - **Matching.** A lease names the circuit its kernel needs, and whether
//!   it needs a measured output. A chip has one measured output per IO5
//!   pin the primary routes a comparator to: one (IO5P) with Okika `4osc`,
//!   two (IO5P and IO5N) with a two-slot primary
//!   (`aarnn_an231::routing::two_slot_primary`). Each measurable CAB names
//!   its pin, and at most one measured instance per output is handed out.
//! - **Packing.** A lease may ask for a number of CABs instead of naming
//!   them; the table picks free matching CABs best-fit (on the chips
//!   already most used), keeping whole chips free for circuits that need
//!   them.
//! - **Sharing.** A shared lease may join a running circuit another lease
//!   holds in shared mode when the demands are compatible (for a rhythm:
//!   the running frequency is within the joiner's tolerance). A change to a
//!   shared circuit needs every holder's agreement (inside every holder's
//!   tolerance band); otherwise the changer is refused and told of a free
//!   CAB to split onto. Consumers per circuit are counted.
//! - **Time division** is an explicit mode, accepted only when enabled and
//!   when the kernel's switch overhead is under the configured ceiling;
//!   never implicit.
//! - **Lifetime.** A lease lives `ttl_ms` from its grant or last renewal;
//!   on expiry, or when released, its CABs are freed.
//! - **Fairness.** A node refused a busy CAB joins its queue; a freed CAB
//!   is reserved for the oldest waiter for `reserve_ms`. A node may hold at
//!   most `max_slots_per_node` CABs; while other nodes wait, a node holding
//!   its fair share (CABs / nodes) gets no more.
//! - **Control.** `fpaa:control` may revoke any lease and stop all leasing
//!   (the emergency stop of spec INV-017).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

pub use aarnn_an231::routing::Io5Pin;

use crate::board::FpaaSlot;
use crate::catalogue::TdmProfile;

/// CABs on one AN231E04.
pub const CABS_PER_CHIP: usize = 4;

/// One CAB the gateway offers, and the circuit the primary puts in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CabSpec {
    pub slot: FpaaSlot,
    pub circuit: String,
    /// Its output is one the chip's measurement reads.
    pub measurable: bool,
    /// The IO5 pin a measurable CAB's oscillator is read on (`None`: the
    /// chip's only measured output, IO5P, as before pins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

impl CabSpec {
    /// The measured output this CAB occupies: (chip, pin), for a
    /// measurable CAB.
    pub fn output(&self) -> Option<(usize, Io5Pin)> {
        self.measurable
            .then(|| (self.slot.chip, self.pin.unwrap_or_default()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeasePolicy {
    pub ttl_ms: u64,
    /// The renewal period a holder is told to use.
    pub renew_ms: u64,
    pub max_slots_per_node: usize,
    /// How long a freed CAB is kept for the node first in its queue.
    pub reserve_ms: u64,
    pub max_leases: usize,
    pub max_waiters: usize,
    /// A shared circuit's measurement is reused for another consumer within
    /// this age (the consumer is told how old it is).
    pub share_measure_reuse_ms: u64,
    /// Time-division multiplexing is accepted at all.
    pub tdm_enabled: bool,
    /// Largest switch overhead (fraction of circuit time) TDM may cost.
    pub tdm_max_overhead: f64,
}

impl Default for LeasePolicy {
    fn default() -> Self {
        Self {
            ttl_ms: 30_000,
            renew_ms: 10_000,
            max_slots_per_node: usize::MAX,
            reserve_ms: 20_000,
            max_leases: 256,
            max_waiters: 256,
            share_measure_reuse_ms: 1_000,
            tdm_enabled: false,
            tdm_max_overhead: 0.25,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseMode {
    /// The CABs are this lease's alone.
    #[default]
    Exclusive,
    /// The running circuit is shared with compatible consumers.
    Shared,
    /// Explicit time-division multiplexing (off by default).
    TimeShared,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseRequest {
    pub node_id: String,
    pub host: String,
    /// Named CABs; empty with `count > 0` lets the table pick (packing).
    pub slots: Vec<FpaaSlot>,
    pub count: usize,
    pub band_hz: (f64, f64),
    pub kernel: String,
    /// The circuit the kernel needs in each CAB.
    pub circuit: String,
    pub needs_measured_output: bool,
    pub mode: LeaseMode,
    /// For a shared lease: the value the consumer wants now, and how far
    /// from it (percent) it still accepts.
    pub target_hz: Option<f64>,
    pub tolerance_pct: f64,
    /// The kernel's TDM profile (None: not eligible).
    pub tdm: Option<TdmProfile>,
    /// Packing only among these chips (one board of a stack, say).
    #[serde(default)]
    pub within_chips: Option<BTreeSet<usize>>,
}

impl LeaseRequest {
    fn accept_band(&self) -> Option<(f64, f64)> {
        self.target_hz.map(|t| band_around(t, self.tolerance_pct))
    }
}

/// `target` +/- `pct` percent.
pub fn band_around(target: f64, pct: f64) -> (f64, f64) {
    let d = target.abs() * pct.max(0.0) / 100.0;
    (target - d, target + d)
}

fn within(v: f64, (lo, hi): (f64, f64)) -> bool {
    v.is_finite() && v >= lo && v <= hi
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub lease_id: String,
    /// The principal that took it (only it, or `fpaa:control`, may act on
    /// it).
    pub principal: String,
    pub node_id: String,
    pub host: String,
    pub slots: Vec<FpaaSlot>,
    pub band_hz: (f64, f64),
    pub kernel: String,
    pub mode: LeaseMode,
    /// For a shared lease: the values this consumer accepts.
    pub accept_hz: Option<(f64, f64)>,
    pub tolerance_pct: f64,
    pub granted_ms: u64,
    pub expires_ms: u64,
    pub since_unix_s: f64,
    pub renewals: u64,
}

impl Lease {
    pub fn holds_chip(&self, chip: usize) -> bool {
        self.slots.iter().any(|s| s.chip == chip)
    }
}

/// Why a lease was refused or an operation on it was.
#[derive(Debug, Clone, PartialEq)]
pub enum LeaseError {
    Invalid(String),
    /// Another node holds the CAB (or it is reserved for the node first in
    /// its queue); this node is now queued at `queue_position` (1 = next).
    Busy {
        slot: FpaaSlot,
        reserved: bool,
        queue_position: usize,
        retry_after_ms: u64,
    },
    /// No CAB on this board holds the circuit the kernel needs, or not
    /// enough are free or shareable: capacity that packing and sharing
    /// cannot create.
    NoCircuit(String),
    /// A change to a shared circuit outside another holder's tolerance.
    ShareConflict {
        slot: FpaaSlot,
        detail: String,
        /// A free CAB with the same circuit to split onto, if any.
        alternative: Option<FpaaSlot>,
    },
    /// Time-division multiplexing refused (off, or not worth its overhead).
    TdmRefused(String),
    NodeLimit {
        held: usize,
        max: usize,
    },
    FairShare {
        held: usize,
        share: usize,
    },
    TooManyLeases,
    /// The board holding the CAB is not usable (not ready, needs a heal,
    /// or its `pika serve` is unreachable).
    Unavailable(String),
    /// No such lease for this principal.
    NotFound,
    /// The lease existed but expired or was revoked.
    Gone(String),
    /// The lease does not hold this slot or chip.
    NotLeased(String),
    Stopped,
}

impl LeaseError {
    /// A refusal for want of resources (counts as unmet demand after
    /// packing and sharing).
    pub fn is_capacity(&self) -> bool {
        matches!(
            self,
            Self::Busy { .. } | Self::NoCircuit(_) | Self::FairShare { .. } | Self::TooManyLeases
        )
    }
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid lease request: {why}"),
            Self::Busy {
                slot,
                reserved,
                queue_position,
                retry_after_ms,
            } => write!(
                f,
                "chip {} CAB {} {} another node; queued at position {queue_position}, retry in {:.1} s",
                slot.chip,
                slot.cab,
                if *reserved {
                    "is reserved for"
                } else {
                    "is held by"
                },
                *retry_after_ms as f64 / 1000.0
            ),
            Self::NoCircuit(why) => write!(f, "no matching circuit: {why}"),
            Self::ShareConflict {
                slot,
                detail,
                alternative,
            } => write!(
                f,
                "chip {} CAB {} is shared and the change is outside another holder's tolerance \
                 ({detail}){}",
                slot.chip,
                slot.cab,
                alternative
                    .map(|a| format!("; chip {} CAB {} is free to split onto", a.chip, a.cab))
                    .unwrap_or_default()
            ),
            Self::TdmRefused(why) => write!(f, "time-division multiplexing refused: {why}"),
            Self::NodeLimit { held, max } => {
                write!(f, "node holds {held} CABs; at most {max} per node")
            }
            Self::FairShare { held, share } => write!(
                f,
                "node holds {held} CABs and other nodes are waiting; fair share is {share}"
            ),
            Self::TooManyLeases => write!(f, "too many leases on this gateway"),
            Self::Unavailable(why) => write!(f, "board not usable: {why}"),
            Self::NotFound => write!(f, "no such lease"),
            Self::Gone(why) => write!(f, "lease {why}"),
            Self::NotLeased(what) => write!(f, "{what} is not held by this lease"),
            Self::Stopped => write!(f, "leasing is stopped on this gateway (emergency stop)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiter {
    pub node_id: String,
    pub slots: BTreeSet<FpaaSlot>,
    pub since_ms: u64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Reservation {
    node_id: String,
    until_ms: u64,
}

/// A running circuit's last value and measurement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CircuitState {
    pub setpoint_hz: Option<f64>,
    /// (hz, uncertainty, measured at ms, setpoint it was taken at)
    pub measured: Option<(f64, f64, u64, Option<f64>)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LeaseCounters {
    pub granted: u64,
    pub renewed: u64,
    pub released: u64,
    pub expired: u64,
    pub revoked: u64,
    pub refused: u64,
    /// Refusals for want of resources (after packing and sharing).
    pub refused_capacity: u64,
    /// CABs granted by joining a running shared circuit.
    pub joined_shared: u64,
    pub share_conflicts: u64,
    pub measurements_reused: u64,
}

/// One running circuit and its consumers (heartbeat `circuits`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitUse {
    pub chip: usize,
    pub cab: u8,
    pub circuit: String,
    pub kernel: String,
    pub consumers: usize,
    pub shared: bool,
    pub nodes: Vec<String>,
    pub setpoint_hz: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct LeaseTable {
    cabs: Vec<CabSpec>,
    policy: LeasePolicy,
    leases: BTreeMap<String, Lease>,
    state: BTreeMap<FpaaSlot, CircuitState>,
    waiters: Vec<Waiter>,
    reservations: BTreeMap<FpaaSlot, Reservation>,
    /// Chips on boards that are not usable now (and why).
    unavailable: BTreeMap<usize, String>,
    /// Recently ended leases (id -> how), so a late holder learns why.
    ended: VecDeque<(String, String)>,
    stopped: bool,
    pub counters: LeaseCounters,
}

impl LeaseTable {
    /// Every slot a measured oscillator CAB (the layout before
    /// resource-level configuration).
    pub fn new(slots: Vec<FpaaSlot>, policy: LeasePolicy) -> Self {
        Self::with_cabs(
            slots
                .into_iter()
                .map(|slot| CabSpec {
                    slot,
                    circuit: crate::catalogue::SINE_OSCILLATOR.into(),
                    measurable: true,
                    pin: None,
                })
                .collect(),
            policy,
        )
    }

    pub fn with_cabs(cabs: Vec<CabSpec>, policy: LeasePolicy) -> Self {
        let mut cabs = cabs;
        cabs.sort_by_key(|c| c.slot);
        cabs.dedup_by_key(|c| c.slot);
        Self {
            cabs,
            policy,
            leases: BTreeMap::new(),
            state: BTreeMap::new(),
            waiters: Vec::new(),
            reservations: BTreeMap::new(),
            unavailable: BTreeMap::new(),
            ended: VecDeque::new(),
            stopped: false,
            counters: LeaseCounters::default(),
        }
    }

    pub fn cabs(&self) -> &[CabSpec] {
        &self.cabs
    }

    pub fn slots(&self) -> Vec<FpaaSlot> {
        self.cabs.iter().map(|c| c.slot).collect()
    }

    pub fn cab(&self, slot: FpaaSlot) -> Option<&CabSpec> {
        self.cabs.iter().find(|c| c.slot == slot)
    }

    pub fn policy(&self) -> &LeasePolicy {
        &self.policy
    }

    pub fn leases(&self) -> impl Iterator<Item = &Lease> {
        self.leases.values()
    }

    pub fn waiters(&self) -> &[Waiter] {
        &self.waiters
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    pub fn chips(&self) -> BTreeSet<usize> {
        self.cabs.iter().map(|c| c.slot.chip).collect()
    }

    /// Mark the chips of boards that are not usable (replaces the set).
    pub fn set_unavailable(&mut self, chips: BTreeMap<usize, String>) {
        self.unavailable = chips;
    }

    /// The running value of `slot` after the board accepted it.
    pub fn set_setpoint(&mut self, slot: FpaaSlot, hz: f64) {
        self.state.entry(slot).or_default().setpoint_hz = Some(hz);
    }

    /// The leases holding `slot`.
    pub fn holders(&self, slot: FpaaSlot) -> Vec<&Lease> {
        self.leases
            .values()
            .filter(|l| l.slots.contains(&slot))
            .collect()
    }

    /// CABs held by at least one lease.
    pub fn in_use(&self) -> usize {
        self.cabs
            .iter()
            .filter(|c| self.leases.values().any(|l| l.slots.contains(&c.slot)))
            .count()
    }

    /// CABs on the chips this gateway offers (four per AN231E04).
    pub fn cabs_physical(&self) -> usize {
        self.chips().len() * CABS_PER_CHIP
    }

    /// CABs in use / CABs offered (0..1).
    pub fn packing_efficiency(&self) -> f64 {
        if self.cabs.is_empty() {
            0.0
        } else {
            self.in_use() as f64 / self.cabs.len() as f64
        }
    }

    pub fn shared_leases(&self) -> usize {
        self.leases
            .values()
            .filter(|l| l.mode == LeaseMode::Shared)
            .count()
    }

    pub fn circuit_state(&self, slot: FpaaSlot) -> CircuitState {
        self.state.get(&slot).copied().unwrap_or_default()
    }

    /// Every running circuit with its consumers.
    pub fn circuits(&self) -> Vec<CircuitUse> {
        self.cabs
            .iter()
            .filter_map(|c| {
                let holders = self.holders(c.slot);
                let first = holders.first()?;
                Some(CircuitUse {
                    chip: c.slot.chip,
                    cab: c.slot.cab,
                    circuit: c.circuit.clone(),
                    kernel: first.kernel.clone(),
                    consumers: holders.len(),
                    shared: holders.iter().any(|l| l.mode == LeaseMode::Shared),
                    nodes: holders.iter().map(|l| l.node_id.clone()).collect(),
                    setpoint_hz: self.circuit_state(c.slot).setpoint_hz,
                })
            })
            .collect()
    }

    fn held_by_node(&self, node_id: &str) -> usize {
        self.leases
            .values()
            .filter(|l| l.node_id == node_id)
            .map(|l| l.slots.len())
            .sum()
    }

    fn end(&mut self, id: &str, how: &str) {
        if self.ended.len() >= 1024 {
            self.ended.pop_front();
        }
        self.ended.push_back((id.to_string(), how.to_string()));
    }

    fn ended_how(&self, id: &str) -> Option<&str> {
        self.ended
            .iter()
            .rev()
            .find(|(i, _)| i == id)
            .map(|(_, how)| how.as_str())
    }

    /// Slots just freed go to the oldest waiter for each, for a while; a
    /// circuit nobody holds forgets its state.
    fn free_slots(&mut self, slots: &BTreeSet<FpaaSlot>, now_ms: u64) {
        for &slot in slots {
            if !self.holders(slot).is_empty() {
                continue;
            }
            self.state.remove(&slot);
            self.reservations.remove(&slot);
            if let Some(w) = self
                .waiters
                .iter()
                .filter(|w| w.slots.contains(&slot) && w.expires_ms > now_ms)
                .min_by_key(|w| w.since_ms)
            {
                self.reservations.insert(
                    slot,
                    Reservation {
                        node_id: w.node_id.clone(),
                        until_ms: now_ms + self.policy.reserve_ms,
                    },
                );
            }
        }
    }

    /// End every lease past its expiry; returns them.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Lease> {
        let gone: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, l)| l.expires_ms <= now_ms)
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = Vec::new();
        let mut freed = BTreeSet::new();
        for id in gone {
            if let Some(l) = self.leases.remove(&id) {
                self.counters.expired += 1;
                self.end(&id, "expired");
                freed.extend(l.slots.iter().copied());
                out.push(l);
            }
        }
        self.waiters.retain(|w| w.expires_ms > now_ms);
        self.reservations.retain(|_, r| r.until_ms > now_ms);
        self.free_slots(&freed, now_ms);
        out
    }

    fn queue(&mut self, node_id: &str, slots: &BTreeSet<FpaaSlot>, now_ms: u64) -> usize {
        let expires_ms = now_ms + 2 * self.policy.ttl_ms.max(self.policy.reserve_ms);
        if let Some(w) = self.waiters.iter_mut().find(|w| w.node_id == node_id) {
            w.slots.extend(slots.iter().copied());
            w.expires_ms = expires_ms;
        } else if self.waiters.len() < self.policy.max_waiters {
            self.waiters.push(Waiter {
                node_id: node_id.to_string(),
                slots: slots.clone(),
                since_ms: now_ms,
                expires_ms,
            });
        }
        let since = self
            .waiters
            .iter()
            .find(|w| w.node_id == node_id)
            .map_or(u64::MAX, |w| w.since_ms);
        1 + self
            .waiters
            .iter()
            .filter(|w| w.node_id != node_id && w.since_ms < since && !w.slots.is_disjoint(slots))
            .count()
    }

    fn matches(&self, c: &CabSpec, req: &LeaseRequest) -> bool {
        c.circuit == req.circuit && (!req.needs_measured_output || c.measurable)
    }

    fn usable(&self, slot: FpaaSlot) -> Result<(), LeaseError> {
        match self.unavailable.get(&slot.chip) {
            Some(why) => Err(LeaseError::Unavailable(why.clone())),
            None => Ok(()),
        }
    }

    /// Can `req` take `slot` now? `Ok(true)`: joins a shared circuit;
    /// `Err((reserved, retry_after_ms))`: busy.
    fn admissible(
        &self,
        slot: FpaaSlot,
        req: &LeaseRequest,
        now_ms: u64,
    ) -> Result<bool, (bool, u64)> {
        if let Some(r) = self.reservations.get(&slot)
            && r.node_id != req.node_id
            && r.until_ms > now_ms
        {
            return Err((true, r.until_ms - now_ms));
        }
        let holders = self.holders(slot);
        if holders.is_empty() {
            return Ok(false);
        }
        let joinable = req.mode == LeaseMode::Shared
            && holders
                .iter()
                .all(|l| l.mode == LeaseMode::Shared && l.kernel == req.kernel)
            && match (self.circuit_state(slot).setpoint_hz, req.accept_band()) {
                (Some(sp), Some(band)) => within(sp, band),
                (None, _) => true,
                (Some(_), None) => false,
            };
        if joinable {
            return Ok(true);
        }
        let retry = holders
            .iter()
            .map(|l| l.expires_ms.saturating_sub(now_ms))
            .min()
            .unwrap_or(0);
        Err((false, retry))
    }

    /// Choose `count` CABs for `req` (packing): join compatible shared
    /// circuits first, then free CABs best-fit (on the chips already most
    /// used, so whole chips stay free), lowest slot last.
    fn pick(&self, req: &LeaseRequest, now_ms: u64) -> Result<Vec<FpaaSlot>, LeaseError> {
        let matching: Vec<&CabSpec> = self
            .cabs
            .iter()
            .filter(|c| self.matches(c, req))
            .filter(|c| {
                req.within_chips
                    .as_ref()
                    .is_none_or(|w| w.contains(&c.slot.chip))
            })
            .collect();
        if matching.is_empty() {
            return Err(LeaseError::NoCircuit(format!(
                "no CAB holds a {} circuit{}",
                req.circuit,
                if req.needs_measured_output {
                    " with a measured output"
                } else {
                    ""
                }
            )));
        }
        let used_on_chip = |chip: usize| {
            self.cabs
                .iter()
                .filter(|c| c.slot.chip == chip && !self.holders(c.slot).is_empty())
                .count()
        };
        let mut joins = Vec::new();
        let mut free = Vec::new();
        let mut down = None;
        for c in matching {
            if let Err(e) = self.usable(c.slot) {
                down = Some(e);
                continue;
            }
            match self.admissible(c.slot, req, now_ms) {
                Ok(true) => joins.push(c.slot),
                Ok(false) => free.push(c.slot),
                Err(_) => {}
            }
        }
        free.sort_by_key(|s| (std::cmp::Reverse(used_on_chip(s.chip)), *s));
        let mut out = Vec::new();
        let mut outputs = BTreeSet::new();
        for s in joins.into_iter().chain(free) {
            if out.len() == req.count {
                break;
            }
            // One measured instance per measured output (a chip has one per
            // routed IO5 pin), so each can be told apart.
            if req.needs_measured_output
                && let Some(o) = self.cab(s).and_then(CabSpec::output)
                && !outputs.insert(o)
            {
                continue;
            }
            out.push(s);
        }
        if out.len() < req.count {
            if out.is_empty()
                && let Some(e) = down
            {
                return Err(e);
            }
            return Err(LeaseError::NoCircuit(format!(
                "{} of {} matching CABs are free or shareable",
                out.len(),
                req.count
            )));
        }
        Ok(out)
    }

    /// Grant `req` to `principal` under the id `lease_id`.
    pub fn grant(
        &mut self,
        req: &LeaseRequest,
        principal: &str,
        lease_id: String,
        now_ms: u64,
        unix_s: f64,
    ) -> Result<Lease, LeaseError> {
        self.expire(now_ms);
        let result = self.try_grant(req, principal, lease_id, now_ms, unix_s);
        if let Err(e) = &result {
            self.counters.refused += 1;
            if e.is_capacity() {
                self.counters.refused_capacity += 1;
            }
        }
        result
    }

    fn check_tdm(&self, req: &LeaseRequest) -> Result<(), LeaseError> {
        if !self.policy.tdm_enabled {
            return Err(LeaseError::TdmRefused(
                "off on this gateway (an explicit, overhead-accounted mode; FPAA_GATEWAY_TDM)"
                    .into(),
            ));
        }
        match req.tdm {
            None => Err(LeaseError::TdmRefused(format!(
                "kernel {} declares no time-division profile",
                req.kernel
            ))),
            Some(p) if p.overhead() > self.policy.tdm_max_overhead => {
                Err(LeaseError::TdmRefused(format!(
                    "switch overhead {:.0} % exceeds the {:.0} % ceiling",
                    100.0 * p.overhead(),
                    100.0 * self.policy.tdm_max_overhead
                )))
            }
            Some(_) => Ok(()),
        }
    }

    fn named_slots(&self, req: &LeaseRequest) -> Result<Vec<FpaaSlot>, LeaseError> {
        let set: BTreeSet<FpaaSlot> = req.slots.iter().copied().collect();
        if set.len() != req.slots.len() {
            return Err(LeaseError::Invalid("a slot is requested twice".into()));
        }
        for s in &set {
            let Some(c) = self.cab(*s) else {
                return Err(LeaseError::Invalid(format!(
                    "chip {} CAB {} is not offered by this gateway",
                    s.chip, s.cab
                )));
            };
            if !self.matches(c, req) {
                return Err(LeaseError::Invalid(format!(
                    "chip {} CAB {} holds a {}{} circuit; kernel {} needs {}{}",
                    s.chip,
                    s.cab,
                    c.circuit,
                    if c.measurable { " (measured)" } else { "" },
                    req.kernel,
                    req.circuit,
                    if req.needs_measured_output {
                        " with a measured output"
                    } else {
                        ""
                    }
                )));
            }
            self.usable(*s)?;
        }
        Ok(set.into_iter().collect())
    }

    fn try_grant(
        &mut self,
        req: &LeaseRequest,
        principal: &str,
        lease_id: String,
        now_ms: u64,
        unix_s: f64,
    ) -> Result<Lease, LeaseError> {
        if self.stopped {
            return Err(LeaseError::Stopped);
        }
        if req.mode == LeaseMode::TimeShared {
            self.check_tdm(req)?;
        }
        if req.mode == LeaseMode::Shared && req.target_hz.is_none() {
            return Err(LeaseError::Invalid(
                "a shared lease states target_hz (and tolerance_pct)".into(),
            ));
        }
        if self.leases.contains_key(&lease_id) {
            return Err(LeaseError::Invalid("lease id collision".into()));
        }
        if self.leases.len() >= self.policy.max_leases {
            return Err(LeaseError::TooManyLeases);
        }
        let wanted: Vec<FpaaSlot> = if req.slots.is_empty() {
            if req.count == 0 || req.count > 16 {
                return Err(LeaseError::Invalid(
                    "name 1-16 slots or ask for a count of 1-16".into(),
                ));
            }
            self.pick(req, now_ms)?
        } else {
            self.named_slots(req)?
        };
        // A CAB held or reserved for another node: join its queue.
        let mut joined = 0;
        for s in &wanted {
            match self.admissible(*s, req, now_ms) {
                Ok(join) => joined += usize::from(join),
                Err((reserved, retry_after_ms)) => {
                    let set: BTreeSet<FpaaSlot> = wanted.iter().copied().collect();
                    let queue_position = self.queue(&req.node_id, &set, now_ms);
                    return Err(LeaseError::Busy {
                        slot: *s,
                        reserved,
                        queue_position,
                        retry_after_ms,
                    });
                }
            }
        }
        let held = self.held_by_node(&req.node_id);
        if held + wanted.len() > self.policy.max_slots_per_node {
            return Err(LeaseError::NodeLimit {
                held,
                max: self.policy.max_slots_per_node,
            });
        }
        // Fair share while others wait (joining a shared circuit takes no
        // CAB from anyone).
        let new_cabs = wanted.len() - joined;
        let others_waiting = self.waiters.iter().any(|w| w.node_id != req.node_id);
        if others_waiting && new_cabs > 0 {
            let nodes: BTreeSet<&str> = self
                .leases
                .values()
                .map(|l| l.node_id.as_str())
                .chain(self.waiters.iter().map(|w| w.node_id.as_str()))
                .chain(std::iter::once(req.node_id.as_str()))
                .collect();
            let share = (self.cabs.len() / nodes.len().max(1)).max(1);
            if held + new_cabs > share {
                return Err(LeaseError::FairShare { held, share });
            }
        }
        for s in &wanted {
            self.reservations.remove(s);
        }
        if let Some(w) = self.waiters.iter_mut().find(|w| w.node_id == req.node_id) {
            w.slots.retain(|s| !wanted.contains(s));
        }
        self.waiters.retain(|w| !w.slots.is_empty());
        let lease = Lease {
            lease_id: lease_id.clone(),
            principal: principal.to_string(),
            node_id: req.node_id.clone(),
            host: req.host.clone(),
            slots: wanted,
            band_hz: req.band_hz,
            kernel: req.kernel.clone(),
            mode: req.mode,
            accept_hz: req.accept_band(),
            tolerance_pct: req.tolerance_pct,
            granted_ms: now_ms,
            expires_ms: now_ms + self.policy.ttl_ms,
            since_unix_s: unix_s,
            renewals: 0,
        };
        self.leases.insert(lease_id, lease.clone());
        self.counters.granted += 1;
        self.counters.joined_shared += joined as u64;
        Ok(lease)
    }

    fn owned(&self, id: &str, principal: &str) -> Result<&Lease, LeaseError> {
        match self.leases.get(id) {
            Some(l) if l.principal == principal => Ok(l),
            // Another principal's lease is reported as absent.
            Some(_) => Err(LeaseError::NotFound),
            None => Err(match self.ended_how(id) {
                Some(how) if how != "released" => LeaseError::Gone(how.to_string()),
                _ => LeaseError::NotFound,
            }),
        }
    }

    pub fn renew(&mut self, id: &str, principal: &str, now_ms: u64) -> Result<Lease, LeaseError> {
        self.expire(now_ms);
        self.owned(id, principal)?;
        let ttl = self.policy.ttl_ms;
        let lease = self.leases.get_mut(id).ok_or(LeaseError::NotFound)?;
        lease.expires_ms = now_ms + ttl;
        lease.renewals += 1;
        self.counters.renewed += 1;
        Ok(lease.clone())
    }

    /// Give a lease back (its owner), or revoke it (`control`).
    pub fn release(
        &mut self,
        id: &str,
        principal: &str,
        control: bool,
        now_ms: u64,
    ) -> Result<Lease, LeaseError> {
        self.expire(now_ms);
        let revoking = match self.leases.get(id) {
            Some(l) if l.principal == principal => false,
            Some(_) if control => true,
            _ => {
                self.owned(id, principal)?;
                return Err(LeaseError::NotFound);
            }
        };
        let lease = self.leases.remove(id).ok_or(LeaseError::NotFound)?;
        if revoking {
            self.counters.revoked += 1;
            self.end(id, "revoked");
        } else {
            self.counters.released += 1;
            self.end(id, "released");
        }
        let freed = lease.slots.iter().copied().collect();
        self.free_slots(&freed, now_ms);
        Ok(lease)
    }

    /// The live lease `id` of `principal`, holding `slot` (or a slot on
    /// `chip`) when given.
    pub fn check(
        &mut self,
        id: &str,
        principal: &str,
        now_ms: u64,
        slot: Option<FpaaSlot>,
        chip: Option<usize>,
    ) -> Result<Lease, LeaseError> {
        self.expire(now_ms);
        let lease = self.owned(id, principal)?;
        if let Some(s) = slot
            && !lease.slots.contains(&s)
        {
            return Err(LeaseError::NotLeased(format!(
                "chip {} CAB {}",
                s.chip, s.cab
            )));
        }
        if let Some(c) = chip
            && !lease.holds_chip(c)
        {
            return Err(LeaseError::NotLeased(format!("chip {c}")));
        }
        Ok(lease.clone())
    }

    /// A value change on `slot` asked by lease `id`. `Ok(true)`: write it;
    /// `Ok(false)`: keep the running value (a shared circuit already within
    /// the asker's tolerance whose change another holder would not accept);
    /// `Err`: conflict (split onto the alternative).
    pub fn propose(
        &mut self,
        id: &str,
        slot: FpaaSlot,
        hz: f64,
        tolerance_pct: Option<f64>,
    ) -> Result<bool, LeaseError> {
        let Some(lease) = self.leases.get(id).cloned() else {
            return Err(LeaseError::NotFound);
        };
        let others: Vec<Lease> = self
            .holders(slot)
            .into_iter()
            .filter(|l| l.lease_id != id)
            .cloned()
            .collect();
        let pct = tolerance_pct.unwrap_or(lease.tolerance_pct);
        let mine = band_around(hz, pct);
        if lease.mode == LeaseMode::Shared
            && let Some(l) = self.leases.get_mut(id)
        {
            l.accept_hz = Some(mine);
            l.tolerance_pct = pct;
        }
        let refusers: Vec<String> = others
            .iter()
            .filter(|l| l.accept_hz.is_none_or(|b| !within(hz, b)))
            .map(|l| match l.accept_hz {
                Some((lo, hi)) => format!("node {} accepts {lo:.3}-{hi:.3} Hz", l.node_id),
                None => format!("node {} holds it exclusively", l.node_id),
            })
            .collect();
        if refusers.is_empty() {
            // The caller writes it, then commits it with `set_setpoint`.
            return Ok(true);
        }
        if self
            .circuit_state(slot)
            .setpoint_hz
            .is_some_and(|sp| within(sp, mine))
        {
            return Ok(false);
        }
        self.counters.share_conflicts += 1;
        let spec = self.cab(slot).cloned();
        let alternative = self
            .cabs
            .iter()
            .filter(|c| {
                spec.as_ref()
                    .is_some_and(|s| s.circuit == c.circuit && s.measurable == c.measurable)
            })
            .map(|c| c.slot)
            .find(|s| self.holders(*s).is_empty() && !self.reservations.contains_key(s));
        Err(LeaseError::ShareConflict {
            slot,
            detail: refusers.join("; "),
            alternative,
        })
    }

    /// Remember a measurement of `slot`.
    pub fn record_measurement(
        &mut self,
        slot: FpaaSlot,
        hz: f64,
        uncertainty_hz: f64,
        now_ms: u64,
    ) {
        let st = self.state.entry(slot).or_default();
        st.measured = Some((hz, uncertainty_hz, now_ms, st.setpoint_hz));
    }

    /// A shared circuit's recent measurement (same setpoint, within the
    /// reuse age), with its age in ms.
    pub fn reusable_measurement(&mut self, slot: FpaaSlot, now_ms: u64) -> Option<(f64, f64, u64)> {
        if self.holders(slot).len() < 2 {
            return None;
        }
        let st = self.circuit_state(slot);
        let (hz, unc, at, sp) = st.measured?;
        let age = now_ms.saturating_sub(at);
        if sp == st.setpoint_hz && age <= self.policy.share_measure_reuse_ms {
            self.counters.measurements_reused += 1;
            Some((hz, unc, age))
        } else {
            None
        }
    }

    /// Whether `id` is live at `now_ms` (the board worker's last check
    /// before it touches the chip).
    pub fn live(&self, id: &str, now_ms: u64) -> bool {
        !self.stopped && self.leases.get(id).is_some_and(|l| l.expires_ms > now_ms)
    }

    /// A band change for `chip` (the CAB clock is chip-wide): allowed only
    /// when lease `id` is the only holder of any CAB on that chip.
    pub fn band_allowed(&self, id: &str, chip: usize) -> Result<(), String> {
        let others: Vec<&str> = self
            .leases
            .values()
            .filter(|l| l.lease_id != id && l.holds_chip(chip))
            .map(|l| l.node_id.as_str())
            .collect();
        if others.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the CAB clock is chip-wide and chip {chip} also serves {}",
                others.join(", ")
            ))
        }
    }

    pub fn set_band(&mut self, id: &str, band_hz: (f64, f64)) {
        if let Some(l) = self.leases.get_mut(id) {
            l.band_hz = band_hz;
        }
    }

    /// Emergency stop: revoke every lease and refuse new ones.
    pub fn stop(&mut self) -> Vec<Lease> {
        self.stopped = true;
        let all: Vec<Lease> = std::mem::take(&mut self.leases).into_values().collect();
        for l in &all {
            self.counters.revoked += 1;
            self.end(&l.lease_id, "revoked");
        }
        self.waiters.clear();
        self.reservations.clear();
        self.state.clear();
        all
    }

    pub fn resume(&mut self) {
        self.stopped = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::SINE_OSCILLATOR;

    fn slot(chip: usize) -> FpaaSlot {
        FpaaSlot { chip, cab: 1 }
    }

    fn req(node: &str, chips: &[usize]) -> LeaseRequest {
        LeaseRequest {
            node_id: node.into(),
            host: format!("{node}-host"),
            slots: chips.iter().map(|&c| slot(c)).collect(),
            count: 0,
            band_hz: (1.0, 100.0),
            kernel: "fpaa_rhythm".into(),
            circuit: SINE_OSCILLATOR.into(),
            needs_measured_output: true,
            mode: LeaseMode::Exclusive,
            target_hz: None,
            tolerance_pct: 2.0,
            tdm: None,
            within_chips: None,
        }
    }

    fn shared(node: &str, slots: &[FpaaSlot], hz: f64) -> LeaseRequest {
        LeaseRequest {
            slots: slots.to_vec(),
            mode: LeaseMode::Shared,
            target_hz: Some(hz),
            ..req(node, &[])
        }
    }

    fn table(chips: usize) -> LeaseTable {
        LeaseTable::new(
            (0..chips).map(slot).collect(),
            LeasePolicy {
                ttl_ms: 1_000,
                renew_ms: 300,
                reserve_ms: 500,
                ..LeasePolicy::default()
            },
        )
    }

    /// Two chips: chip 0 holds a measured oscillator in CAB 1, unmeasured
    /// oscillators in CABs 2-3 and a filter in CAB 4; chip 1 one measured
    /// oscillator.
    fn composed() -> LeaseTable {
        let cab = |chip, cab: u8, circuit: &str, measurable| CabSpec {
            slot: FpaaSlot { chip, cab },
            circuit: circuit.into(),
            measurable,
            pin: None,
        };
        LeaseTable::with_cabs(
            vec![
                cab(0, 1, SINE_OSCILLATOR, true),
                cab(0, 2, SINE_OSCILLATOR, false),
                cab(0, 3, SINE_OSCILLATOR, false),
                cab(0, 4, "biquad_filter", false),
                cab(1, 1, SINE_OSCILLATOR, true),
            ],
            LeasePolicy::default(),
        )
    }

    /// The two-slot primary: on every chip an oscillator in CAB 2 measured
    /// on IO5P and one in CAB 3 measured on IO5N.
    fn two_slot(chips: usize) -> LeaseTable {
        LeaseTable::with_cabs(
            (0..chips)
                .flat_map(|chip| {
                    [(2, Io5Pin::P), (3, Io5Pin::N)].map(|(cab, pin)| CabSpec {
                        slot: FpaaSlot { chip, cab },
                        circuit: SINE_OSCILLATOR.into(),
                        measurable: true,
                        pin: Some(pin),
                    })
                })
                .collect(),
            LeasePolicy::default(),
        )
    }

    #[test]
    fn two_measured_outputs_per_chip_are_leased_one_per_pin() {
        let mut t = two_slot(4);
        // Eight measured rhythms on four chips: both pins of every chip.
        let mut all = req("a", &[]);
        all.count = 8;
        let a = t.grant(&all, "pa", "La".into(), 0, 0.0).unwrap();
        assert_eq!(a.slots.len(), 8);
        for chip in 0..4 {
            for cab in [2, 3] {
                assert!(a.slots.contains(&FpaaSlot { chip, cab }));
            }
        }
        t.release("La", "pa", false, 1).unwrap();
        // Two nodes on one chip, one per pin, named explicitly.
        let mut p = req("p", &[]);
        p.slots = vec![FpaaSlot { chip: 0, cab: 2 }];
        let mut n = req("n", &[]);
        n.slots = vec![FpaaSlot { chip: 0, cab: 3 }];
        t.grant(&p, "pp", "Lp".into(), 2, 0.0).unwrap();
        t.grant(&n, "pn", "Ln".into(), 3, 0.0).unwrap();
        // Both of chip 0's outputs are held, so a third node asking for
        // two by count gets the pair of the next chip.
        let mut c = req("c", &[]);
        c.count = 2;
        let got = t.grant(&c, "pc", "Lc".into(), 4, 0.0).unwrap();
        assert!(got.slots.iter().all(|s| s.chip != 0), "{:?}", got.slots);
        assert_eq!(got.slots.len(), 2);
        assert_eq!(
            t.cab(FpaaSlot { chip: 0, cab: 3 })
                .and_then(CabSpec::output),
            Some((0, Io5Pin::N))
        );

        // Two measurable CABs that share one output (no pins: both IO5P)
        // still give one measured instance per chip.
        let shared_output = LeaseTable::with_cabs(
            [1, 2]
                .map(|cab| CabSpec {
                    slot: FpaaSlot { chip: 0, cab },
                    circuit: SINE_OSCILLATOR.into(),
                    measurable: true,
                    pin: None,
                })
                .to_vec(),
            LeasePolicy::default(),
        );
        let mut t = shared_output;
        let mut two = req("a", &[]);
        two.count = 2;
        assert!(matches!(
            t.grant(&two, "pa", "L2".into(), 0, 0.0),
            Err(LeaseError::NoCircuit(_))
        ));
        two.count = 1;
        assert_eq!(
            t.grant(&two, "pa", "L1".into(), 1, 0.0)
                .unwrap()
                .slots
                .len(),
            1
        );
    }

    #[test]
    fn contention_queues_and_the_first_waiter_gets_the_cab_next() {
        let mut t = table(1);
        let a = t.grant(&req("a", &[0]), "pa", "La".into(), 0, 0.0).unwrap();
        assert_eq!(a.expires_ms, 1_000);
        let e = t.grant(&req("b", &[0]), "pb", "Lb".into(), 10, 0.0);
        assert!(matches!(
            e,
            Err(LeaseError::Busy {
                queue_position: 1,
                reserved: false,
                ..
            })
        ));
        let e = t.grant(&req("c", &[0]), "pc", "Lc".into(), 20, 0.0);
        assert!(matches!(
            e,
            Err(LeaseError::Busy {
                queue_position: 2,
                ..
            })
        ));
        // A releases: the CAB is reserved for b (first in the queue).
        t.release("La", "pa", false, 100).unwrap();
        assert!(matches!(
            t.grant(&req("c", &[0]), "pc", "Lc2".into(), 110, 0.0),
            Err(LeaseError::Busy { reserved: true, .. })
        ));
        let b = t
            .grant(&req("b", &[0]), "pb", "Lb2".into(), 120, 0.0)
            .unwrap();
        assert_eq!(b.node_id, "b");
        assert_eq!(t.counters.granted, 2);
        assert!(t.counters.refused_capacity >= 3);
    }

    #[test]
    fn expiry_frees_the_cab_and_renewal_keeps_it() {
        let mut t = table(1);
        t.grant(&req("a", &[0]), "pa", "La".into(), 0, 0.0).unwrap();
        t.renew("La", "pa", 800).unwrap();
        assert!(t.check("La", "pa", 1_500, Some(slot(0)), None).is_ok());
        assert!(matches!(
            t.grant(&req("b", &[0]), "pb", "Lb".into(), 1_600, 0.0),
            Err(LeaseError::Busy { .. })
        ));
        let gone = t.expire(1_800);
        assert_eq!(gone.len(), 1);
        assert_eq!(t.counters.expired, 1);
        assert_eq!(
            t.check("La", "pa", 1_810, None, None),
            Err(LeaseError::Gone("expired".into()))
        );
        assert_eq!(
            t.renew("La", "pa", 1_810),
            Err(LeaseError::Gone("expired".into()))
        );
        t.grant(&req("b", &[0]), "pb", "Lb2".into(), 1_820, 0.0)
            .unwrap();
    }

    #[test]
    fn operations_are_scoped_to_the_owner_and_the_leased_slots() {
        let mut t = table(2);
        t.grant(&req("a", &[0]), "pa", "La".into(), 0, 0.0).unwrap();
        assert_eq!(
            t.check("La", "pb", 1, Some(slot(0)), None),
            Err(LeaseError::NotFound),
            "another principal cannot use it"
        );
        assert!(matches!(
            t.check("La", "pa", 1, Some(slot(1)), None),
            Err(LeaseError::NotLeased(_))
        ));
        assert!(matches!(
            t.check("La", "pa", 1, None, Some(1)),
            Err(LeaseError::NotLeased(_))
        ));
        assert_eq!(
            t.release("La", "pb", false, 2),
            Err(LeaseError::NotFound),
            "only the owner releases"
        );
        t.release("La", "admin", true, 3).unwrap();
        assert_eq!(t.counters.revoked, 1);
        assert_eq!(
            t.check("La", "pa", 4, None, None),
            Err(LeaseError::Gone("revoked".into()))
        );
    }

    #[test]
    fn node_limit_and_fair_share() {
        let mut t = LeaseTable::new(
            (0..5).map(slot).collect(),
            LeasePolicy {
                max_slots_per_node: 3,
                ..LeasePolicy::default()
            },
        );
        t.grant(&req("a", &[0]), "pa", "L1".into(), 0, 0.0).unwrap();
        t.grant(&req("a", &[1, 2]), "pa", "L3".into(), 1, 0.0)
            .unwrap();
        assert!(matches!(
            t.grant(&req("a", &[3]), "pa", "L4".into(), 2, 0.0),
            Err(LeaseError::NodeLimit { held: 3, max: 3 })
        ));
        assert!(matches!(
            t.grant(&req("b", &[0]), "pb", "L2".into(), 3, 0.0),
            Err(LeaseError::Busy { .. })
        ));
        // b waits; a gives two back and may not take more than its fair
        // share (5 CABs / 2 nodes = 2) while b waits.
        t.release("L3", "pa", false, 4).unwrap();
        assert!(matches!(
            t.grant(&req("a", &[1, 2]), "pa", "L5".into(), 5, 0.0),
            Err(LeaseError::FairShare { held: 1, share: 2 })
        ));
        t.grant(&req("a", &[1]), "pa", "L6".into(), 6, 0.0).unwrap();
        assert!(matches!(
            t.grant(&req("x", &[]), "px", "L7".into(), 7, 0.0),
            Err(LeaseError::Invalid(_))
        ));
        assert!(matches!(
            t.grant(&req("x", &[9]), "px", "L8".into(), 8, 0.0),
            Err(LeaseError::Invalid(_))
        ));
        assert!(matches!(
            t.grant(&req("x", &[3, 3]), "px", "L9".into(), 9, 0.0),
            Err(LeaseError::Invalid(_))
        ));
    }

    #[test]
    fn different_circuits_and_nodes_share_one_chip_by_cab() {
        let mut t = composed();
        // Node a's rhythm takes chip 0's measured oscillator.
        t.grant(&req("a", &[0]), "pa", "La".into(), 0, 0.0).unwrap();
        // Node b's unmeasured oscillators for parallelism, packed by count
        // onto chip 0 (already in use), CABs 2 and 3.
        let mut parallel = req("b", &[]);
        parallel.count = 2;
        parallel.needs_measured_output = false;
        parallel.kernel = "parallel_oscillator".into();
        let b = t.grant(&parallel, "pb", "Lb".into(), 1, 0.0).unwrap();
        assert_eq!(
            b.slots,
            vec![FpaaSlot { chip: 0, cab: 2 }, FpaaSlot { chip: 0, cab: 3 }]
        );
        // A different circuit in the last CAB, for a third node.
        let mut filter = req("c", &[]);
        filter.slots = vec![FpaaSlot { chip: 0, cab: 4 }];
        filter.circuit = "biquad_filter".into();
        filter.needs_measured_output = false;
        filter.kernel = "synaptic_filter".into();
        t.grant(&filter, "pc", "Lc".into(), 2, 0.0).unwrap();
        assert_eq!(t.in_use(), 4);
        assert!((t.packing_efficiency() - 0.8).abs() < 1e-12);
        assert_eq!(t.cabs_physical(), 8);
        assert_eq!(t.circuits().len(), 4);
        // Wrong circuit, or no such circuit at all: refused.
        let mut wrong = req("d", &[]);
        wrong.slots = vec![FpaaSlot { chip: 0, cab: 4 }];
        assert!(matches!(
            t.grant(&wrong, "pd", "Ld".into(), 3, 0.0),
            Err(LeaseError::Invalid(_))
        ));
        let mut none = req("d", &[]);
        none.count = 1;
        none.circuit = "comparator".into();
        assert!(matches!(
            t.grant(&none, "pd", "Ld2".into(), 4, 0.0),
            Err(LeaseError::NoCircuit(_))
        ));
        // A measured rhythm by count goes to the one free measured CAB.
        let mut rhythm = req("d", &[]);
        rhythm.count = 1;
        let d = t.grant(&rhythm, "pd", "Ld3".into(), 5, 0.0).unwrap();
        assert_eq!(d.slots, vec![slot(1)]);
        assert!((t.packing_efficiency() - 1.0).abs() < 1e-12);
        // The clock band is chip-wide: a holder sharing the chip cannot
        // move it.
        assert!(t.band_allowed("La", 0).is_err());
        assert!(t.band_allowed("Ld3", 1).is_ok());
        // A board that is not usable takes its chips out of packing.
        t.release("Ld3", "pd", false, 6).unwrap();
        t.set_unavailable([(1, "needs a heal".to_string())].into_iter().collect());
        let mut again = req("e", &[]);
        again.count = 1;
        assert!(matches!(
            t.grant(&again, "pe", "Le".into(), 7, 0.0),
            Err(LeaseError::Unavailable(why)) if why.contains("heal")
        ));
        assert!(matches!(
            t.grant(&req("e", &[1]), "pe", "Le2".into(), 8, 0.0),
            Err(LeaseError::Unavailable(_))
        ));
        // Packing restricted to one board's chips.
        t.set_unavailable(BTreeMap::new());
        again.within_chips = Some([0usize].into_iter().collect());
        assert!(matches!(
            t.grant(&again, "pe", "Le3".into(), 9, 0.0),
            Err(LeaseError::NoCircuit(_))
        ));
    }

    #[test]
    fn shared_circuits_serve_compatible_consumers_and_changes_need_agreement() {
        let mut t = composed();
        let a = t
            .grant(&shared("a", &[slot(0)], 8.0), "pa", "La".into(), 0, 0.0)
            .unwrap();
        assert_eq!(a.accept_hz, Some(band_around(8.0, 2.0)));
        assert_eq!(t.propose("La", slot(0), 8.0, None), Ok(true));
        t.set_setpoint(slot(0), 8.0);
        t.record_measurement(slot(0), 8.02, 0.02, 10);
        // b wants 8.1 Hz (the running 8.0 is within its 2 %): joins.
        let mut want = shared("b", &[], 8.1);
        want.count = 1;
        let b = t.grant(&want, "pb", "Lb".into(), 20, 0.0).unwrap();
        assert_eq!(b.slots, vec![slot(0)], "joined, not a new CAB");
        assert_eq!(t.counters.joined_shared, 1);
        let c = &t.circuits()[0];
        assert!(c.shared && c.consumers == 2);
        // A recent measurement serves the second consumer.
        assert_eq!(
            t.reusable_measurement(slot(0), 500),
            Some((8.02, 0.02, 490))
        );
        assert_eq!(t.reusable_measurement(slot(0), 5_000), None, "too old");
        // b moves the circuit to 8.1: inside a's band, agreed.
        assert_eq!(t.propose("Lb", slot(0), 8.1, None), Ok(true));
        t.set_setpoint(slot(0), 8.1);
        assert_eq!(t.circuit_state(slot(0)).setpoint_hz, Some(8.1));
        // a asks for 8.05: inside b's band, agreed.
        assert_eq!(t.propose("La", slot(0), 8.05, None), Ok(true));
        t.set_setpoint(slot(0), 8.05);
        // b wants 12 Hz: a refuses and 8.05 is outside b's new band: split.
        match t.propose("Lb", slot(0), 12.0, None) {
            Err(LeaseError::ShareConflict { alternative, .. }) => {
                assert_eq!(alternative, Some(slot(1)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(t.counters.share_conflicts, 1);
        // b back at 8.2 (within a's band around 8.05): agreed.
        assert_eq!(t.propose("Lb", slot(0), 8.2, None), Ok(true));
        t.set_setpoint(slot(0), 8.2);
        // a now wants 8.5 (accepting 5 %): b, at 8.2 +/- 2 %, refuses, and the
        // running 8.2 is inside a's band, so it is kept.
        assert_eq!(t.propose("La", slot(0), 8.5, Some(5.0)), Ok(false));
        // An incompatible newcomer does not join; it gets the free CAB.
        let mut far = shared("c", &[], 30.0);
        far.count = 1;
        let c = t.grant(&far, "pc", "Lc".into(), 30, 0.0).unwrap();
        assert_eq!(c.slots, vec![slot(1)]);
        // An exclusive request cannot join a shared circuit.
        assert!(matches!(
            t.grant(&req("d", &[0]), "pd", "Ld".into(), 40, 0.0),
            Err(LeaseError::Busy { .. })
        ));
        assert_eq!(t.shared_leases(), 3);
    }

    #[test]
    fn time_division_is_explicit_and_overhead_accounted() {
        let mut tdm = req("a", &[0]);
        tdm.mode = LeaseMode::TimeShared;
        let mut off = composed();
        assert!(matches!(
            off.grant(&tdm, "pa", "L1".into(), 0, 0.0),
            Err(LeaseError::TdmRefused(why)) if why.contains("off")
        ));
        let mut on = LeaseTable::with_cabs(
            composed().cabs().to_vec(),
            LeasePolicy {
                tdm_enabled: true,
                ..LeasePolicy::default()
            },
        );
        assert!(matches!(
            on.grant(&tdm, "pa", "L2".into(), 0, 0.0),
            Err(LeaseError::TdmRefused(why)) if why.contains("no time-division profile")
        ));
        // AMES measured 84-97 % for neuron emulation: refused at a 25 %
        // ceiling.
        tdm.tdm = Some(TdmProfile {
            switch_us: 900.0,
            min_slice_us: 100.0,
        });
        assert!(matches!(
            on.grant(&tdm, "pa", "L3".into(), 0, 0.0),
            Err(LeaseError::TdmRefused(why)) if why.contains("90 %")
        ));
        tdm.tdm = Some(TdmProfile {
            switch_us: 10.0,
            min_slice_us: 990.0,
        });
        assert!(on.grant(&tdm, "pa", "L4".into(), 0, 0.0).is_ok());
    }

    #[test]
    fn emergency_stop_revokes_everything_until_resumed() {
        let mut t = table(2);
        t.grant(&req("a", &[0]), "pa", "La".into(), 0, 0.0).unwrap();
        assert_eq!(t.stop().len(), 1);
        assert!(!t.live("La", 2));
        assert_eq!(
            t.grant(&req("a", &[1]), "pa", "Lb".into(), 2, 0.0),
            Err(LeaseError::Stopped)
        );
        t.resume();
        t.grant(&req("a", &[1]), "pa", "Lc".into(), 3, 0.0).unwrap();
        assert!(t.live("Lc", 4));
        assert_eq!(t.in_use(), 1);
    }
}
