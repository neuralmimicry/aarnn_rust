// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! When is a network busy answering a mirrored LLM exchange?
//!
//! Gail mirrors each LLM exchange into a network (`POST /api/llm/mirror`) and
//! reads the network's output back as the brain's answer. The same network
//! can also be embodied in the shared Webots world, where a robot streams its
//! senses through `POST /api/simulation/aer/inject` and acts on the output.
//! Mixing the two would let robot senses leak into the answer, and the robot
//! would act on activity evoked by text. So a mirrored exchange takes
//! priority: while one is in flight, and for a short hold afterwards, the
//! simulation ingress defers frames for that network and the robot pauses.
//! Between exchanges the robot explores.
//!
//! This tracker sees only the exchanges mirrored through its own process.
//! When Gail mirrors through a different gateway process from the one the
//! robot calls, `mirror_peers` carries the state across.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Per-network record of mirrored exchanges.
#[derive(Debug, Default)]
struct NetworkMirrorState {
    in_flight: u32,
    last_finished: Option<Instant>,
}

/// Tracks mirrored LLM exchanges per network and answers whether embodied
/// simulation input must wait.
#[derive(Debug)]
pub(crate) struct MirrorActivity {
    hold: Duration,
    networks: Mutex<HashMap<String, NetworkMirrorState>>,
}

/// Mirror state reported to simulation clients, and exported to peer
/// gateways (`mirror_peers`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MirrorStatus {
    /// A mirrored exchange is in flight or finished less than `hold_ms` ago.
    pub active: bool,
    /// Exchanges currently being stimulated into the network.
    pub in_flight: u32,
    /// Milliseconds since the last exchange finished; `None` before the
    /// first exchange since the gateway started.
    pub idle_ms: Option<u64>,
    pub hold_ms: u64,
    /// Suggested wait before the next simulation frame; 0 when idle.
    pub retry_after_ms: u64,
    /// Peer gateways whose state could not be read for this status. Absent
    /// when no peers are configured, and from a peer's own export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_errors: Option<u32>,
}

/// Marks one mirrored exchange as in flight until dropped, so an early
/// return or a panic in the stimulation path cannot leave the network busy.
pub(crate) struct MirrorGuard {
    activity: Arc<MirrorActivity>,
    network_id: String,
}

impl Drop for MirrorGuard {
    fn drop(&mut self) {
        self.activity.finish(&self.network_id, Instant::now());
    }
}

/// Retry hint while an exchange is still in flight: its duration is unknown,
/// so the client checks back after a short, fixed interval.
const IN_FLIGHT_RETRY_MS: u64 = 500;

impl MirrorActivity {
    pub(crate) fn new(hold: Duration) -> Self {
        Self {
            hold,
            networks: Mutex::new(HashMap::new()),
        }
    }

    /// Deferral is disabled when the hold is zero.
    pub(crate) fn enabled(&self) -> bool {
        !self.hold.is_zero()
    }

    pub(crate) fn begin(self: &Arc<Self>, network_id: &str) -> MirrorGuard {
        let mut networks = self.networks.lock().unwrap_or_else(|e| e.into_inner());
        networks.entry(network_id.to_owned()).or_default().in_flight += 1;
        MirrorGuard {
            activity: Arc::clone(self),
            network_id: network_id.to_owned(),
        }
    }

    fn finish(&self, network_id: &str, now: Instant) {
        let mut networks = self.networks.lock().unwrap_or_else(|e| e.into_inner());
        let state = networks.entry(network_id.to_owned()).or_default();
        state.in_flight = state.in_flight.saturating_sub(1);
        state.last_finished = Some(now);
    }

    pub(crate) fn status(&self, network_id: &str) -> MirrorStatus {
        self.status_at(network_id, Instant::now())
    }

    fn status_at(&self, network_id: &str, now: Instant) -> MirrorStatus {
        let hold_ms = duration_ms(self.hold);
        let networks = self.networks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = networks.get(network_id) else {
            return MirrorStatus {
                active: false,
                in_flight: 0,
                idle_ms: None,
                hold_ms,
                retry_after_ms: 0,
                peer_errors: None,
            };
        };
        let idle = state
            .last_finished
            .map(|finished| now.saturating_duration_since(finished));
        let (active, retry_after_ms) = if !self.enabled() {
            (false, 0)
        } else if state.in_flight > 0 {
            (true, IN_FLIGHT_RETRY_MS.min(hold_ms.max(1)))
        } else {
            match idle {
                Some(idle) if idle < self.hold => (true, duration_ms(self.hold - idle).max(1)),
                _ => (false, 0),
            }
        };
        MirrorStatus {
            active,
            in_flight: state.in_flight,
            idle_ms: idle.map(duration_ms),
            hold_ms,
            retry_after_ms,
            peer_errors: None,
        }
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_network_is_not_deferred() {
        let activity = MirrorActivity::new(Duration::from_secs(3));
        let status = activity.status("shared");
        assert!(!status.active);
        assert_eq!(status.idle_ms, None);
        assert_eq!(status.retry_after_ms, 0);
    }

    #[test]
    fn exchange_in_flight_then_hold_then_idle() {
        let activity = Arc::new(MirrorActivity::new(Duration::from_millis(3_000)));
        let guard = activity.begin("shared");
        let busy = activity.status("shared");
        assert!(busy.active);
        assert_eq!(busy.in_flight, 1);
        assert_eq!(busy.retry_after_ms, IN_FLIGHT_RETRY_MS);
        drop(guard);

        let finished = Instant::now();
        let held = activity.status_at("shared", finished + Duration::from_millis(1_000));
        assert!(held.active);
        assert_eq!(held.in_flight, 0);
        assert!(held.retry_after_ms <= 2_000 && held.retry_after_ms > 1_900);

        let idle = activity.status_at("shared", finished + Duration::from_millis(3_100));
        assert!(!idle.active);
        assert!(idle.idle_ms.unwrap() >= 3_000);
    }

    #[test]
    fn networks_are_tracked_independently() {
        let activity = Arc::new(MirrorActivity::new(Duration::from_secs(3)));
        let _guard = activity.begin("shared");
        assert!(activity.status("shared").active);
        assert!(!activity.status("other").active);
    }

    #[test]
    fn overlapping_exchanges_keep_the_network_busy_until_the_last_ends() {
        let activity = Arc::new(MirrorActivity::new(Duration::from_millis(1)));
        let first = activity.begin("shared");
        let second = activity.begin("shared");
        drop(first);
        assert!(activity.status("shared").active, "second still in flight");
        drop(second);
        std::thread::sleep(Duration::from_millis(5));
        assert!(!activity.status("shared").active);
    }

    #[test]
    fn zero_hold_never_defers() {
        let activity = Arc::new(MirrorActivity::new(Duration::ZERO));
        let _guard = activity.begin("shared");
        let status = activity.status("shared");
        assert!(!status.active);
        assert_eq!(status.in_flight, 1, "activity is still reported");
    }
}
