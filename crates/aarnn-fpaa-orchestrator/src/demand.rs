// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What a node wants from FPAAs, told to the AMES hub
//! (`POST /api/ames/v1/fpaa/demand`, contract v1.1).
//!
//! The report says how many layers the FPAAs serve, how many want an FPAA
//! and cannot get one, which hardware kernels the node would use
//! (including kernels nobody can build yet: that is what tells the estate
//! which kernel to decode or build next), the round trip to each board,
//! the hardware share of each kernel function and where each function
//! stands on the software-to-hardware ladder. The hub turns these into
//! recommendations ("add an FPAA board at host X", "decode kernel K").
//!
//! Reporting runs on its own thread, reads the latest snapshot the
//! orchestrator published, and never blocks or stops anything: a failure
//! is counted and the next interval tries again.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::catalogue::{Catalogue, HardwareShare, MigrationStage};
use crate::orchestrator::DemandSnapshot;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemandReportConfig {
    /// The AMES hub base URL.
    pub hub_url: String,
    /// Bearer token (`ames:use`) file, re-read for every report.
    pub token_file: Option<PathBuf>,
    pub node_id: String,
    pub host: String,
    pub brain_id: String,
    pub interval_s: f64,
    /// Hardware kernels this node runs in software today (kernel id ->
    /// instances, for example one per hidden layer), supplied by the
    /// embedding. They count as wanted and as software instances of their
    /// function.
    pub software_kernel_instances: BTreeMap<String, u32>,
}

/// The report body: the contract's fields, then additive ones.
pub fn report_body(
    cfg: &DemandReportConfig,
    snap: &DemandSnapshot,
    catalogue: &Catalogue,
) -> Value {
    let mut wanted = snap.kernels_wanted.clone();
    let mut share = snap.hardware_share.clone();
    for (k, n) in &cfg.software_kernel_instances {
        if *n == 0 {
            continue;
        }
        *wanted.entry(k.clone()).or_default() += n;
        let s = share.entry(k.clone()).or_default();
        *s = HardwareShare::new(s.hardware, s.total + n);
    }
    // Every hardware kernel is listed even at zero, available or not, so
    // the hub sees the whole catalogue (an unavailable one with demand says
    // what to decode or build next).
    for k in catalogue.kernels.iter().filter(|k| {
        k.substrate == crate::catalogue::Substrate::Fpaa
            && k.kind == crate::catalogue::KernelKind::Analogue
    }) {
        wanted.entry(k.id.id().to_string()).or_default();
    }
    let rtt: BTreeMap<String, f64> = snap
        .links
        .iter()
        .filter_map(|l| Some((l.board_id.clone(), (l.rtt_ms? * 1000.0).round() / 1000.0)))
        .collect();
    let migration: BTreeMap<String, Value> = catalogue
        .kernels
        .iter()
        .filter(|k| wanted.contains_key(k.id.id()))
        .filter_map(|k| {
            let m = k.migration.as_ref()?;
            Some((
                k.id.id().to_string(),
                json!({
                    "function": m.function,
                    "stage": m.stage,
                    "next_stage": m.next_stage().map(MigrationStage::id),
                    "functional": m.functional,
                    "fidelity_gate": m.fidelity_gate,
                    "blockers": m.blockers,
                    "trial_on_next": m.trial_on_next,
                    "advance_blockers": m.advance_blockers(),
                }),
            ))
        })
        .collect();
    json!({
        "node_id": cfg.node_id,
        "host": cfg.host,
        // One name only: older hubs took `brain_id` as a serde alias of
        // `network_id`, and both at once was a duplicate-field 400.
        "network_id": cfg.brain_id,
        "layers_total": snap.layers_total,
        "layers_fpaa_served": snap.layers_fpaa_served,
        "layers_wanting_fpaa_unserved": snap.layers_wanting_fpaa_unserved,
        "kernels_wanted": wanted,
        "rtt_ms_to_boards": rtt,
        "interval_s": cfg.interval_s,
        // Additive.
        "hardware_share": share,
        "migration": migration,
        "boards": snap.links,
        "tick": snap.tick,
        "unix_s": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// Counters, shared with the runtime's stats.
#[derive(Debug, Default)]
pub struct DemandStats {
    pub sent: AtomicU64,
    pub failed: AtomicU64,
    pub last_error: Mutex<Option<String>>,
}

/// The reporting thread.
pub struct DemandReporter {
    stop: Arc<AtomicBool>,
}

impl DemandReporter {
    pub fn spawn(
        cfg: DemandReportConfig,
        snapshot: Arc<Mutex<Option<DemandSnapshot>>>,
        stats: Arc<DemandStats>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("fpaa-demand".into())
            .spawn(move || report_loop(cfg, snapshot, stats, s))?;
        Ok(Self { stop })
    }
}

impl Drop for DemandReporter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn report_loop(
    cfg: DemandReportConfig,
    snapshot: Arc<Mutex<Option<DemandSnapshot>>>,
    stats: Arc<DemandStats>,
    stop: Arc<AtomicBool>,
) {
    // The reason is recorded before the failure is counted: whoever reads a
    // count that includes it (`OrchestratorHandle::stats` loads the count,
    // then takes this lock) also reads why.
    let fail = |e: String| {
        *stats.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
        stats.failed.fetch_add(1, Ordering::Relaxed);
    };
    let http = match reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(h) => h,
        Err(e) => {
            fail(format!("http client: {e}"));
            return;
        }
    };
    let catalogue = Catalogue::builtin(1.0, (2.0, 100.0));
    let url = format!(
        "{}/api/ames/v1/fpaa/demand",
        cfg.hub_url.trim_end_matches('/')
    );
    let every = Duration::from_secs_f64(cfg.interval_s.clamp(0.05, 3600.0));
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(20).min(every));
        if last.elapsed() < every {
            continue;
        }
        last = Instant::now();
        let snap = snapshot.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let Some(snap) = snap else {
            continue;
        };
        let body = report_body(&cfg, &snap, &catalogue);
        let mut req = http.post(&url).json(&body);
        if let Some(path) = &cfg.token_file {
            match std::fs::read_to_string(path) {
                Ok(t) => req = req.bearer_auth(t.trim()),
                Err(e) => {
                    fail(format!("hub token {}: {e}", path.display()));
                    continue;
                }
            }
        }
        match req.send() {
            Ok(r) if r.status().is_success() => {
                stats.sent.fetch_add(1, Ordering::Relaxed);
            }
            Ok(r) => {
                // The hub says why (its `detail`), so a contract mismatch is
                // diagnosable from the node's stats alone.
                let status = r.status();
                let detail: String = r
                    .text()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(240)
                    .collect();
                fail(if detail.is_empty() {
                    format!("hub answered {status}")
                } else {
                    format!("hub answered {status}: {detail}")
                })
            }
            Err(e) => fail(e.without_url().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::BoardLink;

    #[test]
    fn body_has_the_contract_fields_and_counts_software_kernels() {
        let cfg = DemandReportConfig {
            hub_url: "http://hub".into(),
            token_file: None,
            node_id: "cpu_b_mpi0".into(),
            host: "cpu-b".into(),
            brain_id: "brain-a".into(),
            interval_s: 30.0,
            software_kernel_instances: [("active_dendrite".to_string(), 3)].into_iter().collect(),
        };
        let mut snap = DemandSnapshot {
            tick: 99,
            layers_total: 4,
            layers_fpaa_served: 1,
            layers_wanting_fpaa_unserved: 2,
            ..DemandSnapshot::default()
        };
        snap.kernels_wanted.insert("fpaa_rhythm".into(), 3);
        snap.hardware_share
            .insert("fpaa_rhythm".into(), HardwareShare::new(1, 4));
        snap.links.push(BoardLink {
            board_id: "pika-board".into(),
            host: "pika-host".into(),
            endpoint: Some("http://pika-host:7980".into()),
            same_host: false,
            rtt_ms: Some(1.23456),
            usable: true,
            hardware: true,
            slots: 4,
        });
        let b = report_body(&cfg, &snap, &Catalogue::builtin(1.0, (2.0, 100.0)));
        for k in [
            "node_id",
            "host",
            "network_id",
            "layers_total",
            "layers_fpaa_served",
            "layers_wanting_fpaa_unserved",
            "kernels_wanted",
            "rtt_ms_to_boards",
            "interval_s",
        ] {
            assert!(b.get(k).is_some(), "missing {k}");
        }
        assert!(b.get("brain_id").is_none(), "one name for the network");
        assert_eq!(b["kernels_wanted"]["fpaa_rhythm"], 3);
        assert_eq!(b["kernels_wanted"]["active_dendrite"], 3);
        assert_eq!(b["kernels_wanted"]["synaptic_filter"], 0, "listed at zero");
        assert_eq!(b["rtt_ms_to_boards"]["pika-board"], 1.235);
        assert_eq!(b["hardware_share"]["fpaa_rhythm"]["share"], 0.25);
        assert_eq!(b["hardware_share"]["active_dendrite"]["total"], 3);
        assert_eq!(b["hardware_share"]["active_dendrite"]["hardware"], 0);
        assert_eq!(b["migration"]["fpaa_rhythm"]["stage"], "software");
        assert_eq!(b["migration"]["fpaa_rhythm"]["next_stage"], "fpaa_verified");
        assert_eq!(
            b["migration"]["active_dendrite"]["fidelity_gate"]["verdict"]["verdict"],
            "not_tested"
        );
    }
}
