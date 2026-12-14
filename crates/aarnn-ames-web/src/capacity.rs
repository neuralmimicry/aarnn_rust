// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The FPAA capacity summary the estate recommender reads: slots, unmet
//! demand, unavailable kernels, PCB candidates, alternative circuits, BOM
//! costs, the per-host and per-node view of the distributed fleet, the
//! hardware-migration share per kernel, and recommendations that say what
//! to do and where.
//!
//! Sources, in order of preference: live board heartbeats and node demand
//! reports (contract v1.1); otherwise the newest orchestrator decision log
//! (a historical run) with the configured slot count. The source of every
//! number is reported.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aarnn_fpaa_orchestrator::catalogue::{Catalogue, KernelStatus, Substrate as KernelSubstrate};
use aarnn_fpaa_orchestrator::circuit::Substrate;
use aarnn_fpaa_orchestrator::working::{self, Use};
use serde::Serialize;
use serde_json::{Value, json};

use crate::experiments::{DecisionSummary, record_context_key};
use crate::fleet::{BoardState, NodeState, live};
use crate::store::{CircuitEntry, substrate_name};

#[derive(Debug, Clone)]
pub struct CapacityConfig {
    /// Slots assumed for a board known only from a decision log.
    pub fallback_slots: u32,
    /// Boards further from a node than this (ms) do not count as reachable
    /// for it.
    pub rtt_threshold_ms: f64,
    /// A board is fully exploited (packing and sharing exhausted) at or
    /// above this packing efficiency.
    pub pack_threshold: f64,
    /// Unmet demand must persist this long before a board is recommended.
    pub unmet_window_s: f64,
}

impl Default for CapacityConfig {
    fn default() -> Self {
        Self {
            fallback_slots: 4,
            rtt_threshold_ms: 5.0,
            pack_threshold: 0.85,
            unmet_window_s: 120.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoardSlots {
    pub board: String,
    pub host: String,
    pub slots_total: u32,
    pub slots_in_use: u32,
    pub up: bool,
    pub source: &'static str,
    /// 0..1 (v1.2): reported, else CABs in use / CABs, else slots.
    pub packing_efficiency: f64,
    pub efficiency_source: &'static str,
    pub circuits: usize,
    pub consumers: u64,
    pub shared_leases: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    /// `add_fpaa_board`, `pack_or_share`, `dedicated_pcb`,
    /// `decode_or_build_kernel` or `alternative_circuit`.
    pub kind: &'static str,
    /// A host for `add_fpaa_board` and `dedicated_pcb` (comma separated
    /// when several), the kernel id for `decode_or_build_kernel`, the
    /// context for `alternative_circuit`.
    #[serde(rename = "where")]
    pub where_: String,
    pub why: String,
    pub evidence: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Capacity {
    pub generated_unix_s: f64,
    pub slots: Value,
    pub boards: Vec<BoardSlots>,
    pub demand_unmet: u64,
    pub demand_unmet_source: &'static str,
    /// (node, host, layers unserved) for the metric.
    #[serde(skip)]
    pub demand_unmet_by_node: Vec<(String, String, u64)>,
    pub kernels_unavailable: Vec<Value>,
    pub board_errors_total: u64,
    pub circuits: BTreeMap<&'static str, usize>,
    pub pcb_candidates: Vec<Value>,
    pub alternative_circuits: Vec<Value>,
    pub bom_cost_gbp: BTreeMap<String, f64>,
    pub by_host: Vec<Value>,
    pub by_node: Vec<Value>,
    pub migration: Vec<Value>,
    pub recommendations: Vec<Recommendation>,
    /// (node, board, ms) for the metric.
    #[serde(skip)]
    pub rtt: Vec<(String, String, f64)>,
    /// (kernel, host, instances wanted) for the metric.
    #[serde(skip)]
    pub kernel_demand: Vec<(String, String, u64)>,
    /// v1.2: what runs on each board's CABs and who uses it.
    pub circuits_in_use: Vec<Value>,
    /// (board, circuit, consumers) for the metric.
    #[serde(skip)]
    pub circuit_consumers: Vec<(String, String, u64)>,
    pub packing_threshold: f64,
    pub notes: Vec<String>,
}

fn reference(e: &CircuitEntry) -> Option<f64> {
    e.record
        .evidence
        .previous_best
        .or(e.record.evidence.baseline_reward)
}

/// Kernels the catalogue marks unavailable, with the reason.
pub fn catalogue_unavailable() -> BTreeMap<String, String> {
    Catalogue::builtin(3.5, (0.5, 100.0))
        .kernels
        .into_iter()
        .filter_map(|k| match k.status {
            KernelStatus::Unavailable { reason } => Some((k.id.id().to_string(), reason)),
            _ => None,
        })
        .collect()
}

/// Kernels that run on FPAA hardware in the catalogue (the migration
/// targets).
pub fn hardware_kernels() -> Vec<String> {
    Catalogue::builtin(3.5, (0.5, 100.0))
        .kernels
        .into_iter()
        .filter(|k| k.substrate == KernelSubstrate::Fpaa)
        .map(|k| k.id.id().to_string())
        .collect()
}

pub fn compute(
    circuits: &[Arc<CircuitEntry>],
    decisions: &[Arc<DecisionSummary>],
    boards: &[BoardState],
    nodes: &[NodeState],
    cfg: &CapacityConfig,
    now: f64,
) -> Capacity {
    let mut notes = Vec::new();
    let live_boards: Vec<&BoardState> = boards
        .iter()
        .filter(|b| live(b.received_unix_s, b.heartbeat.interval_s, now))
        .collect();
    let live_nodes: Vec<&NodeState> = nodes
        .iter()
        .filter(|n| live(n.received_unix_s, n.report.interval_s, now))
        .collect();
    // Newest decision log (by last tick, then name) for the fallback view.
    let newest_log = decisions
        .iter()
        .max_by(|a, b| a.stamp.1.cmp(&b.stamp.1).then(a.name.cmp(&b.name)));

    // ---- slots
    let mut board_slots: Vec<BoardSlots> = Vec::new();
    let slots_source;
    if !boards.is_empty() {
        slots_source = "registry";
        for b in boards {
            let up = live(b.received_unix_s, b.heartbeat.interval_s, now);
            let (eff, src) = b.heartbeat.efficiency();
            board_slots.push(BoardSlots {
                board: b.heartbeat.board_id.clone(),
                host: b.heartbeat.host.clone(),
                slots_total: b.heartbeat.slots_total,
                slots_in_use: b.heartbeat.slots_in_use,
                up: up && b.heartbeat.healthy,
                source: "registry",
                packing_efficiency: eff,
                efficiency_source: src,
                circuits: b.heartbeat.circuits.len(),
                consumers: b
                    .heartbeat
                    .circuits
                    .iter()
                    .map(|c| c.consumer_count())
                    .sum(),
                shared_leases: b.heartbeat.shared_leases,
            });
        }
    } else if let Some(log) = newest_log.filter(|l| l.board.is_some()) {
        slots_source = "decision_log";
        board_slots.push(BoardSlots {
            board: "decision-log".into(),
            host: "unknown".into(),
            slots_total: cfg.fallback_slots,
            slots_in_use: log.slots_in_use.len() as u32,
            up: log
                .board
                .as_deref()
                .is_some_and(|b| b.trim_end().ends_with("usable")),
            source: "decision_log",
            packing_efficiency: if cfg.fallback_slots > 0 {
                (log.slots_in_use.len() as f64 / f64::from(cfg.fallback_slots)).min(1.0)
            } else {
                1.0
            },
            efficiency_source: "slots",
            circuits: log.slots_in_use.len(),
            consumers: log.slots_in_use.len() as u64,
            shared_leases: None,
        });
        notes.push(format!(
            "No board heartbeats: slots come from decision log '{}' (end of that run) and \
             AMES_FPAA_SLOTS={} (Pi.Ka: four AN231E04 chips, one oscillator CAB each).",
            log.name, cfg.fallback_slots
        ));
    } else {
        slots_source = "none";
        notes.push("No board heartbeats and no decision logs: FPAA slots unknown.".into());
    }
    let counted: Vec<&BoardSlots> = board_slots
        .iter()
        .filter(|b| b.source != "registry" || b.up)
        .collect();
    let slots_total: u32 = counted.iter().map(|b| b.slots_total).sum();
    let slots_in_use: u32 = counted.iter().map(|b| b.slots_in_use).sum();

    // ---- demand
    let mut demand_unmet_by_node = Vec::new();
    let demand_source;
    if !nodes.is_empty() {
        demand_source = "node_reports";
        // One report per node and network; the metric is per node.
        let mut per_node: BTreeMap<(String, String), u64> = BTreeMap::new();
        for n in &live_nodes {
            *per_node
                .entry((n.report.node_id.clone(), n.report.host.clone()))
                .or_default() += u64::from(n.report.layers_wanting_fpaa_unserved);
        }
        demand_unmet_by_node.extend(
            per_node
                .into_iter()
                .map(|((node, host), n)| (node, host, n)),
        );
    } else if !decisions.is_empty() {
        demand_source = "decision_logs";
        for log in decisions {
            let unmet = log
                .layers
                .values()
                .filter(|l| l.fpaa_wanted_no_slot)
                .count() as u64;
            demand_unmet_by_node.push((
                format!("decision-log:{}", log.name),
                "unknown".into(),
                unmet,
            ));
        }
    } else {
        demand_source = "none";
    }
    let demand_unmet: u64 = demand_unmet_by_node.iter().map(|d| d.2).sum();

    // ---- kernels
    let offered: BTreeSet<String> = live_boards
        .iter()
        .flat_map(|b| b.heartbeat.kernels_available.iter().cloned())
        .collect();
    let mut unavailable: BTreeMap<String, (String, &'static str)> = catalogue_unavailable()
        .into_iter()
        .map(|(k, r)| (k, (r, "catalogue")))
        .collect();
    for log in decisions {
        for (k, r) in &log.kernels_unavailable {
            unavailable
                .entry(k.clone())
                .or_insert_with(|| (r.clone(), "decision_log"));
        }
    }
    unavailable.retain(|k, _| !offered.contains(k));
    let mut wanted: BTreeMap<String, u64> = BTreeMap::new();
    let mut served: BTreeMap<String, u64> = BTreeMap::new();
    let mut kernel_demand_host: BTreeMap<(String, String), u64> = BTreeMap::new();
    for n in &live_nodes {
        for (k, c) in &n.report.kernels_wanted {
            *wanted.entry(k.clone()).or_default() += u64::from(*c);
            *kernel_demand_host
                .entry((k.clone(), n.report.host.clone()))
                .or_default() += u64::from(*c);
        }
        if n.report.kernels_served.is_empty() {
            *served.entry("fpaa_rhythm".into()).or_default() +=
                u64::from(n.report.layers_fpaa_served);
        } else {
            for (k, c) in &n.report.kernels_served {
                *served.entry(k.clone()).or_default() += u64::from(*c);
            }
        }
    }
    let kernels_unavailable: Vec<Value> = unavailable
        .iter()
        .map(|(k, (reason, source))| {
            json!({"kernel": k, "reason": reason, "source": source, "wanted": wanted.get(k).copied().unwrap_or(0)})
        })
        .collect();

    // ---- migration (hardware share per kernel)
    let mut migration = Vec::new();
    let mut kernels: BTreeSet<String> = hardware_kernels().into_iter().collect();
    kernels.extend(wanted.keys().cloned());
    kernels.extend(served.keys().cloned());
    let migration_source = if !nodes.is_empty() {
        "node_reports"
    } else if newest_log.is_some() {
        "decision_log"
    } else {
        "none"
    };
    for k in &kernels {
        let (mut w, mut hw) = (
            wanted.get(k).copied().unwrap_or(0),
            served.get(k).copied().unwrap_or(0),
        );
        if migration_source == "decision_log"
            && k == "fpaa_rhythm"
            && let Some(log) = newest_log
        {
            // The rhythm functionality: layers on the FPAA rhythm against
            // layers on the software rhythm at the end of the run.
            hw = log
                .layers
                .values()
                .filter(|l| l.kernel.as_deref() == Some("fpaa_rhythm"))
                .count() as u64;
            w = hw
                + log
                    .layers
                    .values()
                    .filter(|l| l.kernel.as_deref() == Some("software_rhythm"))
                    .count() as u64;
        }
        let w = w.max(hw);
        let available = !unavailable.contains_key(k);
        migration.push(json!({
            "kernel": k,
            "wanted": w,
            "hardware": hw,
            "software": w - hw,
            "hardware_share": if w > 0 { json!(hw as f64 / w as f64) } else { Value::Null },
            "available_in_hardware": available,
            "boards_offering": live_boards.iter().filter(|b| b.heartbeat.kernels_available.contains(k)).map(|b| b.heartbeat.board_id.clone()).collect::<Vec<_>>(),
            "source": migration_source,
        }));
    }

    // ---- circuits, PCB candidates, alternatives, BOM
    let mut circuit_counts: BTreeMap<&'static str, usize> =
        [("fpaa_hardware", 0), ("fpaa_simulated", 0)]
            .into_iter()
            .collect();
    let mut groups: BTreeMap<(&'static str, String), Vec<&Arc<CircuitEntry>>> = BTreeMap::new();
    let mut bom_cost = BTreeMap::new();
    for e in circuits {
        let sub = substrate_name(e.record.substrate);
        *circuit_counts.entry(sub).or_default() += 1;
        let ctx = record_context_key(&e.record.aarnn.context)
            .unwrap_or_else(|| e.record.aarnn.context.clone());
        groups.entry((sub, ctx)).or_default().push(e);
        if let Some(spice) = &e.record.spice
            && let Ok(b) = crate::bom::bom(&e.id, spice, e.record.interwoven.is_some())
        {
            bom_cost.insert(e.id.clone(), b.total_gbp);
        }
    }
    let mut pcb_candidates = Vec::new();
    let mut alternatives = Vec::new();
    for ((sub, ctx), members) in &groups {
        let in_use = members
            .iter()
            .max_by(|a, b| {
                a.record
                    .logged_unix_s
                    .total_cmp(&b.record.logged_unix_s)
                    .then(a.id.cmp(&b.id))
            })
            .expect("group has members");
        for e in members {
            // Only a working circuit is recommended in place of another.
            if e.id != in_use.id
                && e.record.evidence.reward
                    > in_use.record.evidence.reward + in_use.record.evidence.margin
                && working::record_working(&e.record, Use::Functional)
            {
                alternatives.push(json!({
                    "circuit": e.id,
                    "substrate": sub,
                    "context": ctx,
                    "layer": e.record.aarnn.layer,
                    "reward": e.record.evidence.reward,
                    "in_use": in_use.id,
                    "in_use_reward": in_use.record.evidence.reward,
                    "margin": in_use.record.evidence.margin,
                }));
            }
        }
        let e = in_use;
        if e.record.substrate != Substrate::FpaaHardware {
            continue;
        }
        let refv = reference(e);
        let improvement = refv.map(|r| e.record.evidence.reward - r);
        let spice_ok = e.record.spice_check.as_ref().is_some_and(|c| c.ok);
        let stable = improvement.is_some_and(|i| i >= e.record.evidence.margin);
        // A dedicated PCB is a physical deployment: hardware-validated only.
        if stable && spice_ok && working::record_working(&e.record, Use::Hardware) {
            pcb_candidates.push(json!({
                "circuit": e.id,
                "context": ctx,
                "layer": e.record.aarnn.layer,
                "kernel": e.record.aarnn.kernel,
                "measured_hz": e.record.behaviour.measured_hz,
                "reward": e.record.evidence.reward,
                "reference": refv,
                "improvement": improvement,
                "margin": e.record.evidence.margin,
                "spice_ok": spice_ok,
                "bom_cost_gbp": bom_cost.get(&e.id),
                "why": "hardware circuit, still the newest (accepted) circuit for its context, \
                        improved on the previous best or baseline by at least the margin, and its \
                        PCB equivalent simulates at the measured frequency",
            }));
        }
    }

    // ---- per host and per node
    let mut hosts: BTreeSet<String> = boards.iter().map(|b| b.heartbeat.host.clone()).collect();
    hosts.extend(nodes.iter().map(|n| n.report.host.clone()));
    let free_on = |host: &str| -> u64 {
        live_boards
            .iter()
            .filter(|b| b.heartbeat.host == host && b.heartbeat.healthy && !b.heartbeat.needs_heal)
            .map(|b| {
                u64::from(
                    b.heartbeat
                        .slots_total
                        .saturating_sub(b.heartbeat.slots_in_use),
                )
            })
            .sum()
    };
    let mut by_host = Vec::new();
    for h in &hosts {
        let hb: Vec<&BoardState> = boards.iter().filter(|b| &b.heartbeat.host == h).collect();
        let hn: Vec<&&NodeState> = live_nodes.iter().filter(|n| &n.report.host == h).collect();
        let mut kd: BTreeMap<&str, u64> = BTreeMap::new();
        for n in &hn {
            for (k, c) in &n.report.kernels_wanted {
                *kd.entry(k.as_str()).or_default() += u64::from(*c);
            }
        }
        let live_here: Vec<&&BoardState> = hb
            .iter()
            .filter(|b| live(b.received_unix_s, b.heartbeat.interval_s, now))
            .collect();
        by_host.push(json!({
            "host": h,
            "boards": hb.iter().map(|b| b.heartbeat.board_id.clone()).collect::<Vec<_>>(),
            "boards_live": live_here.len(),
            "slots_total": live_here.iter().map(|b| b.heartbeat.slots_total).sum::<u32>(),
            "slots_in_use": live_here.iter().map(|b| b.heartbeat.slots_in_use).sum::<u32>(),
            "slots_free": free_on(h),
            "nodes_live": hn.iter().map(|n| n.report.node_id.as_str()).collect::<BTreeSet<_>>().len(),
            "layers_total": hn.iter().map(|n| n.report.layers_total).sum::<u32>(),
            "layers_fpaa_served": hn.iter().map(|n| n.report.layers_fpaa_served).sum::<u32>(),
            "demand_unmet": hn.iter().map(|n| n.report.layers_wanting_fpaa_unserved).sum::<u32>(),
            "kernel_demand": kd,
            "packing_efficiency": host_efficiency(&live_here),
        }));
    }
    let leases_of = |node: &str| -> usize {
        live_boards
            .iter()
            .flat_map(|b| b.heartbeat.leases.iter())
            .filter(|l| l.node_id == node)
            .count()
    };
    let mut by_node = Vec::new();
    let mut rtt: Vec<(String, String, f64)> = Vec::new();
    for n in nodes {
        let is_live = live(n.received_unix_s, n.report.interval_s, now);
        let near = n
            .report
            .rtt_ms_to_boards
            .iter()
            .filter(|(b, _)| live_boards.iter().any(|lb| &lb.heartbeat.board_id == *b))
            .min_by(|a, b| a.1.total_cmp(b.1).then(a.0.cmp(b.0)))
            .map(|(b, ms)| (b.clone(), *ms));
        if is_live {
            for (b, ms) in &n.report.rtt_ms_to_boards {
                // Several networks of one node measure the same path: keep
                // one figure per node and board (the lowest).
                match rtt
                    .iter_mut()
                    .find(|(node, board, _)| node == &n.report.node_id && board == b)
                {
                    Some(seen) => seen.2 = seen.2.min(*ms),
                    None => rtt.push((n.report.node_id.clone(), b.clone(), *ms)),
                }
            }
        }
        by_node.push(json!({
            "node_id": n.report.node_id,
            "host": n.report.host,
            "network_id": n.report.network_id,
            "live": is_live,
            "age_s": (now - n.received_unix_s).max(0.0),
            "interval_s": n.report.interval_s,
            "layers_total": n.report.layers_total,
            "layers_fpaa_served": n.report.layers_fpaa_served,
            "layers_wanting_fpaa_unserved": n.report.layers_wanting_fpaa_unserved,
            "kernels_wanted": n.report.kernels_wanted,
            "kernels_served": n.report.kernels_served,
            "rtt_ms_to_boards": n.report.rtt_ms_to_boards,
            "nearest_board": near.map(|(b, ms)| json!({"board_id": b, "rtt_ms": ms})),
            "leases": leases_of(&n.report.node_id),
            "unmet_for_s": n.unmet_since_unix_s.map(|t| (now - t).max(0.0)),
            "last_report_unix_s": n.received_unix_s,
            "reports": n.reports,
        }));
    }

    // ---- recommendations (v1.2: exploit each FPAA fully before scaling)
    let mut recs = Vec::new();
    for h in &hosts {
        // Demand that hardware could serve: a node that only wants kernels
        // with no hardware implementation needs decoding, not boards.
        let hw_possible = |n: &NodeState| {
            n.report.kernels_wanted.is_empty()
                || n.report
                    .kernels_wanted
                    .iter()
                    .any(|(k, c)| *c > 0 && !unavailable.contains_key(k))
        };
        let demanding: Vec<&&NodeState> = live_nodes
            .iter()
            .filter(|n| {
                &n.report.host == h && n.report.layers_wanting_fpaa_unserved > 0 && hw_possible(n)
            })
            .collect();
        if demanding.is_empty() {
            continue;
        }
        let unmet: u64 = demanding
            .iter()
            .map(|n| u64::from(n.report.layers_wanting_fpaa_unserved))
            .sum();
        let mut free: BTreeMap<String, Value> = BTreeMap::new();
        let mut shareable: Vec<Value> = Vec::new();
        let mut packed: BTreeMap<String, Value> = BTreeMap::new();
        let mut unreachable: Vec<String> = Vec::new();
        for n in &demanding {
            let reach = reachable(n, &live_boards, cfg.rtt_threshold_ms);
            if reach.is_empty() && !unreachable.contains(&n.report.node_id) {
                unreachable.push(n.report.node_id.clone());
            }
            for (b, ms) in reach {
                let (eff, src) = b.heartbeat.efficiency();
                let info = json!({
                    "board": b.heartbeat.board_id, "host": b.heartbeat.host,
                    "packing_efficiency": eff, "efficiency_source": src,
                    "slots_free": b.heartbeat.slots_total.saturating_sub(b.heartbeat.slots_in_use),
                    "rtt_ms": ms,
                });
                if eff < cfg.pack_threshold {
                    free.insert(b.heartbeat.board_id.clone(), info);
                } else {
                    packed.insert(b.heartbeat.board_id.clone(), info);
                }
                for c in &b.heartbeat.circuits {
                    if !c.kernel.is_empty()
                        && n.report.kernels_wanted.get(&c.kernel).copied().unwrap_or(0) > 0
                    {
                        shareable.push(json!({
                            "board": b.heartbeat.board_id, "chip": c.chip, "cab": c.cab,
                            "kernel": c.kernel, "circuit": c.label(),
                            "consumers": c.consumer_count(), "shared": c.shared,
                            "node": n.report.node_id,
                        }));
                    }
                }
            }
        }
        let nodes_json: Vec<String> = demanding
            .iter()
            .map(|n| n.report.node_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !free.is_empty() || !shareable.is_empty() {
            let mut where_boards: BTreeSet<String> = free.keys().cloned().collect();
            where_boards.extend(
                shareable
                    .iter()
                    .filter_map(|c| c["board"].as_str().map(str::to_string)),
            );
            let mut parts = Vec::new();
            if !free.is_empty() {
                parts.push(format!(
                    "reachable board(s) with spare capacity: {}",
                    free.values()
                        .map(|b| format!(
                            "{} ({:.0} % packed)",
                            b["board"].as_str().unwrap_or(""),
                            100.0 * b["packing_efficiency"].as_f64().unwrap_or(0.0)
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !shareable.is_empty() {
                parts.push(format!(
                    "{} running circuit(s) implement a wanted kernel and could be shared",
                    shareable.len()
                ));
            }
            recs.push(Recommendation {
                kind: "pack_or_share",
                where_: where_boards.into_iter().collect::<Vec<_>>().join(","),
                why: format!(
                    "Pack or share before adding hardware: {unmet} layer(s) on nodes at {h} lack \
                     an FPAA slot, but {}. Not a purchase.",
                    parts.join("; ")
                ),
                evidence: json!({
                    "host": h, "nodes": nodes_json, "unmet_layers": unmet,
                    "free_capacity": free.values().collect::<Vec<_>>(),
                    "shareable_circuits": shareable,
                    "packing_threshold": cfg.pack_threshold,
                }),
            });
            continue;
        }
        // Packing and sharing exhausted on every reachable board (or no
        // board is reachable): recommend a board once the unmet demand has
        // persisted for the assessment window.
        let sustained: Vec<String> = demanding
            .iter()
            .filter(|n| {
                n.unmet_since_unix_s
                    .is_some_and(|t| now - t >= cfg.unmet_window_s)
            })
            .map(|n| n.report.node_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if sustained.is_empty() {
            continue;
        }
        let mut reasons = Vec::new();
        if !packed.is_empty() {
            reasons.push(format!(
                "every reachable board is packed at or above {:.0} % ({})",
                100.0 * cfg.pack_threshold,
                packed
                    .values()
                    .map(|b| format!(
                        "{} {:.0} %",
                        b["board"].as_str().unwrap_or(""),
                        100.0 * b["packing_efficiency"].as_f64().unwrap_or(0.0)
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !unreachable.is_empty() {
            reasons.push(format!(
                "{} node(s) reach no live board within {} ms",
                unreachable.len(),
                cfg.rtt_threshold_ms
            ));
        }
        recs.push(Recommendation {
            kind: "add_fpaa_board",
            where_: h.clone(),
            why: format!(
                "Add a Pi.Ka-class FPAA board at {h}: {unmet} layer(s) on nodes there have wanted \
                 an FPAA kernel without a slot for at least {:.0} s, and {}.",
                cfg.unmet_window_s,
                reasons.join("; ")
            ),
            evidence: json!({
                "host": h, "nodes": nodes_json, "sustained_nodes": sustained,
                "unmet_layers": unmet, "packed_boards": packed.values().collect::<Vec<_>>(),
                "unreachable_nodes": unreachable, "packing_threshold": cfg.pack_threshold,
                "unmet_window_s": cfg.unmet_window_s, "rtt_threshold_ms": cfg.rtt_threshold_ms,
            }),
        });
    }
    if nodes.is_empty() && demand_unmet > 0 {
        let fallback = board_slots.iter().find(|b| b.source == "decision_log");
        let spare = fallback.is_some_and(|b| b.packing_efficiency < cfg.pack_threshold);
        recs.push(if spare {
            Recommendation {
                kind: "pack_or_share",
                where_: "decision-log".into(),
                why: format!(
                    "Pack or share: {demand_unmet} layer(s) in the decision logs found no free \
                     oscillator although the board was below {:.0} % packed at the end of the \
                     run. Not a purchase.",
                    100.0 * cfg.pack_threshold
                ),
                evidence: json!({"source": "decision_logs", "unmet_layers": demand_unmet}),
            }
        } else {
            Recommendation {
                kind: "add_fpaa_board",
                where_: "unknown".into(),
                why: format!(
                    "Add FPAA capacity: {demand_unmet} layer(s) in the decision logs wanted the \
                     FPAA and found no free oscillator on a fully used board. The host is \
                     unknown until nodes report demand."
                ),
                evidence: json!({"source": "decision_logs", "unmet_layers": demand_unmet}),
            }
        });
    }
    for c in &pcb_candidates {
        let kernel = c["kernel"].as_str().unwrap_or("fpaa_rhythm");
        let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for n in &live_nodes {
            let wants = n.report.kernels_wanted.get(kernel).copied().unwrap_or(0) > 0
                || (kernel == "fpaa_rhythm"
                    && n.report.kernels_wanted.is_empty()
                    && n.report.layers_fpaa_served + n.report.layers_wanting_fpaa_unserved > 0);
            if wants {
                users
                    .entry(n.report.host.clone())
                    .or_default()
                    .push(n.report.node_id.clone());
            }
        }
        let where_ = if users.is_empty() {
            "unplaced".to_string()
        } else {
            users.keys().cloned().collect::<Vec<_>>().join(",")
        };
        recs.push(Recommendation {
            kind: "dedicated_pcb",
            where_: where_.clone(),
            why: format!(
                "Circuit {} ({:.4} Hz, layer {}) kept its improvement on hardware (reward {:.3} vs \
                 {}); a dedicated PCB (about GBP {}) frees an FPAA slot{}.",
                c["circuit"].as_str().unwrap_or(""),
                c["measured_hz"].as_f64().unwrap_or(0.0),
                c["layer"],
                c["reward"].as_f64().unwrap_or(0.0),
                c["reference"]
                    .as_f64()
                    .map(|r| format!("{r:.3}"))
                    .unwrap_or_else(|| "no reference".into()),
                c["bom_cost_gbp"]
                    .as_f64()
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_else(|| "?".into()),
                if users.is_empty() {
                    String::new()
                } else {
                    format!(" near nodes at {where_}")
                }
            ),
            evidence: json!({"circuit": c["circuit"], "nodes": users, "candidate": c}),
        });
    }
    for (k, (reason, _)) in &unavailable {
        let w = wanted.get(k).copied().unwrap_or(0);
        if w == 0 {
            continue;
        }
        let hosts_wanting: BTreeSet<&str> = live_nodes
            .iter()
            .filter(|n| n.report.kernels_wanted.get(k).copied().unwrap_or(0) > 0)
            .map(|n| n.report.host.as_str())
            .collect();
        recs.push(Recommendation {
            kind: "decode_or_build_kernel",
            where_: k.clone(),
            why: format!(
                "Decode or build the {k} kernel next: {w} instance(s) are wanted by nodes but it \
                 has no hardware implementation ({reason})."
            ),
            evidence: json!({"kernel": k, "wanted": w, "hosts": hosts_wanting}),
        });
    }
    for a in &alternatives {
        recs.push(Recommendation {
            kind: "alternative_circuit",
            where_: a["context"].as_str().unwrap_or("").to_string(),
            why: format!(
                "Circuit {} (reward {:.3}) beats the circuit in use for context {} ({}, reward \
                 {:.3}) by more than the margin.",
                a["circuit"].as_str().unwrap_or(""),
                a["reward"].as_f64().unwrap_or(0.0),
                a["context"].as_str().unwrap_or(""),
                a["in_use"].as_str().unwrap_or(""),
                a["in_use_reward"].as_f64().unwrap_or(0.0),
            ),
            evidence: a.clone(),
        });
    }

    let mut circuits_in_use = Vec::new();
    let mut circuit_consumers = Vec::new();
    for b in &live_boards {
        for c in &b.heartbeat.circuits {
            circuit_consumers.push((b.heartbeat.board_id.clone(), c.label(), c.consumer_count()));
            circuits_in_use.push(json!({
                "board": b.heartbeat.board_id, "host": b.heartbeat.host,
                "chip": c.chip, "cab": c.cab, "kernel": c.kernel, "circuit": c.label(),
                "consumers": c.consumer_count(), "consumer_nodes": c.consumer_nodes(),
                "shared": c.shared,
            }));
        }
    }
    circuit_consumers.sort();
    circuit_consumers.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    let board_errors_total = decisions.iter().map(|d| d.board_errors).sum::<u64>()
        + boards.iter().map(|b| b.unhealthy_heartbeats).sum::<u64>();
    let kernel_demand = kernel_demand_host
        .into_iter()
        .map(|((k, h), n)| (k, h, n))
        .collect();
    if circuits
        .iter()
        .any(|c| c.record.substrate == Substrate::FpaaSimulated)
    {
        notes.push(
            "Simulated-board records are counted separately and never as hardware; PCB \
             candidates are hardware circuits only."
                .into(),
        );
    }
    Capacity {
        generated_unix_s: now,
        slots: json!({
            "total": slots_total,
            "in_use": slots_in_use,
            "free": slots_total.saturating_sub(slots_in_use),
            "source": slots_source,
            "boards_live": live_boards.len(),
            "boards_stale": boards.len() - live_boards.len(),
        }),
        boards: board_slots,
        demand_unmet,
        demand_unmet_source: demand_source,
        demand_unmet_by_node,
        kernels_unavailable,
        board_errors_total,
        circuits: circuit_counts,
        pcb_candidates,
        alternative_circuits: alternatives,
        bom_cost_gbp: bom_cost,
        by_host,
        by_node,
        migration,
        recommendations: recs,
        rtt,
        kernel_demand,
        circuits_in_use,
        circuit_consumers,
        packing_threshold: cfg.pack_threshold,
        notes,
    }
}

/// Live, healthy boards a node can use: within the RTT threshold, or on its
/// own host when it reports no round trip to them. With the RTT if known.
fn reachable<'a>(
    n: &NodeState,
    live_boards: &[&'a BoardState],
    rtt_threshold_ms: f64,
) -> Vec<(&'a BoardState, Option<f64>)> {
    live_boards
        .iter()
        .filter(|b| b.heartbeat.healthy && !b.heartbeat.needs_heal)
        .filter_map(
            |b| match n.report.rtt_ms_to_boards.get(&b.heartbeat.board_id) {
                Some(ms) if *ms <= rtt_threshold_ms => Some((*b, Some(*ms))),
                Some(_) => None,
                None if b.heartbeat.host == n.report.host => Some((*b, None)),
                None => None,
            },
        )
        .collect()
}

/// Packing efficiency of a host's live boards, weighted by their CABs (or
/// slots).
fn host_efficiency(boards: &[&&BoardState]) -> Option<f64> {
    let mut num = 0.0;
    let mut den = 0.0;
    for b in boards {
        let hb = &b.heartbeat;
        let weight = hb
            .resources_total
            .as_ref()
            .and_then(|r| r.get("cabs").copied())
            .filter(|c| *c > 0.0)
            .unwrap_or(f64::from(hb.slots_total.max(1)));
        num += hb.efficiency().0 * weight;
        den += weight;
    }
    (den > 0.0).then(|| num / den)
}
