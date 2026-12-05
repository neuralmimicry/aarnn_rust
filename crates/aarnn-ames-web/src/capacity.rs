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
use serde::Serialize;
use serde_json::{Value, json};

use crate::experiments::{DecisionSummary, record_context_key};
use crate::fleet::{BoardState, NodeState, live};
use crate::store::{CircuitEntry, substrate_name};

#[derive(Debug, Clone)]
pub struct CapacityConfig {
    /// Slots assumed for a board known only from a decision log.
    pub fallback_slots: u32,
    /// A node whose nearest live board is further than this (ms) prompts a
    /// board at its host.
    pub rtt_threshold_ms: f64,
}

impl Default for CapacityConfig {
    fn default() -> Self {
        Self {
            fallback_slots: 4,
            rtt_threshold_ms: 5.0,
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
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    /// `add_fpaa_board`, `dedicated_pcb`, `decode_or_build_kernel` or
    /// `alternative_circuit`.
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
            board_slots.push(BoardSlots {
                board: b.heartbeat.board_id.clone(),
                host: b.heartbeat.host.clone(),
                slots_total: b.heartbeat.slots_total,
                slots_in_use: b.heartbeat.slots_in_use,
                up: up && b.heartbeat.healthy,
                source: "registry",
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
        for n in &live_nodes {
            demand_unmet_by_node.push((
                n.report.node_id.clone(),
                n.report.host.clone(),
                u64::from(n.report.layers_wanting_fpaa_unserved),
            ));
        }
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
            && let Ok(b) = crate::bom::bom(&e.id, spice)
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
            if e.id != in_use.id
                && e.record.evidence.reward
                    > in_use.record.evidence.reward + in_use.record.evidence.margin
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
        if stable && spice_ok {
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
            "nodes_live": hn.len(),
            "layers_total": hn.iter().map(|n| n.report.layers_total).sum::<u32>(),
            "layers_fpaa_served": hn.iter().map(|n| n.report.layers_fpaa_served).sum::<u32>(),
            "demand_unmet": hn.iter().map(|n| n.report.layers_wanting_fpaa_unserved).sum::<u32>(),
            "kernel_demand": kd,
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
    let mut rtt = Vec::new();
    let mut nearest: BTreeMap<String, Option<(String, f64)>> = BTreeMap::new();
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
                rtt.push((n.report.node_id.clone(), b.clone(), *ms));
            }
            nearest.insert(n.report.node_id.clone(), near.clone());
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
            "last_report_unix_s": n.received_unix_s,
            "reports": n.reports,
        }));
    }

    // ---- recommendations
    let mut recs = Vec::new();
    for h in &hosts {
        let hn: Vec<&&NodeState> = live_nodes.iter().filter(|n| &n.report.host == h).collect();
        if hn.is_empty() {
            continue;
        }
        let unmet: u64 = hn
            .iter()
            .map(|n| u64::from(n.report.layers_wanting_fpaa_unserved))
            .sum();
        let free = free_on(h);
        let mut why = Vec::new();
        if unmet > free {
            let free_elsewhere: u64 = hosts.iter().filter(|o| *o != h).map(|o| free_on(o)).sum();
            why.push(format!(
                "{unmet} layer(s) on nodes at {h} want an FPAA kernel and have no slot; {free} \
                 free slot(s) at {h}, {free_elsewhere} elsewhere"
            ));
        }
        let far: Vec<(String, f64)> = hn
            .iter()
            .filter(|n| n.report.layers_fpaa_served + n.report.layers_wanting_fpaa_unserved > 0)
            .filter_map(|n| match nearest.get(&n.report.node_id) {
                Some(Some((_, ms))) if *ms > cfg.rtt_threshold_ms => {
                    Some((n.report.node_id.clone(), *ms))
                }
                Some(None) => Some((n.report.node_id.clone(), f64::INFINITY)),
                _ => None,
            })
            .collect();
        if !far.is_empty() {
            let worst = far.iter().map(|f| f.1).fold(0.0, f64::max);
            why.push(if worst.is_finite() {
                format!(
                    "{} node(s) at {h} using or wanting the FPAA have their nearest live board \
                     {worst:.1} ms away (threshold {} ms)",
                    far.len(),
                    cfg.rtt_threshold_ms
                )
            } else {
                format!(
                    "{} node(s) at {h} using or wanting the FPAA report no round trip to any \
                     live board",
                    far.len()
                )
            });
        }
        if !why.is_empty() {
            recs.push(Recommendation {
                kind: "add_fpaa_board",
                where_: h.clone(),
                why: format!("Add a Pi.Ka-class FPAA board at {h}: {}.", why.join("; ")),
                evidence: json!({
                    "host": h,
                    "unmet_layers": unmet,
                    "free_slots_at_host": free,
                    "far_nodes": far.iter().map(|(n, ms)| json!({"node_id": n, "nearest_rtt_ms": if ms.is_finite() { json!(ms) } else { Value::Null }})).collect::<Vec<_>>(),
                    "nodes": hn.iter().map(|n| n.report.node_id.clone()).collect::<Vec<_>>(),
                }),
            });
        }
    }
    if nodes.is_empty() && demand_unmet > 0 {
        recs.push(Recommendation {
            kind: "add_fpaa_board",
            where_: "unknown".into(),
            why: format!(
                "Add FPAA capacity: {demand_unmet} layer(s) in the decision logs wanted the FPAA \
                 and found no free oscillator. The host is unknown until nodes report demand."
            ),
            evidence: json!({"source": "decision_logs", "unmet_layers": demand_unmet}),
        });
    }
    for c in &pcb_candidates {
        let kernel = c["kernel"].as_str().unwrap_or("fpaa_rhythm");
        let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for n in &live_nodes {
            let wants = n.report.kernels_wanted.get(kernel).copied().unwrap_or(0) > 0
                || (kernel == "fpaa_rhythm"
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
        notes,
    }
}
