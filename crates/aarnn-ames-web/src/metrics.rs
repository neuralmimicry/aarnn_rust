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
