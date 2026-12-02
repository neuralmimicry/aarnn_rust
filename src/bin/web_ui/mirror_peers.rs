// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mirrored-exchange state shared between gateway processes.
//!
//! Production runs two `web_ui` processes from one image against one
//! orchestrator. The public web UI serves the ingress: the Webots robot
//! streams its senses through `/api/simulation/aer/inject` and reads
//! `/api/activity` there. The cluster-internal control API is where Gail
//! mirrors LLM exchanges (`/api/llm/mirror`); its learned output decoder
//! lives under that process's runtime root, so the mirror stays there.
//! [`MirrorActivity`](crate::mirror_activity::MirrorActivity) is in-process,
//! so on its own the web UI never saw Gail's exchanges and never deferred the
//! robot.
//!
//! The control API now exports its own state on [`EXPORT_PATH`] (opt-in,
//! `--export-mirror-activity`), and the web UI reads every peer listed in
//! `--mirror-activity-peers` and merges the answers with its own state
//! ([`merge_status`]). The merged state drives both the simulation-ingress
//! deferral and the `llm_mirror` field of `/api/activity`.
//!
//! Peer reads are bounded: one request per peer and network per cache window,
//! shared by every caller in that window (a burst of robot frames makes one
//! call), each with a short timeout, and no lock is held across the call.
//! A peer that cannot be read fails open. It contributes nothing, so the
//! robot keeps exploring, and the merged status counts it in `peer_errors`.
//! Deferring on an unreachable peer would stop the robot whenever the control
//! API restarts or is slow, and the deferral exists to keep the brain's
//! answer clean, not for safety.

use crate::mirror_activity::MirrorStatus;
use crate::single_flight::SingleFlightCache;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Internal route on which a gateway exports its own mirror state. It is
/// outside `/api`, so the user-auth layer does not apply, and it is served
/// only with `--export-mirror-activity`.
pub(crate) const EXPORT_PATH: &str = "/internal/llm-mirror/activity";
/// Longest `network_id` the export route answers for.
pub(crate) const MAX_NETWORK_ID_BYTES: usize = 256;
/// Budget for one peer read, connection included. Peers are in-cluster.
pub(crate) const PEER_TIMEOUT: Duration = Duration::from_millis(300);
/// How long one peer reading serves every caller for a network. Peer state
/// reaches the robot at most this much later than it changes.
pub(crate) const PEER_CACHE_TTL: Duration = Duration::from_millis(250);
/// At most one peer-failure warning per interval.
const PEER_WARNING_INTERVAL: Duration = Duration::from_secs(60);
/// Bound on a peer's retry hint, so a faulty peer cannot park the robot.
const MAX_PEER_RETRY_MS: u64 = 30_000;
const MAX_CACHED_NETWORKS: usize = 256;

/// What the configured peers reported for one network.
#[derive(Clone, Debug, Default)]
pub(crate) struct PeerReading {
    statuses: Vec<MirrorStatus>,
    errors: u32,
}

/// Reads the mirror state that peer gateways export.
pub(crate) struct MirrorPeers {
    /// Canonical `scheme://host:port` base URLs.
    peers: Vec<String>,
    http: reqwest::Client,
    cache: SingleFlightCache<String, PeerReading>,
    warnings: Mutex<WarningLimiter>,
}

#[derive(Default)]
struct WarningLimiter {
    last: Option<Instant>,
    suppressed: u64,
    emitted: u64,
}

impl MirrorPeers {
    /// `peers` are canonical base URLs (see `canonical_cluster_target`).
    pub(crate) fn new(peers: Vec<String>) -> Result<Self, String> {
        Self::with_timing(peers, PEER_TIMEOUT, PEER_CACHE_TTL)
    }

    pub(crate) fn with_timing(
        peers: Vec<String>,
        timeout: Duration,
        cache_ttl: Duration,
    ) -> Result<Self, String> {
        // Peers are cluster-internal; a proxy would only add latency to a
        // 300 ms budget.
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(timeout)
            .timeout(timeout)
            .build()
            .map_err(|error| format!("cannot build mirror peer client: {error}"))?;
        Ok(Self {
            peers,
            http,
            cache: SingleFlightCache::new(cache_ttl, MAX_CACHED_NETWORKS),
            warnings: Mutex::new(WarningLimiter::default()),
        })
    }

    pub(crate) fn peers(&self) -> &[String] {
        &self.peers
    }

    /// `local` merged with every peer's state for `network_id`.
    pub(crate) async fn merged_status(
        &self,
        local: MirrorStatus,
        network_id: &str,
    ) -> MirrorStatus {
        let reading = self
            .cache
            .get_or_fetch(&network_id.to_owned(), || self.read_peers(network_id))
            .await;
        merge_status(local, &reading)
    }

    async fn read_peers(&self, network_id: &str) -> PeerReading {
        let results = futures_util::future::join_all(
            self.peers
                .iter()
                .map(|peer| self.read_peer(peer, network_id)),
        )
        .await;
        let mut reading = PeerReading::default();
        for (peer, result) in self.peers.iter().zip(results) {
            match result {
                Ok(status) => reading.statuses.push(status),
                Err(error) => {
                    reading.errors += 1;
                    self.warn(peer, &error);
                }
            }
        }
        reading
    }

    async fn read_peer(&self, peer: &str, network_id: &str) -> Result<MirrorStatus, String> {
        let url = reqwest::Url::parse_with_params(
            &format!("{peer}{EXPORT_PATH}"),
            &[("network_id", network_id)],
        )
        .map_err(|error| format!("invalid peer URL: {error}"))?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        response
            .json::<MirrorStatus>()
            .await
            .map_err(|error| format!("unreadable status: {error}"))
    }

    fn warn(&self, peer: &str, error: &str) {
        let now = Instant::now();
        let mut limiter = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        if limiter
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < PEER_WARNING_INTERVAL)
        {
            limiter.suppressed += 1;
            return;
        }
        let suppressed = std::mem::take(&mut limiter.suppressed);
        limiter.last = Some(now);
        limiter.emitted += 1;
        drop(limiter);
        eprintln!(
            "[warn] llm mirror peer {peer} unreadable ({error}); failing open, so its exchanges \
             do not defer simulation input; {suppressed} further peer failures since the last warning"
        );
    }

    #[cfg(test)]
    fn warnings_emitted(&self) -> u64 {
        self.warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .emitted
    }
}

/// Combines this gateway's state with its peers': active if any is active,
/// in-flight exchanges summed, the longest retry hint and hold, and the
/// shortest known idle time. Peers that could not be read are counted in
/// `peer_errors` and otherwise ignored (fail open).
pub(crate) fn merge_status(local: MirrorStatus, reading: &PeerReading) -> MirrorStatus {
    let mut merged = local;
    for peer in &reading.statuses {
        merged.active |= peer.active;
        merged.in_flight = merged.in_flight.saturating_add(peer.in_flight);
        merged.idle_ms = match (merged.idle_ms, peer.idle_ms) {
            (Some(ours), Some(theirs)) => Some(ours.min(theirs)),
            (ours, theirs) => ours.or(theirs),
        };
        merged.hold_ms = merged.hold_ms.max(peer.hold_ms);
        if peer.active {
            // An active peer always yields a positive, bounded hint.
            let retry = peer.retry_after_ms.clamp(1, MAX_PEER_RETRY_MS);
            merged.retry_after_ms = merged.retry_after_ms.max(retry);
        }
    }
    merged.peer_errors = Some(reading.errors);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Query, routing::get};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn status(active: bool, in_flight: u32, idle_ms: Option<u64>, retry: u64) -> MirrorStatus {
        MirrorStatus {
            active,
            in_flight,
            idle_ms,
            hold_ms: 3_000,
            retry_after_ms: retry,
            peer_errors: None,
        }
    }

    fn reading(statuses: Vec<MirrorStatus>, errors: u32) -> PeerReading {
        PeerReading { statuses, errors }
    }

    #[test]
    fn an_active_peer_makes_the_network_active() {
        let local = status(false, 0, Some(9_000), 0);
        let merged = merge_status(local, &reading(vec![status(true, 2, Some(1_000), 500)], 0));
        assert!(merged.active);
        assert_eq!(merged.in_flight, 2);
        assert_eq!(merged.idle_ms, Some(1_000));
        assert_eq!(merged.retry_after_ms, 500);
        assert_eq!(merged.peer_errors, Some(0));
    }

    #[test]
    fn merge_takes_any_active_summed_in_flight_max_retry_and_min_idle() {
        let local = status(true, 1, None, 500);
        let merged = merge_status(
            local,
            &reading(
                vec![
                    status(true, 1, Some(4_000), 2_400),
                    status(false, 0, Some(700), 0),
                ],
                0,
            ),
        );
        assert!(merged.active);
        assert_eq!(merged.in_flight, 2);
        assert_eq!(merged.retry_after_ms, 2_400);
        assert_eq!(merged.idle_ms, Some(700));
    }

    #[test]
    fn idle_everywhere_stays_idle() {
        let merged = merge_status(
            status(false, 0, None, 0),
            &reading(vec![status(false, 0, None, 0)], 0),
        );
        assert!(!merged.active);
        assert_eq!(merged.idle_ms, None);
        assert_eq!(merged.retry_after_ms, 0);
    }

    #[test]
    fn unreadable_peers_fail_open_and_are_counted() {
        let local = status(false, 0, Some(9_000), 0);
        let merged = merge_status(local.clone(), &reading(Vec::new(), 2));
        assert!(!merged.active, "an unreachable peer never defers");
        assert_eq!(merged.peer_errors, Some(2));
        assert_eq!(
            MirrorStatus {
                peer_errors: None,
                ..merged
            },
            local
        );
    }

    #[test]
    fn a_faulty_peer_retry_hint_is_bounded() {
        let merged = merge_status(
            status(false, 0, None, 0),
            &reading(vec![status(true, 0, Some(1), u64::MAX)], 0),
        );
        assert_eq!(merged.retry_after_ms, MAX_PEER_RETRY_MS);
        let merged = merge_status(
            status(false, 0, None, 0),
            &reading(vec![status(true, 0, Some(1), 0)], 0),
        );
        assert_eq!(merged.retry_after_ms, 1, "active always means retry > 0");
    }

    #[test]
    fn exported_status_omits_peer_errors() {
        let exported = serde_json::to_value(status(true, 1, None, 500)).unwrap();
        assert!(exported.get("peer_errors").is_none(), "{exported}");
        let merged = merge_status(status(false, 0, None, 0), &reading(Vec::new(), 1));
        assert_eq!(serde_json::to_value(merged).unwrap()["peer_errors"], 1);
    }

    /// A peer that answers `status` for every network and counts requests.
    async fn fake_peer(status: MirrorStatus, delay: Duration) -> (String, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let app = Router::new().route(
            EXPORT_PATH,
            get(move |Query(query): Query<HashMap<String, String>>| {
                let status = status.clone();
                let seen = Arc::clone(&seen);
                async move {
                    assert!(query.contains_key("network_id"));
                    seen.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    Json(status)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), requests)
    }

    /// A loopback port with nothing listening.
    async fn closed_port() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_burst_of_frames_makes_one_peer_call_per_cache_window() {
        let (peer, requests) =
            fake_peer(status(true, 1, None, 500), Duration::from_millis(20)).await;
        let peers = Arc::new(
            MirrorPeers::with_timing(vec![peer], PEER_TIMEOUT, Duration::from_millis(1_000))
                .unwrap(),
        );
        let mut frames = Vec::new();
        for _ in 0..20 {
            let peers = Arc::clone(&peers);
            frames.push(tokio::spawn(async move {
                peers
                    .merged_status(status(false, 0, None, 0), "shared")
                    .await
            }));
        }
        for frame in frames {
            let merged = frame.await.unwrap();
            assert!(merged.active);
            assert_eq!(merged.peer_errors, Some(0));
        }
        assert_eq!(requests.load(Ordering::SeqCst), 1, "single flight");

        // Another network is read separately.
        peers
            .merged_status(status(false, 0, None, 0), "other")
            .await;
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        // After the window the peer is read again.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        peers
            .merged_status(status(false, 0, None, 0), "shared")
            .await;
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_peer_fails_open_and_warns_once_a_minute() {
        let (healthy, _) = fake_peer(status(false, 0, Some(5_000), 0), Duration::ZERO).await;
        let peers = MirrorPeers::with_timing(
            vec![closed_port().await, healthy],
            PEER_TIMEOUT,
            Duration::from_millis(1),
        )
        .unwrap();
        let local = status(false, 0, None, 0);
        let first = peers.merged_status(local.clone(), "shared").await;
        assert!(!first.active, "fail open");
        assert_eq!(first.peer_errors, Some(1));
        assert_eq!(first.idle_ms, Some(5_000), "the healthy peer still counts");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let second = peers.merged_status(local, "shared").await;
        assert_eq!(second.peer_errors, Some(1));
        assert_eq!(peers.warnings_emitted(), 1, "rate limited");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_peer_is_abandoned_at_the_timeout() {
        let (slow, _) = fake_peer(status(true, 1, None, 500), Duration::from_secs(5)).await;
        let peers = MirrorPeers::with_timing(
            vec![slow],
            Duration::from_millis(100),
            Duration::from_millis(1),
        )
        .unwrap();
        let started = Instant::now();
        let merged = peers
            .merged_status(status(false, 0, None, 0), "shared")
            .await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!merged.active, "a peer that times out does not defer");
        assert_eq!(merged.peer_errors, Some(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_without_the_export_route_fails_open() {
        // A gateway started without --export-mirror-activity answers 404.
        let app = Router::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let peers = MirrorPeers::with_timing(
            vec![format!("http://{addr}")],
            PEER_TIMEOUT,
            Duration::from_millis(1),
        )
        .unwrap();
        let merged = peers
            .merged_status(status(false, 0, None, 0), "shared")
            .await;
        assert!(!merged.active);
        assert_eq!(merged.peer_errors, Some(1));
    }
}
