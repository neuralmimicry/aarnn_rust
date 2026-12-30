// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The distributed FPAA hub (contract v1.1): the board registry fed by
//! fpaa-gateway heartbeats and the demand reports of AARNN nodes. State is
//! in memory, with a periodic atomic snapshot (temporary file and rename)
//! so a restart keeps it. A board or node is live while its last report is
//! within three of its own intervals.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{now_unix, valid_id};

pub const MAX_BOARDS: usize = 1024;
pub const MAX_NODES: usize = 4096;
/// Entries silent for longer than this are dropped.
pub const PRUNE_AFTER_S: f64 = 7.0 * 24.0 * 3600.0;
const SNAPSHOT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub lease_id: String,
    pub node_id: String,
    pub chip: u32,
    pub cab: u32,
    pub since_unix_s: f64,
    pub ttl_s: f64,
}

/// A resource map whose values may be `null` (unknown yet): nulls dropped.
fn nullable_number_map<'de, D>(deserializer: D) -> Result<Option<BTreeMap<String, f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<BTreeMap<String, Option<f64>>> = Option::deserialize(deserializer)?;
    Ok(raw.map(|map| {
        map.into_iter()
            .filter_map(|(key, value)| value.map(|v| (key, v)))
            .collect()
    }))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub board_id: String,
    pub host: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub chips: u32,
    pub slots_total: u32,
    #[serde(default)]
    pub slots_in_use: u32,
    #[serde(default)]
    pub leases: Vec<Lease>,
    #[serde(default)]
    pub kernels_available: Vec<String>,
    #[serde(default = "yes")]
    pub healthy: bool,
    #[serde(default)]
    pub needs_heal: bool,
    pub interval_s: f64,
    #[serde(default)]
    pub version: Option<String>,
    /// v1.2: `{cabs, opamps?, cap_banks?, comparators?, io?}`. Gateways
    /// send `null` for resources the routing decode has not exposed yet;
    /// those entries are dropped.
    #[serde(
        default,
        deserialize_with = "nullable_number_map",
        skip_serializing_if = "Option::is_none"
    )]
    pub resources_total: Option<BTreeMap<String, f64>>,
    /// v1.2: same shape as `resources_total`.
    #[serde(
        default,
        deserialize_with = "nullable_number_map",
        skip_serializing_if = "Option::is_none"
    )]
    pub resources_in_use: Option<BTreeMap<String, f64>>,
    /// v1.2: what runs where, `[{chip, cab, kernel, consumers, shared}]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub circuits: Vec<CircuitUse>,
    /// The same information under `consumers` (an array like `circuits`,
    /// or a map circuit -> consumer count or node list); folded into
    /// `circuits` by [`Heartbeat::normalise`]. fpaa-gateway sends the
    /// board's total consumer count here, a number, beside `circuits`.
    #[serde(default, skip_serializing)]
    pub consumers: Option<Value>,
    /// v1.2: 0..1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packing_efficiency: Option<f64>,
    /// v1.2: leases sharing a circuit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_leases: Option<u32>,
}

/// One circuit configured on a board (v1.2), with who uses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitUse {
    #[serde(default)]
    pub chip: u32,
    #[serde(default)]
    pub cab: u32,
    #[serde(default)]
    pub kernel: String,
    /// A consumer count, or the consuming node ids.
    #[serde(default)]
    pub consumers: Value,
    #[serde(default)]
    pub shared: bool,
    /// Optional circuit id (a provenance record id, for example).
    #[serde(default, alias = "circuit_id", skip_serializing_if = "Option::is_none")]
    pub circuit: Option<String>,
}

impl CircuitUse {
    pub fn consumer_count(&self) -> u64 {
        match &self.consumers {
            Value::Number(n) => n.as_u64().unwrap_or(0),
            Value::Array(a) => a.len() as u64,
            _ => 0,
        }
    }

    pub fn consumer_nodes(&self) -> Vec<String> {
        match &self.consumers {
            Value::Array(a) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The label for metrics: the circuit id, else `chipN-cabN-kernel`.
    pub fn label(&self) -> String {
        self.circuit.clone().unwrap_or_else(|| {
            format!(
                "chip{}-cab{}-{}",
                self.chip,
                self.cab,
                if self.kernel.is_empty() {
                    "unknown"
                } else {
                    &self.kernel
                }
            )
        })
    }

    fn validate(&self) -> Result<(), String> {
        if self.chip > 64 || self.cab > 64 {
            return Err("circuits: chip and cab must be small integers".into());
        }
        if !(self.kernel.is_empty() || valid_kernel(&self.kernel)) {
            return Err("circuits: kernel must be a snake_case kernel id".into());
        }
        if let Some(c) = &self.circuit
            && !valid_id(c)
        {
            return Err("circuits: circuit must match ^[A-Za-z0-9._-]{1,128}$".into());
        }
        let ok = match &self.consumers {
            Value::Null => true,
            Value::Number(n) => n.as_u64().is_some_and(|v| v <= 1_000_000),
            Value::Array(a) => {
                a.len() <= 1024 && a.iter().all(|v| v.as_str().is_some_and(valid_id))
            }
            _ => false,
        };
        if !ok {
            return Err("circuits: consumers must be a count or a list of node ids".into());
        }
        Ok(())
    }
}

fn yes() -> bool {
    true
}

/// `chip<N>-cab<N>-<kernel>` -> (chip, cab, kernel).
fn parse_label(label: &str) -> Option<(u32, u32, String)> {
    let rest = label.strip_prefix("chip")?;
    let (chip, rest) = rest.split_once("-cab")?;
    let (cab, kernel) = rest.split_once('-')?;
    let kernel = kernel.to_string();
    valid_kernel(&kernel).then_some(())?;
    Some((chip.parse().ok()?, cab.parse().ok()?, kernel))
}

fn resources_ok(r: &Option<BTreeMap<String, f64>>) -> bool {
    r.as_ref().is_none_or(|m| {
        m.len() <= 16
            && m.iter()
                .all(|(k, v)| valid_kernel(k) && v.is_finite() && (0.0..=1e6).contains(v))
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemandReport {
    pub node_id: String,
    pub host: String,
    /// The brain/network the node runs (`network_id`; `brain_id`, `brain`
    /// or `network` fill it when it is absent, see [`DemandReport::normalise`]).
    /// Separate fields, not serde aliases: aarnn nodes send both `brain_id`
    /// and `network_id`, and two aliases of one field are a duplicate-field
    /// error (the hub answered 400 to every node report).
    #[serde(default)]
    pub network_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub brain_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub brain: Option<String>,
    #[serde(default, skip_serializing)]
    pub network: Option<String>,
    #[serde(default)]
    pub layers_total: u32,
    #[serde(default)]
    pub layers_fpaa_served: u32,
    #[serde(default)]
    pub layers_wanting_fpaa_unserved: u32,
    /// kernel -> instances wanted, including kernels not available yet.
    #[serde(default)]
    pub kernels_wanted: BTreeMap<String, u32>,
    /// Optional: kernel -> instances served by hardware (extension; when
    /// absent, `layers_fpaa_served` counts as `fpaa_rhythm` instances).
    #[serde(default)]
    pub kernels_served: BTreeMap<String, u32>,
    #[serde(default)]
    pub rtt_ms_to_boards: BTreeMap<String, f64>,
    pub interval_s: f64,
}

impl DemandReport {
    /// The registry key: one entry per node and network. A node process
    /// that steps several networks reports each under the same node id, so
    /// keying by node alone let each network's report replace the others'.
    /// Both parts are validated ids, which never contain `/`.
    pub fn key(&self) -> String {
        format!(
            "{}/{}",
            self.node_id,
            self.network_id.as_deref().unwrap_or("")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardState {
    pub heartbeat: Heartbeat,
    pub received_unix_s: f64,
    pub first_seen_unix_s: f64,
    pub heartbeats: u64,
    /// Heartbeats that reported the board unhealthy or needing a heal.
    #[serde(default)]
    pub unhealthy_heartbeats: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeState {
    pub report: DemandReport,
    pub received_unix_s: f64,
    pub first_seen_unix_s: f64,
    pub reports: u64,
    /// Since when the node has continuously reported unmet FPAA demand.
    #[serde(default)]
    pub unmet_since_unix_s: Option<f64>,
}

pub fn live(received: f64, interval: f64, now: f64) -> bool {
    now - received <= 3.0 * interval.max(1.0)
}

fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

pub fn valid_kernel(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 64
        && k.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn interval_ok(v: f64) -> bool {
    v.is_finite() && (1.0..=3600.0).contains(&v)
}

/// Board ids are `host:index` (fpaa-gateway): the circuit-id rule plus `:`.
/// They are map keys in the registry, never file names.
pub fn valid_board_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

impl Heartbeat {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_board_id(&self.board_id) {
            return Err("board_id must match ^[A-Za-z0-9._:-]{1,128}$".into());
        }
        if !valid_host(&self.host) {
            return Err("host must be a host name (letters, digits, . - _ :)".into());
        }
        if self.endpoint.len() > 512 || self.endpoint.chars().any(|c| !('!'..='~').contains(&c)) {
            return Err("endpoint: at most 512 printable characters, no spaces".into());
        }
        if self.chips > 64 || self.slots_total > 4096 || self.slots_in_use > self.slots_total {
            return Err("chips <= 64, slots_total <= 4096, slots_in_use <= slots_total".into());
        }
        if self.leases.len() > 4096 {
            return Err("at most 4096 leases".into());
        }
        for l in &self.leases {
            if !valid_id(&l.lease_id) || !valid_id(&l.node_id) {
                return Err("lease_id and node_id must match ^[A-Za-z0-9._-]{1,128}$".into());
            }
            if l.chip > 64 || l.cab > 64 {
                return Err("lease chip and cab must be small integers".into());
            }
            if !(l.since_unix_s.is_finite() && l.ttl_s.is_finite() && l.ttl_s >= 0.0) {
                return Err("lease since_unix_s and ttl_s must be finite".into());
            }
        }
        if self.kernels_available.len() > 64
            || !self.kernels_available.iter().all(|k| valid_kernel(k))
        {
            return Err("kernels_available: at most 64 snake_case kernel ids".into());
        }
        if !interval_ok(self.interval_s) {
            return Err("interval_s must be within 1..3600".into());
        }
        if let Some(v) = &self.version
            && (v.len() > 64 || v.chars().any(|c| !(' '..='~').contains(&c)))
        {
            return Err("version: at most 64 printable characters".into());
        }
        if !resources_ok(&self.resources_total) || !resources_ok(&self.resources_in_use) {
            return Err(
                "resources_total/resources_in_use: at most 16 snake_case keys with 0..1e6 values"
                    .into(),
            );
        }
        if let (Some(t), Some(u)) = (&self.resources_total, &self.resources_in_use)
            && u.iter().any(|(k, v)| t.get(k).is_some_and(|tv| v > tv))
        {
            return Err("resources_in_use exceeds resources_total".into());
        }
        if self.circuits.len() > 1024 {
            return Err("at most 1024 circuits".into());
        }
        for c in &self.circuits {
            c.validate()?;
        }
        if let Some(e) = self.packing_efficiency
            && !(e.is_finite() && (0.0..=1.0).contains(&e))
        {
            return Err("packing_efficiency must be within 0..1".into());
        }
        if self.shared_leases.is_some_and(|n| n > 1_000_000) {
            return Err("shared_leases must be <= 1000000".into());
        }
        Ok(())
    }

    /// Fold an optional `consumers` field into `circuits`: an array of
    /// circuit objects, or a map from circuit id to a consumer count or a
    /// list of node ids. A bare count (fpaa-gateway's board total) adds
    /// nothing `circuits` does not already say.
    pub fn normalise(&mut self) -> Result<(), String> {
        let Some(c) = self.consumers.take() else {
            return Ok(());
        };
        match c {
            Value::Null => {}
            Value::Number(n) => {
                if n.as_u64().is_none_or(|n| n > 1_000_000) {
                    return Err("consumers: a count must be an integer 0..1000000".into());
                }
            }
            Value::Array(items) if self.circuits.is_empty() => {
                self.circuits = serde_json::from_value(Value::Array(items))
                    .map_err(|e| format!("consumers: {e}"))?;
            }
            Value::Array(_) => {}
            Value::Object(map) => {
                if map.len() > 1024 {
                    return Err("consumers: at most 1024 circuits".into());
                }
                for (circuit, v) in map {
                    if let Some(existing) = self.circuits.iter_mut().find(|u| {
                        u.circuit.as_deref() == Some(circuit.as_str()) || u.label() == circuit
                    }) {
                        existing.consumers = v;
                    } else {
                        // `chip<N>-cab<N>-<kernel>` keys say where and what.
                        let parsed = parse_label(&circuit);
                        self.circuits.push(CircuitUse {
                            chip: parsed.as_ref().map_or(0, |p| p.0),
                            cab: parsed.as_ref().map_or(0, |p| p.1),
                            kernel: parsed.map(|p| p.2).unwrap_or_default(),
                            consumers: v,
                            shared: false,
                            circuit: Some(circuit),
                        });
                    }
                }
            }
            _ => return Err("consumers must be an array or an object".into()),
        }
        Ok(())
    }

    /// Packing efficiency: as reported, else CABs in use over CABs, else
    /// slots in use over slots. With the source of the number.
    pub fn efficiency(&self) -> (f64, &'static str) {
        if let Some(e) = self.packing_efficiency {
            return (e, "reported");
        }
        if let (Some(t), Some(u)) = (&self.resources_total, &self.resources_in_use)
            && let (Some(t), Some(u)) = (t.get("cabs"), u.get("cabs"))
            && *t > 0.0
        {
            return ((u / t).clamp(0.0, 1.0), "cabs");
        }
        if self.slots_total > 0 {
            return (
                f64::from(self.slots_in_use) / f64::from(self.slots_total),
                "slots",
            );
        }
        (1.0, "no capacity reported")
    }
}

impl DemandReport {
    /// Fold the accepted synonyms into `network_id` (it wins when both are
    /// given) and drop them.
    pub fn normalise(&mut self) {
        let synonyms = [self.brain_id.take(), self.brain.take(), self.network.take()];
        if self.network_id.is_none() {
            self.network_id = synonyms.into_iter().flatten().next();
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.node_id) {
            return Err("node_id must match ^[A-Za-z0-9._-]{1,128}$".into());
        }
        if !valid_host(&self.host) {
            return Err("host must be a host name (letters, digits, . - _ :)".into());
        }
        if let Some(n) = &self.network_id
            && !valid_id(n)
        {
            return Err("network_id must match ^[A-Za-z0-9._-]{1,128}$".into());
        }
        const MAX: u32 = 1_000_000;
        if self.layers_total > MAX
            || self.layers_fpaa_served > MAX
            || self.layers_wanting_fpaa_unserved > MAX
        {
            return Err("layer counts must be <= 1000000".into());
        }
        for (name, map) in [
            ("kernels_wanted", &self.kernels_wanted),
            ("kernels_served", &self.kernels_served),
        ] {
            if map.len() > 64 || map.iter().any(|(k, n)| !valid_kernel(k) || *n > MAX) {
                return Err(format!(
                    "{name}: at most 64 snake_case kernel ids with counts <= 1000000"
                ));
            }
        }
        if self.rtt_ms_to_boards.len() > 256
            || self
                .rtt_ms_to_boards
                .iter()
                .any(|(b, ms)| !(valid_board_id(b) && ms.is_finite() && *ms >= 0.0 && *ms <= 1e6))
        {
            return Err("rtt_ms_to_boards: at most 256 board ids with 0..1e6 ms".into());
        }
        if !interval_ok(self.interval_s) {
            return Err("interval_s must be within 1..3600".into());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum FleetError {
    Invalid(String),
    Full(&'static str),
}

#[derive(Default, Serialize, Deserialize)]
struct Snapshot {
    schema: u32,
    saved_unix_s: f64,
    boards: Vec<BoardState>,
    nodes: Vec<NodeState>,
}

pub struct Fleet {
    boards: RwLock<BTreeMap<String, BoardState>>,
    nodes: RwLock<BTreeMap<String, NodeState>>,
    dirty: AtomicBool,
    path: Option<PathBuf>,
}

impl Fleet {
    /// Load the snapshot at `path` when there is one.
    pub fn new(path: Option<PathBuf>) -> Self {
        let fleet = Self {
            boards: RwLock::new(BTreeMap::new()),
            nodes: RwLock::new(BTreeMap::new()),
            dirty: AtomicBool::new(false),
            path,
        };
        if let Some(p) = &fleet.path
            && let Ok(bytes) = std::fs::read(p)
        {
            match serde_json::from_slice::<Snapshot>(&bytes) {
                Ok(s) if s.schema == SNAPSHOT_SCHEMA => {
                    let mut boards = fleet.boards.write().expect("fleet lock");
                    for b in s.boards.into_iter().take(MAX_BOARDS) {
                        if b.heartbeat.validate().is_ok() {
                            boards.insert(b.heartbeat.board_id.clone(), b);
                        }
                    }
                    drop(boards);
                    let mut nodes = fleet.nodes.write().expect("fleet lock");
                    for n in s.nodes.into_iter().take(MAX_NODES) {
                        if n.report.validate().is_ok() {
                            nodes.insert(n.report.key(), n);
                        }
                    }
                }
                Ok(_) => eprintln!("ames-web: fleet snapshot schema not supported; starting empty"),
                Err(e) => eprintln!("ames-web: fleet snapshot unreadable ({e}); starting empty"),
            }
        }
        fleet
    }

    pub fn heartbeat(&self, mut hb: Heartbeat) -> Result<(), FleetError> {
        hb.normalise().map_err(FleetError::Invalid)?;
        hb.validate().map_err(FleetError::Invalid)?;
        let now = now_unix();
        let mut boards = self.boards.write().expect("fleet lock");
        if !boards.contains_key(&hb.board_id) {
            boards.retain(|_, b| now - b.received_unix_s <= PRUNE_AFTER_S);
            if boards.len() >= MAX_BOARDS {
                return Err(FleetError::Full("board registry is full"));
            }
        }
        let entry = boards
            .entry(hb.board_id.clone())
            .or_insert_with(|| BoardState {
                heartbeat: hb.clone(),
                received_unix_s: now,
                first_seen_unix_s: now,
                heartbeats: 0,
                unhealthy_heartbeats: 0,
            });
        if !hb.healthy || hb.needs_heal {
            entry.unhealthy_heartbeats += 1;
        }
        entry.heartbeat = hb;
        entry.received_unix_s = now;
        entry.heartbeats += 1;
        self.dirty.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn demand(&self, mut report: DemandReport) -> Result<(), FleetError> {
        report.normalise();
        report.validate().map_err(FleetError::Invalid)?;
        let now = now_unix();
        let mut nodes = self.nodes.write().expect("fleet lock");
        let key = report.key();
        if !nodes.contains_key(&key) {
            nodes.retain(|_, n| now - n.received_unix_s <= PRUNE_AFTER_S);
            if nodes.len() >= MAX_NODES {
                return Err(FleetError::Full("node registry is full"));
            }
        }
        let entry = nodes.entry(key).or_insert_with(|| NodeState {
            report: report.clone(),
            received_unix_s: now,
            first_seen_unix_s: now,
            reports: 0,
            unmet_since_unix_s: None,
        });
        entry.unmet_since_unix_s = if report.layers_wanting_fpaa_unserved > 0 {
            Some(entry.unmet_since_unix_s.unwrap_or(now))
        } else {
            None
        };
        entry.report = report;
        entry.received_unix_s = now;
        entry.reports += 1;
        self.dirty.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn boards(&self) -> Vec<BoardState> {
        self.boards
            .read()
            .expect("fleet lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn nodes(&self) -> Vec<NodeState> {
        self.nodes
            .read()
            .expect("fleet lock")
            .values()
            .cloned()
            .collect()
    }

    /// Write the snapshot when something changed (blocking; atomic).
    pub fn save_if_dirty(&self) -> std::io::Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return Ok(false);
        }
        let snap = Snapshot {
            schema: SNAPSHOT_SCHEMA,
            saved_unix_s: now_unix(),
            boards: self.boards(),
            nodes: self.nodes(),
        };
        let result = (|| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&snap)?)?;
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            self.dirty.store(true, Ordering::Relaxed);
        }
        result.map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_heartbeat_with_null_resources_parses() {
        // The shape fpaa-gateway 0.1.0 sends (crates/aarnn-fpaa-orchestrator
        // gateway.rs): undecoded resources are null.
        let hb: Heartbeat = serde_json::from_value(serde_json::json!({
            "board_id": "pika-host:0", "host": "pika-host", "endpoint": "http://192.0.2.81:7980",
            "chips": 4, "slots_total": 4, "slots_in_use": 0, "leases": [],
            "kernels_available": ["fpaa_rhythm"], "healthy": true, "needs_heal": false,
            "interval_s": 10.0, "version": "0.1.0",
            "resources_total": {"cabs": 4, "opamps": null, "cap_banks": null, "comparators": null, "io": null},
            "resources_in_use": {"cabs": 0, "opamps": null, "cap_banks": null, "comparators": null, "io": null},
            "circuits": [], "consumers": 0, "packing_efficiency": 0.0, "shared_leases": 0,
            "stack_index": 0, "stack_positions_used": 1, "stack_positions_max": 8,
            "gateway_id": "pika-host", "cabs_physical": 16, "physical_utilisation": 0.0,
            "waiting_nodes": 0, "gateway_refused_capacity_total": 0, "hardware": true,
            "reach_hz": [1.0, 100.0], "auth_mode": "service_access", "stopped": false,
            "tdm_enabled": false
        }))
        .expect("the gateway's heartbeat parses");
        let total = hb.resources_total.as_ref().unwrap();
        assert_eq!(total.get("cabs"), Some(&4.0));
        assert!(
            !total.contains_key("opamps"),
            "unknown resources are dropped"
        );
        let fleet = Fleet::new(None);
        fleet.heartbeat(hb).expect("and is accepted");
    }

    #[test]
    fn consumer_count_must_be_a_small_integer() {
        for (count, ok) in [
            (serde_json::json!(3), true),
            (serde_json::json!(-1), false),
            (serde_json::json!(1.5), false),
        ] {
            let mut b = hb("pika-host:0");
            b.consumers = Some(count.clone());
            assert_eq!(b.normalise().is_ok(), ok, "consumers = {count}");
        }
    }

    /// The contract test: what the real fpaa-gateway code sends, not a
    /// hand-written copy of it, is accepted. Two simulated boards, so the
    /// stacked `host:index` ids are covered too.
    #[test]
    fn real_gateway_heartbeats_are_accepted() {
        use aarnn_fpaa_orchestrator::gateway::{self, Backend, GatewayConfig, HubConfig};
        let mut cfg = GatewayConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            backend: Backend::Simulated { seed: 7, boards: 2 },
            host: "pika-host".into(),
            hub: Some(HubConfig {
                url: "http://127.0.0.1:9".into(),
                token_file: None,
                interval: std::time::Duration::from_secs(10),
            }),
            ..GatewayConfig::default()
        };
        cfg.auth.mode = "off".into();
        let st = gateway::build(cfg, "http://127.0.0.1:7980".into()).expect("simulated gateway");
        let bodies = st.heartbeat_bodies();
        assert_eq!(bodies.len(), 2);
        let fleet = Fleet::new(None);
        for body in bodies {
            let hb: Heartbeat = serde_json::from_value(body.clone())
                .unwrap_or_else(|e| panic!("parse {body}: {e}"));
            fleet
                .heartbeat(hb)
                .unwrap_or_else(|e| panic!("accept {body}: {e:?}"));
        }
        assert_eq!(fleet.boards().len(), 2);
    }

    fn hb(id: &str) -> Heartbeat {
        Heartbeat {
            board_id: id.into(),
            host: "pika-host".into(),
            endpoint: "http://192.0.2.81:7980".into(),
            chips: 4,
            slots_total: 4,
            slots_in_use: 1,
            leases: vec![Lease {
                lease_id: "l1".into(),
                node_id: "n1".into(),
                chip: 0,
                cab: 1,
                since_unix_s: 1.0,
                ttl_s: 30.0,
            }],
            kernels_available: vec!["fpaa_rhythm".into()],
            healthy: true,
            needs_heal: false,
            interval_s: 10.0,
            version: Some("0.1.0".into()),
            resources_total: None,
            resources_in_use: None,
            circuits: Vec::new(),
            consumers: None,
            packing_efficiency: None,
            shared_leases: None,
        }
    }

    #[test]
    fn registry_validates_and_persists() {
        let dir = std::env::temp_dir().join(format!("ames-fleet-{}", std::process::id()));
        let path = dir.join("fleet.json");
        let fleet = Fleet::new(Some(path.clone()));
        fleet.heartbeat(hb("pika-1")).unwrap();
        let mut bad = hb("../x");
        assert!(matches!(
            fleet.heartbeat(bad.clone()),
            Err(FleetError::Invalid(_))
        ));
        bad.board_id = "ok".into();
        bad.slots_in_use = 9;
        assert!(fleet.heartbeat(bad).is_err());
        assert!(fleet.save_if_dirty().unwrap());
        assert!(!fleet.save_if_dirty().unwrap());
        let again = Fleet::new(Some(path));
        assert_eq!(again.boards().len(), 1);
        assert!(live(again.boards()[0].received_unix_s, 10.0, now_unix()));
        assert!(!live(0.0, 10.0, 31.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn packing_fields_and_consumer_shapes() {
        let mut h: Heartbeat = serde_json::from_value(serde_json::json!({
            "board_id": "b", "host": "h", "slots_total": 4, "slots_in_use": 2, "interval_s": 10,
            "resources_total": {"cabs": 16, "opamps": 32}, "resources_in_use": {"cabs": 12},
            "consumers": {"osc-1": ["n1", "n2"], "chip0-cab2-fpaa_rhythm": 3},
            "shared_leases": 2
        }))
        .unwrap();
        h.normalise().unwrap();
        h.validate().unwrap();
        assert_eq!(h.circuits.len(), 2);
        assert_eq!(
            h.circuits
                .iter()
                .map(CircuitUse::consumer_count)
                .sum::<u64>(),
            5
        );
        assert_eq!(h.efficiency(), (0.75, "cabs"));
        let parsed = h.circuits.iter().find(|c| c.consumer_count() == 3).unwrap();
        assert_eq!(
            (parsed.chip, parsed.cab, parsed.kernel.as_str()),
            (0, 2, "fpaa_rhythm")
        );
        h.packing_efficiency = Some(0.9);
        assert_eq!(h.efficiency(), (0.9, "reported"));
        h.packing_efficiency = Some(1.5);
        assert!(h.validate().is_err());
        let mut h2: Heartbeat = serde_json::from_value(serde_json::json!({
            "board_id": "b", "host": "h", "slots_total": 4, "interval_s": 10,
            "circuits": [{"chip": 0, "cab": 1, "kernel": "fpaa_rhythm", "consumers": ["n1"], "shared": true}],
            "resources_total": {"cabs": 4}, "resources_in_use": {"cabs": 5}
        }))
        .unwrap();
        h2.normalise().unwrap();
        assert!(h2.validate().is_err(), "in use above total");
        h2.resources_in_use = None;
        h2.validate().unwrap();
        assert_eq!(h2.circuits[0].label(), "chip0-cab1-fpaa_rhythm");
        assert_eq!(h2.efficiency(), (0.0, "slots"));
    }

    #[test]
    fn demand_accepts_brain_id_alias() {
        let mut r: DemandReport = serde_json::from_str(
            r#"{"node_id":"n1","host":"cpu-d","brain_id":"b7","layers_total":4,"layers_fpaa_served":1,
                "layers_wanting_fpaa_unserved":2,"kernels_wanted":{"fpaa_rhythm":3,"active_dendrite":2},
                "rtt_ms_to_boards":{"pika-1":4.5},"interval_s":15}"#,
        )
        .unwrap();
        r.normalise();
        assert_eq!(r.network_id.as_deref(), Some("b7"));
        r.validate().unwrap();
        // Both names at once (what aarnn nodes send) parse; network_id wins.
        let mut both: DemandReport = serde_json::from_str(
            r#"{"node_id":"n1","host":"cpu-d","brain_id":"b7","network_id":"n9","interval_s":15}"#,
        )
        .unwrap();
        both.normalise();
        assert_eq!(both.network_id.as_deref(), Some("n9"));
        assert!(both.brain_id.is_none());
    }

    /// The contract test for demand: the body the real node code builds
    /// (aarnn-fpaa-orchestrator demand::report_body) is accepted.
    #[test]
    fn real_node_demand_reports_are_accepted() {
        use aarnn_fpaa_orchestrator::DemandSnapshot;
        use aarnn_fpaa_orchestrator::board::BoardLink;
        use aarnn_fpaa_orchestrator::catalogue::{Catalogue, HardwareShare};
        use aarnn_fpaa_orchestrator::demand::{DemandReportConfig, report_body};
        let cfg = DemandReportConfig {
            hub_url: "http://127.0.0.1:9".into(),
            token_file: None,
            node_id: "lease-verify-cpu-e".into(),
            host: "cpu-e".into(),
            brain_id: "default".into(),
            interval_s: 30.0,
            software_kernel_instances: [("short_term_plasticity".to_string(), 3)].into(),
        };
        // A pool node: one remote gateway board (a stacked host:index id).
        let mut snap = DemandSnapshot {
            tick: 1000,
            layers_total: 3,
            layers_fpaa_served: 2,
            layers_wanting_fpaa_unserved: 1,
            ..DemandSnapshot::default()
        };
        snap.kernels_wanted.insert("fpaa_rhythm".into(), 3);
        snap.hardware_share
            .insert("fpaa_rhythm".into(), HardwareShare::new(2, 3));
        snap.links.push(BoardLink {
            board_id: "pika-host:0".into(),
            host: "pika-host".into(),
            endpoint: Some("http://192.0.2.81:7980".into()),
            same_host: false,
            rtt_ms: Some(5.4),
            usable: true,
            hardware: true,
            slots: 4,
        });
        let body = report_body(&cfg, &snap, &Catalogue::builtin(1.0, (0.5, 120.0)));
        let report: DemandReport =
            serde_json::from_value(body.clone()).unwrap_or_else(|e| panic!("parse {body}: {e}"));
        let fleet = Fleet::new(None);
        fleet
            .demand(report)
            .unwrap_or_else(|e| panic!("accept {body}: {e:?}"));
        let nodes = fleet.nodes();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].report.network_id.as_deref(), Some("default"));
    }
}
