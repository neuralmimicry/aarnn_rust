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
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemandReport {
    pub node_id: String,
    pub host: String,
    /// The brain/network the node runs (`network_id`; `brain_id` accepted).
    #[serde(default, alias = "brain_id", alias = "brain", alias = "network")]
    pub network_id: Option<String>,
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

impl Heartbeat {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.board_id) {
            return Err("board_id must match ^[A-Za-z0-9._-]{1,128}$".into());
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
        Ok(())
    }
}

impl DemandReport {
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
                .any(|(b, ms)| !(valid_id(b) && ms.is_finite() && *ms >= 0.0 && *ms <= 1e6))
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
                            nodes.insert(n.report.node_id.clone(), n);
                        }
                    }
                }
                Ok(_) => eprintln!("ames-web: fleet snapshot schema not supported; starting empty"),
                Err(e) => eprintln!("ames-web: fleet snapshot unreadable ({e}); starting empty"),
            }
        }
        fleet
    }

    pub fn heartbeat(&self, hb: Heartbeat) -> Result<(), FleetError> {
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

    pub fn demand(&self, report: DemandReport) -> Result<(), FleetError> {
        report.validate().map_err(FleetError::Invalid)?;
        let now = now_unix();
        let mut nodes = self.nodes.write().expect("fleet lock");
        if !nodes.contains_key(&report.node_id) {
            nodes.retain(|_, n| now - n.received_unix_s <= PRUNE_AFTER_S);
            if nodes.len() >= MAX_NODES {
                return Err(FleetError::Full("node registry is full"));
            }
        }
        let entry = nodes
            .entry(report.node_id.clone())
            .or_insert_with(|| NodeState {
                report: report.clone(),
                received_unix_s: now,
                first_seen_unix_s: now,
                reports: 0,
            });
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

    fn hb(id: &str) -> Heartbeat {
        Heartbeat {
            board_id: id.into(),
            host: "crowpi2".into(),
            endpoint: "http://192.168.1.81:7980".into(),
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
    fn demand_accepts_brain_id_alias() {
        let r: DemandReport = serde_json::from_str(
            r#"{"node_id":"n1","host":"qc03","brain_id":"b7","layers_total":4,"layers_fpaa_served":1,
                "layers_wanting_fpaa_unserved":2,"kernels_wanted":{"fpaa_rhythm":3,"active_dendrite":2},
                "rtt_ms_to_boards":{"pika-1":4.5},"interval_s":15}"#,
        )
        .unwrap();
        assert_eq!(r.network_id.as_deref(), Some("b7"));
        r.validate().unwrap();
    }
}
