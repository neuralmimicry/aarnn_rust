// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Prometheus text exposition of the capacity summary and the job pool.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::atomic::Ordering;

use crate::capacity::Capacity;
use crate::jobs::{BUCKETS, JobKind, Pool};

pub fn label(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn head(s: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(s, "# HELP {name} {help}");
    let _ = writeln!(s, "# TYPE {name} {kind}");
}

fn num(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else if v.is_nan() {
        "NaN".into()
    } else if v > 0.0 {
        "+Inf".into()
    } else {
        "-Inf".into()
    }
}

pub struct ServiceStats {
    pub ready: bool,
    pub circuits: usize,
    pub experiments: usize,
    pub decision_logs: usize,
    pub scan_errors: u64,
}

pub fn render(cap: &Capacity, pool: &Pool, svc: &ServiceStats) -> String {
    let mut s = String::new();
    head(
        &mut s,
        "ames_fpaa_slots_total",
        "gauge",
        "FPAA oscillator slots per board",
    );
    for b in &cap.boards {
        let _ = writeln!(
            s,
            "ames_fpaa_slots_total{{board=\"{}\",host=\"{}\"}} {}",
            label(&b.board),
            label(&b.host),
            b.slots_total
        );
    }
    head(
        &mut s,
        "ames_fpaa_slots_in_use",
        "gauge",
        "FPAA oscillator slots in use per board",
    );
    for b in &cap.boards {
        let _ = writeln!(
            s,
            "ames_fpaa_slots_in_use{{board=\"{}\",host=\"{}\"}} {}",
            label(&b.board),
            label(&b.host),
            b.slots_in_use
        );
    }
    head(
        &mut s,
        "ames_fpaa_board_up",
        "gauge",
        "1 while the board's heartbeat is live and healthy",
    );
    for b in &cap.boards {
        let _ = writeln!(
            s,
            "ames_fpaa_board_up{{board=\"{}\",host=\"{}\"}} {}",
            label(&b.board),
            label(&b.host),
            u8::from(b.up)
        );
    }
    head(
        &mut s,
        "ames_fpaa_packing_efficiency",
        "gauge",
        "Share of a board's FPAA resources in use (0..1); aggregate by host for the host value",
    );
    for b in &cap.boards {
        let _ = writeln!(
            s,
            "ames_fpaa_packing_efficiency{{board=\"{}\",host=\"{}\"}} {}",
            label(&b.board),
            label(&b.host),
            num(b.packing_efficiency)
        );
    }
    head(
        &mut s,
        "ames_fpaa_circuit_consumers",
        "gauge",
        "Consumers (nodes or layers) sharing a circuit on a board",
    );
    for (board, circuit, n) in &cap.circuit_consumers {
        let _ = writeln!(
            s,
            "ames_fpaa_circuit_consumers{{board=\"{}\",circuit=\"{}\"}} {n}",
            label(board),
            label(circuit)
        );
    }
    head(
        &mut s,
        "ames_fpaa_demand_unmet",
        "gauge",
        "Layers that wanted an FPAA kernel and got no slot, per node",
    );
    for (node, host, n) in &cap.demand_unmet_by_node {
        let _ = writeln!(
            s,
            "ames_fpaa_demand_unmet{{node=\"{}\",host=\"{}\"}} {n}",
            label(node),
            label(host)
        );
    }
    head(
        &mut s,
        "ames_fpaa_rtt_ms",
        "gauge",
        "Round trip from a node to a board, ms",
    );
    for (node, board, ms) in &cap.rtt {
        let _ = writeln!(
            s,
            "ames_fpaa_rtt_ms{{node=\"{}\",board=\"{}\"}} {}",
            label(node),
            label(board),
            num(*ms)
        );
    }
    head(
        &mut s,
        "ames_fpaa_kernel_demand",
        "gauge",
        "Kernel instances wanted by live nodes, per host",
    );
    for (kernel, host, n) in &cap.kernel_demand {
        let _ = writeln!(
            s,
            "ames_fpaa_kernel_demand{{kernel=\"{}\",host=\"{}\"}} {n}",
            label(kernel),
            label(host)
        );
    }
    head(
        &mut s,
        "ames_hw_migration_share",
        "gauge",
        "Share of a kernel's instances served by hardware (0..1)",
    );
    for m in &cap.migration {
        if let (Some(k), Some(share)) = (m["kernel"].as_str(), m["hardware_share"].as_f64()) {
            let _ = writeln!(
                s,
                "ames_hw_migration_share{{kernel=\"{}\"}} {}",
                label(k),
                num(share)
            );
        }
    }
    head(
        &mut s,
        "ames_fpaa_recommendation",
        "gauge",
        "1 while a recommendation (kind, where) is active",
    );
    let mut seen = BTreeSet::new();
    for r in &cap.recommendations {
        if seen.insert((r.kind, r.where_.clone())) {
            let _ = writeln!(
                s,
                "ames_fpaa_recommendation{{kind=\"{}\",where=\"{}\"}} 1",
                label(r.kind),
                label(&r.where_)
            );
        }
    }
    head(
        &mut s,
        "ames_fpaa_kernels_unavailable",
        "gauge",
        "1 while the kernel has no hardware implementation (routing undecoded)",
    );
    for k in &cap.kernels_unavailable {
        if let Some(name) = k["kernel"].as_str() {
            let _ = writeln!(
                s,
                "ames_fpaa_kernels_unavailable{{kernel=\"{}\"}} 1",
                label(name)
            );
        }
    }
    head(
        &mut s,
        "ames_fpaa_board_errors_total",
        "counter",
        "Board errors: fallbacks and unusable-board events in decision logs, unhealthy heartbeats",
    );
    let _ = writeln!(s, "ames_fpaa_board_errors_total {}", cap.board_errors_total);
    head(
        &mut s,
        "ames_fpaa_circuits_total",
        "gauge",
        "Circuit provenance records by substrate",
    );
    for (sub, n) in &cap.circuits {
        let _ = writeln!(s, "ames_fpaa_circuits_total{{substrate=\"{sub}\"}} {n}");
    }
    head(
        &mut s,
        "ames_fpaa_pcb_candidates",
        "gauge",
        "Hardware circuits with a stable improvement: candidates for a dedicated PCB",
    );
    let _ = writeln!(s, "ames_fpaa_pcb_candidates {}", cap.pcb_candidates.len());
    head(
        &mut s,
        "ames_fpaa_alternative_circuits",
        "gauge",
        "Better circuits recorded for a context than the one in use",
    );
    let _ = writeln!(
        s,
        "ames_fpaa_alternative_circuits {}",
        cap.alternative_circuits.len()
    );
    head(
        &mut s,
        "ames_fpaa_pcb_bom_cost_gbp",
        "gauge",
        "Estimated PCB bill of materials (indicative price table), GBP",
    );
    for (c, gbp) in &cap.bom_cost_gbp {
        let _ = writeln!(
            s,
            "ames_fpaa_pcb_bom_cost_gbp{{circuit=\"{}\"}} {}",
            label(c),
            num(*gbp)
        );
    }
    head(
        &mut s,
        "ames_web_jobs_inflight",
        "gauge",
        "CPU jobs running",
    );
    for k in JobKind::ALL {
        let _ = writeln!(
            s,
            "ames_web_jobs_inflight{{kind=\"{}\"}} {}",
            k.name(),
            pool.metrics(k).inflight.load(Ordering::Relaxed)
        );
    }
    head(
        &mut s,
        "ames_web_job_seconds",
        "histogram",
        "CPU job duration, seconds",
    );
    for k in JobKind::ALL {
        let m = pool.metrics(k);
        for (i, le) in BUCKETS.iter().enumerate() {
            let _ = writeln!(
                s,
                "ames_web_job_seconds_bucket{{kind=\"{}\",le=\"{le}\"}} {}",
                k.name(),
                m.buckets[i].load(Ordering::Relaxed)
            );
        }
        let _ = writeln!(
            s,
            "ames_web_job_seconds_bucket{{kind=\"{}\",le=\"+Inf\"}} {}",
            k.name(),
            m.buckets[BUCKETS.len()].load(Ordering::Relaxed)
        );
        let _ = writeln!(
            s,
            "ames_web_job_seconds_sum{{kind=\"{}\"}} {}",
            k.name(),
            m.sum_us.load(Ordering::Relaxed) as f64 / 1e6
        );
        let _ = writeln!(
            s,
            "ames_web_job_seconds_count{{kind=\"{}\"}} {}",
            k.name(),
            m.count.load(Ordering::Relaxed)
        );
    }
    head(
        &mut s,
        "ames_web_job_failures_total",
        "counter",
        "CPU jobs that failed",
    );
    for k in JobKind::ALL {
        let _ = writeln!(
            s,
            "ames_web_job_failures_total{{kind=\"{}\"}} {}",
            k.name(),
            pool.metrics(k).failures.load(Ordering::Relaxed)
        );
    }
    head(
        &mut s,
        "ames_web_ready",
        "gauge",
        "1 once the circuit directory has been scanned",
    );
    let _ = writeln!(s, "ames_web_ready {}", u8::from(svc.ready));
    head(&mut s, "ames_web_records", "gauge", "Indexed files by kind");
    let _ = writeln!(s, "ames_web_records{{kind=\"circuit\"}} {}", svc.circuits);
    let _ = writeln!(
        s,
        "ames_web_records{{kind=\"experiment\"}} {}",
        svc.experiments
    );
    let _ = writeln!(
        s,
        "ames_web_records{{kind=\"decision_log\"}} {}",
        svc.decision_logs
    );
    head(
        &mut s,
        "ames_web_scan_errors_total",
        "counter",
        "Files skipped while scanning",
    );
    let _ = writeln!(s, "ames_web_scan_errors_total {}", svc.scan_errors);
    head(
        &mut s,
        "ames_web_pool_workers",
        "gauge",
        "Size of the CPU job pool",
    );
    let _ = writeln!(s, "ames_web_pool_workers {}", pool.workers);
    s
}

/// Storage accounting, pressure and pruning (additive; from the last
/// background pass, nothing is measured on the scrape).
pub fn render_storage(st: &crate::storage::Storage) -> String {
    let mut s = String::new();
    let Some(last) = st.last() else {
        head(
            &mut s,
            "ames_storage_ready",
            "gauge",
            "1 once a storage pass has run",
        );
        let _ = writeln!(s, "ames_storage_ready 0");
        return s;
    };
    head(
        &mut s,
        "ames_storage_ready",
        "gauge",
        "1 once a storage pass has run",
    );
    let _ = writeln!(s, "ames_storage_ready 1");
    let a = &last.accounting;
    head(
        &mut s,
        "ames_storage_bytes",
        "gauge",
        "Bytes held by AMES circuit permutations and logs, by area (store, discovery, import, state), kind and kernel",
    );
    for e in &a.entries {
        let _ = writeln!(
            s,
            "ames_storage_bytes{{area=\"{}\",kind=\"{}\",category=\"{}\",kernel=\"{}\"}} {}",
            e.area,
            e.kind,
            e.category,
            label(&e.kernel),
            e.bytes
        );
    }
    head(
        &mut s,
        "ames_storage_files",
        "gauge",
        "Files held by AMES, by area, kind and kernel",
    );
    for e in &a.entries {
        let _ = writeln!(
            s,
            "ames_storage_files{{area=\"{}\",kind=\"{}\",category=\"{}\",kernel=\"{}\"}} {}",
            e.area,
            e.kind,
            e.category,
            label(&e.kernel),
            e.files
        );
    }
    head(
        &mut s,
        "ames_storage_category_bytes",
        "gauge",
        "Bytes by category: circuits (records, genomes, digests, netlists), logs, state, other",
    );
    for (c, u) in &a.by_category {
        let _ = writeln!(
            s,
            "ames_storage_category_bytes{{category=\"{}\"}} {}",
            label(c),
            u.bytes
        );
    }
    head(
        &mut s,
        "ames_storage_owned_bytes",
        "gauge",
        "Bytes AMES owns (store, discovery work directory, state): what a quota counts",
    );
    let _ = writeln!(s, "ames_storage_owned_bytes {}", a.owned_bytes);
    head(
        &mut s,
        "ames_storage_accounting_truncated",
        "gauge",
        "1 when the accounting walk stopped at its file cap",
    );
    let _ = writeln!(
        s,
        "ames_storage_accounting_truncated {}",
        u8::from(a.truncated)
    );
    if let Some(q) = st.cfg.quota_bytes {
        head(
            &mut s,
            "ames_storage_quota_bytes",
            "gauge",
            "Configured AMES storage quota (AMES_STORAGE_QUOTA_BYTES)",
        );
        let _ = writeln!(s, "ames_storage_quota_bytes {q}");
    }
    let p = last
        .pressure_after
        .as_ref()
        .or(last.pressure_before.as_ref());
    if let Some(p) = p {
        head(
            &mut s,
            "ames_storage_fs_size_bytes",
            "gauge",
            "Size of the filesystem holding each AMES area (statvfs)",
        );
        for f in &p.filesystems {
            if let Some(st) = &f.stat {
                let _ = writeln!(
                    s,
                    "ames_storage_fs_size_bytes{{area=\"{}\"}} {}",
                    f.area, st.total_bytes
                );
            }
        }
        head(
            &mut s,
            "ames_storage_fs_avail_bytes",
            "gauge",
            "Bytes available to AMES on the filesystem holding each area (statvfs)",
        );
        for f in &p.filesystems {
            if let Some(st) = &f.stat {
                let _ = writeln!(
                    s,
                    "ames_storage_fs_avail_bytes{{area=\"{}\"}} {}",
                    f.area, st.avail_bytes
                );
            }
        }
        head(
            &mut s,
            "ames_storage_fs_free_ratio",
            "gauge",
            "Free fraction of the filesystem holding each area",
        );
        for f in &p.filesystems {
            if let Some(pct) = f.free_pct {
                let _ = writeln!(
                    s,
                    "ames_storage_fs_free_ratio{{area=\"{}\"}} {}",
                    f.area,
                    num(pct / 100.0)
                );
            }
        }
        head(
            &mut s,
            "ames_storage_pressure_tight",
            "gauge",
            "1 when storage pressure is tight (free below AMES_STORAGE_TIGHT_FREE_PCT or quota exceeded)",
        );
        let _ = writeln!(s, "ames_storage_pressure_tight {}", u8::from(p.tight));
    }
    head(
        &mut s,
        "ames_storage_pruning",
        "gauge",
        "1 while a pruning episode is under way (tight, until the hysteresis target)",
    );
    let _ = writeln!(s, "ames_storage_pruning {}", u8::from(st.episode()));
    head(
        &mut s,
        "ames_storage_protected",
        "gauge",
        "Circuits protected from pruning in the last pass, by guard",
    );
    for (g, n) in &last.protected {
        let _ = writeln!(s, "ames_storage_protected{{guard=\"{}\"}} {n}", label(g));
    }
    head(
        &mut s,
        "ames_storage_pruned_bytes_total",
        "counter",
        "Bytes deleted under storage pressure since start, by kind",
    );
    for (k, b) in st.pruned_bytes_snapshot() {
        let _ = writeln!(
            s,
            "ames_storage_pruned_bytes_total{{kind=\"{}\"}} {b}",
            label(&k)
        );
    }
    head(
        &mut s,
        "ames_storage_prune_actions_total",
        "counter",
        "Pruning actions since start, by action",
    );
    for (k, n) in st.prune_actions_snapshot() {
        let _ = writeln!(
            s,
            "ames_storage_prune_actions_total{{action=\"{}\"}} {n}",
            label(&k)
        );
    }
    head(
        &mut s,
        "ames_storage_last_pass_unix_s",
        "gauge",
        "When the last storage pass ran",
    );
    let _ = writeln!(s, "ames_storage_last_pass_unix_s {}", num(last.unix_s));
    s
}

/// Usefulness (PROPOSED) and working circuits per kernel (additive).
pub fn render_usefulness(rows: &[crate::usefulness::Row]) -> String {
    use std::collections::BTreeMap;
    let mut best: BTreeMap<(&str, &str), f64> = BTreeMap::new();
    let mut working: BTreeMap<(&str, &'static str), usize> = BTreeMap::new();
    let mut total: BTreeMap<&str, usize> = BTreeMap::new();
    for r in rows {
        let b = best.entry((&r.kernel, &r.circuit_type)).or_insert(0.0);
        *b = b.max(r.usefulness.score);
        *total.entry(&r.kernel).or_default() += 1;
        for u in aarnn_fpaa_orchestrator::working::Use::ALL {
            let n = working.entry((&r.kernel, u.name())).or_default();
            if r.works_for(u) {
                *n += 1;
            }
        }
    }
    let mut s = String::new();
    head(
        &mut s,
        "ames_circuit_usefulness_best",
        "gauge",
        "Best usefulness score (PROPOSED, 0..1) per kernel and circuit type",
    );
    for ((k, t), v) in &best {
        let _ = writeln!(
            s,
            "ames_circuit_usefulness_best{{kernel=\"{}\",circuit_type=\"{}\",label=\"PROPOSED\"}} {}",
            label(k),
            label(t),
            num(*v)
        );
    }
    head(
        &mut s,
        "ames_circuits_held",
        "gauge",
        "Circuit permutations AMES holds (records and kernel designs) per kernel",
    );
    for (k, n) in &total {
        let _ = writeln!(s, "ames_circuits_held{{kernel=\"{}\"}} {n}", label(k));
    }
    head(
        &mut s,
        "ames_circuits_working",
        "gauge",
        "Circuits working for each use per kernel (only these leave AMES)",
    );
    for ((k, u), n) in &working {
        let _ = writeln!(
            s,
            "ames_circuits_working{{kernel=\"{}\",use=\"{u}\"}} {n}",
            label(k)
        );
    }
    s
}
