// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Shadow feeds: a live network's external sensory input, copied to other
//! networks on the same engine whose outputs drive nothing.
//!
//! A regrown network can be given the same experience as the network it may
//! replace without being connected to anything: the orchestrator copies each
//! external sensory input of the source network to its shadow networks.
//! External input reaches the orchestrator by two paths, and both are copied:
//! - frames admitted through the placement-aware sensory ingress
//!   (`InjectExternalSensoryFrame`: the Webots robots' sensory frames);
//! - external sensory spike batches on the spike stream
//!   (`StreamSpikes` with the external sensory layer index: Gail's LLM
//!   mirror and AER injections through the web UI or control API).
//!
//! Only input the source admitted is copied: a frame its I/O bridge refused is
//! not, so both networks see the same experience.
//!
//! **The source's path is never blocked, slowed or reordered.** The copy is
//! offered after the source's own handling has finished (frame admitted,
//! batch staged and queued for relay) with a `try_send` into a bounded queue
//! of the shadow route; a full queue drops the copy and counts it. Each route
//! has one queue for spike batches and one for frames, so the robots' frame
//! stream cannot crowd Gail's mirror batches out. One drain task per route
//! delivers copies, a waiting batch before a waiting frame, each queue oldest
//! first, and each delivery bounded by [`DELIVERY_TIMEOUT`]. Shadow batches
//! use their own relay queues and drain tasks on the orchestrator, so a slow
//! or unreachable shadow owner never sits ahead of the source's relays.
//!
//! **The shadow sees what the source saw.** Each copy is reduced to the
//! source's first `sensory_channels` sensory channels (its sensory width),
//! decoded the way the source's I/O bridge decodes it, and delivered in sparse
//! form to the same channel indices of the shadow. A shadow may have more
//! sensory channels (a larger body); those receive nothing from the feed.
//!
//! **Outputs drive nothing.** A shadow network's outputs are produced and can
//! be read (`GetNetworkActivity`), but no robot binding or Gail bridge names
//! it, and it has no peripheral-input grant; that is configuration, not code
//! (docs/execplans/shared-brain-regrow-alongside.md).
//!
//! Configuration (orchestrator only, off when unset):
//! `NM_ORCHESTRATOR_SHADOW_FEEDS` holds JSON
//! `{"source": [{"network": "shadow", "sensory_channels": 32}]}`, or
//! `NM_ORCHESTRATOR_SHADOW_FEEDS_FILE` names a file holding the same JSON,
//! re-read every [`FILE_POLL_INTERVAL`] (an empty or missing file switches
//! every feed off without a restart). A malformed setting never stops the
//! orchestrator: it is logged as an `[alert]` and that entry, or the whole
//! setting, is ignored.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::distributed::EXTERNAL_SENSORY_LAYER_INDEX;
use crate::distributed::proto::{SensoryInputFrame, SpikeBatch};
use crate::spike_io::transport::spikes_from_transport;

/// Inline JSON form of the shadow feeds.
pub const SHADOW_FEEDS_ENV: &str = "NM_ORCHESTRATOR_SHADOW_FEEDS";
/// File form of the shadow feeds (takes precedence over the inline form).
pub const SHADOW_FEEDS_FILE_ENV: &str = "NM_ORCHESTRATOR_SHADOW_FEEDS_FILE";
/// Capacity of each of a route's two queues of copies awaiting delivery.
pub const SHADOW_FEED_QUEUE_ENV: &str = "NM_ORCHESTRATOR_SHADOW_FEED_QUEUE";
/// Default capacity of each queue of a route.
pub const DEFAULT_QUEUE_CAPACITY: usize = 64;
/// Largest accepted queue capacity per route.
pub const MAX_QUEUE_CAPACITY: usize = 1024;
/// Shadows one source may feed.
pub const MAX_SHADOWS_PER_SOURCE: usize = 4;
/// Largest accepted `sensory_channels`.
pub const MAX_SENSORY_CHANNELS: u64 = 1 << 20;
/// Bound on delivering one copy (readiness check, prepare and commit, or
/// relay queueing). A copy that takes longer is abandoned and counted.
pub const DELIVERY_TIMEOUT: Duration = Duration::from_secs(2);
/// How often the file form is re-read.
pub const FILE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Interval between a route's summary log lines while it is active.
pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(300);

/// One source network copied to one shadow network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowRoute {
    pub source: String,
    pub shadow: String,
    /// The source's sensory width: copies carry channels `0..sensory_channels`.
    pub sensory_channels: u32,
}

/// Parsed shadow-feed setting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowFeedConfig {
    pub routes: Vec<ShadowRoute>,
    /// Entries that were not understood (logged as `[alert]`s, ignored).
    pub rejected: Vec<String>,
}

impl ShadowFeedConfig {
    /// Parse the JSON form. Never fails: malformed JSON yields no routes and
    /// one rejection; a bad entry is rejected and the others are kept.
    ///
    /// Rules: a network cannot shadow itself; a shadow cannot also be a
    /// source (no chains); a shadow is fed by one source only; a source feeds
    /// at most [`MAX_SHADOWS_PER_SOURCE`] shadows; every entry names its
    /// `network` and the source's `sensory_channels`, and nothing else.
    pub fn parse(json: &str) -> Self {
        let trimmed = json.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let raw: BTreeMap<String, Value> = match serde_json::from_str(trimmed) {
            Ok(raw) => raw,
            Err(error) => {
                return Self {
                    routes: Vec::new(),
                    rejected: vec![format!(
                        "shadow feeds are not {{\"source\": [{{\"network\": \"shadow\", \"sensory_channels\": N}}]}}: {error}; every feed is off"
                    )],
                };
            }
        };
        let sources = raw
            .keys()
            .map(|source| source.trim().to_owned())
            .filter(|source| !source.is_empty())
            .collect::<BTreeSet<_>>();
        let mut parsed = Self::default();
        let mut fed_by = BTreeMap::<String, String>::new();
        for (source, value) in raw {
            let source = source.trim().to_owned();
            if source.is_empty() {
                parsed
                    .rejected
                    .push("shadow feeds: empty source network id".to_owned());
                continue;
            }
            let entries = match value {
                Value::Array(entries) => entries,
                other => vec![other],
            };
            let mut fed = 0usize;
            for entry in entries {
                let (shadow, sensory_channels) = match parse_entry(&entry) {
                    Ok(parsed_entry) => parsed_entry,
                    Err(reason) => {
                        parsed
                            .rejected
                            .push(format!("shadow feeds: source {source}: {entry}: {reason}"));
                        continue;
                    }
                };
                let refusal = if shadow == source {
                    Some("a network cannot shadow itself".to_owned())
                } else if sources.contains(&shadow) {
                    Some(format!(
                        "{shadow} is itself a source; chained feeds are not supported"
                    ))
                } else if let Some(other) = fed_by.get(&shadow) {
                    Some(format!("{shadow} is already fed by {other}"))
                } else if fed >= MAX_SHADOWS_PER_SOURCE {
                    Some(format!(
                        "a source feeds at most {MAX_SHADOWS_PER_SOURCE} shadows"
                    ))
                } else {
                    None
                };
                if let Some(reason) = refusal {
                    parsed
                        .rejected
                        .push(format!("shadow feeds: source {source}: {entry}: {reason}"));
                    continue;
                }
                fed_by.insert(shadow.clone(), source.clone());
                fed += 1;
                parsed.routes.push(ShadowRoute {
                    source: source.clone(),
                    shadow,
                    sensory_channels,
                });
            }
        }
        parsed
    }

    /// The inline setting (`NM_ORCHESTRATOR_SHADOW_FEEDS`); empty when unset.
    pub fn from_env() -> Self {
        match std::env::var(SHADOW_FEEDS_ENV) {
            Ok(json) => Self::parse(&json),
            Err(_) => Self::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// `[alert]` lines for a route whose networks the orchestrator does not
    /// run, or whose `sensory_channels` differs from the source's configured
    /// sensory width. Such a route is kept: the network may register later,
    /// and the width is the operator's statement of what the source sees.
    pub fn check_against(
        &self,
        configured_sensory_widths: &BTreeMap<String, usize>,
    ) -> Vec<String> {
        let mut alerts = Vec::new();
        for route in &self.routes {
            match configured_sensory_widths.get(&route.source) {
                None => alerts.push(format!(
                    "shadow feed {} -> {}: the source is not a configured network; nothing is copied until it registers",
                    route.source, route.shadow
                )),
                Some(&width) if width != route.sensory_channels as usize => {
                    alerts.push(format!(
                        "shadow feed {} -> {}: sensory_channels {} differs from the source's configured sensory width {}",
                        route.source, route.shadow, route.sensory_channels, width
                    ))
                }
                Some(_) => {}
            }
            if !configured_sensory_widths.contains_key(&route.shadow) {
                alerts.push(format!(
                    "shadow feed {} -> {}: the shadow is not a configured network; copies are counted as not ready until it registers",
                    route.source, route.shadow
                ));
            }
        }
        alerts
    }
}

fn parse_entry(entry: &Value) -> Result<(String, u32), String> {
    let Value::Object(fields) = entry else {
        return Err("an entry is {\"network\": \"shadow\", \"sensory_channels\": N}".to_owned());
    };
    if let Some(unknown) = fields
        .keys()
        .find(|key| !matches!(key.as_str(), "network" | "sensory_channels"))
    {
        return Err(format!("unknown field {unknown:?}"));
    }
    let shadow = fields
        .get("network")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|shadow| !shadow.is_empty())
        .ok_or_else(|| "missing \"network\" (the shadow network id)".to_owned())?;
    let sensory_channels = fields
        .get("sensory_channels")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            "missing \"sensory_channels\" (the source network's sensory width)".to_owned()
        })?;
    if sensory_channels == 0 || sensory_channels > MAX_SENSORY_CHANNELS {
        return Err(format!(
            "sensory_channels must be 1..={MAX_SENSORY_CHANNELS}"
        ));
    }
    Ok((shadow.to_owned(), sensory_channels as u32))
}

/// `NM_ORCHESTRATOR_SHADOW_FEED_QUEUE` (default [`DEFAULT_QUEUE_CAPACITY`],
/// clamped to 1..=[`MAX_QUEUE_CAPACITY`]).
pub fn queue_capacity_from_env() -> usize {
    std::env::var(SHADOW_FEED_QUEUE_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_QUEUE_CAPACITY)
        .clamp(1, MAX_QUEUE_CAPACITY)
}

/// One external sensory input of a source network, as received.
#[derive(Clone, Debug, PartialEq)]
pub enum ShadowInput {
    /// A frame admitted through the placement-aware sensory ingress.
    Frame(SensoryInputFrame),
    /// An external sensory spike batch received on the spike stream.
    Batch(SpikeBatch),
}

impl ShadowInput {
    pub fn network_id(&self) -> &str {
        match self {
            Self::Frame(frame) => &frame.network_id,
            Self::Batch(batch) => &batch.network_id,
        }
    }

    /// The copy delivered to `shadow`: channels `0..sensory_channels` of
    /// the input as the source decodes it, in sparse form.
    pub fn for_shadow(&self, shadow: &str, sensory_channels: u32) -> Self {
        match self {
            Self::Frame(frame) => Self::Frame(shadow_frame(frame, shadow, sensory_channels)),
            Self::Batch(batch) => Self::Batch(shadow_batch(batch, shadow, sensory_channels)),
        }
    }
}

/// Copy of an admitted sensory frame for `shadow`. The session, sequence and
/// step are kept (they identify the frame on the shadow's bridge, whose
/// identity also names the network); the source node is left for the
/// orchestrator to set. Sparse indices at or above `sensory_channels` are
/// dropped; a dense frame becomes the indices of its positive spikes below
/// `sensory_channels` (the sparse form carries no negative values).
pub fn shadow_frame(
    frame: &SensoryInputFrame,
    shadow: &str,
    sensory_channels: u32,
) -> SensoryInputFrame {
    let active_spike_indices = if frame.active_spike_indices_present {
        frame
            .active_spike_indices
            .iter()
            .copied()
            .filter(|index| *index < sensory_channels)
            .collect()
    } else {
        frame
            .spikes
            .iter()
            .take(sensory_channels as usize)
            .enumerate()
            .filter(|(_, spike)| (**spike as i8) > 0)
            .map(|(index, _)| index as u32)
            .collect()
    };
    SensoryInputFrame {
        schema_version: frame.schema_version,
        network_id: shadow.to_owned(),
        source_node_id: String::new(),
        session_id: frame.session_id.clone(),
        frame_sequence: frame.frame_sequence,
        step_index: frame.step_index,
        spikes: Vec::new(),
        active_spike_indices,
        active_spike_indices_present: true,
    }
}

/// Copy of an external sensory spike batch for `shadow`. The batch is decoded
/// exactly as the source's I/O bridge decodes it at the source's width
/// (`spikes_from_transport`; an undecodable payload is an all-zero frame
/// there too), then sent as the active indices.
pub fn shadow_batch(batch: &SpikeBatch, shadow: &str, sensory_channels: u32) -> SpikeBatch {
    let width = sensory_channels as usize;
    let spikes = spikes_from_transport(
        &batch.aer_payload,
        batch.aer_base,
        &batch.spike_indices,
        width,
    )
    .unwrap_or_else(|_| vec![0i8; width]);
    SpikeBatch {
        network_id: shadow.to_owned(),
        layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
        step_index: batch.step_index,
        spike_indices: spikes
            .iter()
            .enumerate()
            .filter(|(_, spike)| **spike > 0)
            .map(|(index, _)| index as u32)
            .collect(),
        is_backward: batch.is_backward,
        aer_payload: Vec::new(),
        aer_base: 0,
        membrane_v: Vec::new(),
    }
}

/// Counters of one route. `offered = enqueued + dropped_full +
/// dropped_closed`; every enqueued copy ends as `delivered`, `not_ready`,
/// `failed` or `timed_out`.
#[derive(Debug, Default)]
pub struct ShadowRouteCounters {
    pub offered: AtomicU64,
    pub enqueued: AtomicU64,
    pub dropped_full: AtomicU64,
    pub dropped_closed: AtomicU64,
    pub delivered: AtomicU64,
    /// The shadow had no ready owner (not registered, not placed, or not yet
    /// reported loaded): the copy was dropped without an RPC.
    pub not_ready: AtomicU64,
    pub failed: AtomicU64,
    pub timed_out: AtomicU64,
}

/// A snapshot of one route's counters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowRouteStats {
    pub source: String,
    pub shadow: String,
    pub sensory_channels: u32,
    pub queue_capacity: usize,
    pub offered: u64,
    pub enqueued: u64,
    pub dropped_full: u64,
    pub dropped_closed: u64,
    pub delivered: u64,
    pub not_ready: u64,
    pub failed: u64,
    pub timed_out: u64,
}

impl ShadowRouteStats {
    /// One log line.
    pub fn summary(&self) -> String {
        format!(
            "{} -> {}: offered={} enqueued={} delivered={} not_ready={} failed={} timed_out={} dropped_full={} dropped_closed={}",
            self.source,
            self.shadow,
            self.offered,
            self.enqueued,
            self.delivered,
            self.not_ready,
            self.failed,
            self.timed_out,
            self.dropped_full,
            self.dropped_closed
        )
    }
}

/// One route's sending ends: one queue per input kind, so the robots' frame
/// stream cannot crowd Gail's mirror batches out of a shadow's queue.
struct ShadowRouteHandle {
    route: ShadowRoute,
    queue_capacity: usize,
    batches: mpsc::Sender<ShadowInput>,
    frames: mpsc::Sender<ShadowInput>,
    counters: Arc<ShadowRouteCounters>,
}

/// The receiving end of one route, for its drain task.
pub struct ShadowRouteDrain {
    pub route: ShadowRoute,
    pub queue_capacity: usize,
    pub counters: Arc<ShadowRouteCounters>,
    batches: mpsc::Receiver<ShadowInput>,
    frames: mpsc::Receiver<ShadowInput>,
    batches_open: bool,
    frames_open: bool,
}

impl ShadowRouteDrain {
    /// The next copy to deliver: a waiting spike batch (Gail's mirror, AER
    /// injections) before a waiting frame, each queue oldest first. `None`
    /// once the route is removed and both queues are empty.
    pub async fn next(&mut self) -> Option<ShadowInput> {
        loop {
            tokio::select! {
                biased;
                batch = self.batches.recv(), if self.batches_open => match batch {
                    Some(input) => return Some(input),
                    None => self.batches_open = false,
                },
                frame = self.frames.recv(), if self.frames_open => match frame {
                    Some(input) => return Some(input),
                    None => self.frames_open = false,
                },
                else => return None,
            }
        }
    }
}

/// The installed routes (orchestrator).
#[derive(Default)]
pub struct ShadowFeeds {
    config: ShadowFeedConfig,
    routes: Vec<ShadowRouteHandle>,
}

impl ShadowFeeds {
    /// Build the routes of `config`, each with two queues (spike batches,
    /// frames) of `queue_capacity` copies. The caller spawns one drain task
    /// per returned drain; dropping these feeds closes their queues, and
    /// each drain ends once its queues are empty.
    pub fn build(config: ShadowFeedConfig, queue_capacity: usize) -> (Self, Vec<ShadowRouteDrain>) {
        let queue_capacity = queue_capacity.clamp(1, MAX_QUEUE_CAPACITY);
        let mut routes = Vec::with_capacity(config.routes.len());
        let mut drains = Vec::with_capacity(config.routes.len());
        for route in &config.routes {
            let (batch_sender, batch_receiver) = mpsc::channel(queue_capacity);
            let (frame_sender, frame_receiver) = mpsc::channel(queue_capacity);
            let counters = Arc::new(ShadowRouteCounters::default());
            routes.push(ShadowRouteHandle {
                route: route.clone(),
                queue_capacity,
                batches: batch_sender,
                frames: frame_sender,
                counters: counters.clone(),
            });
            drains.push(ShadowRouteDrain {
                route: route.clone(),
                queue_capacity,
                counters,
                batches: batch_receiver,
                frames: frame_receiver,
                batches_open: true,
                frames_open: true,
            });
        }
        (Self { config, routes }, drains)
    }

    /// The setting these feeds were built from.
    pub fn config(&self) -> &ShadowFeedConfig {
        &self.config
    }

    /// Whether `network_id` feeds any shadow.
    pub fn is_source(&self, network_id: &str) -> bool {
        self.routes
            .iter()
            .any(|handle| handle.route.source == network_id)
    }

    /// Offer one input of a source to its shadows. Never blocks or waits: a
    /// full queue drops the copy. Returns the number of copies enqueued.
    pub fn offer(&self, input: &ShadowInput) -> usize {
        let mut enqueued = 0usize;
        for handle in self
            .routes
            .iter()
            .filter(|handle| handle.route.source == input.network_id())
        {
            handle.counters.offered.fetch_add(1, Ordering::Relaxed);
            let queue = match input {
                ShadowInput::Batch(_) => &handle.batches,
                ShadowInput::Frame(_) => &handle.frames,
            };
            match queue.try_send(input.clone()) {
                Ok(()) => {
                    handle.counters.enqueued.fetch_add(1, Ordering::Relaxed);
                    enqueued += 1;
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    let dropped = handle.counters.dropped_full.fetch_add(1, Ordering::Relaxed) + 1;
                    if dropped.is_power_of_two() {
                        nm_err!(
                            "[warn] shadow feed {} -> {}: dropped {} copies at its full queue ({}); the source is unaffected",
                            handle.route.source,
                            handle.route.shadow,
                            dropped,
                            handle.queue_capacity
                        );
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    handle
                        .counters
                        .dropped_closed
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        enqueued
    }

    /// Every route's counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> Vec<ShadowRouteStats> {
        self.routes
            .iter()
            .map(|handle| route_stats(&handle.route, handle.queue_capacity, &handle.counters))
            .collect()
    }
}

/// A snapshot of `counters`.
pub fn route_stats(
    route: &ShadowRoute,
    queue_capacity: usize,
    counters: &ShadowRouteCounters,
) -> ShadowRouteStats {
    ShadowRouteStats {
        source: route.source.clone(),
        shadow: route.shadow.clone(),
        sensory_channels: route.sensory_channels,
        queue_capacity,
        offered: counters.offered.load(Ordering::Relaxed),
        enqueued: counters.enqueued.load(Ordering::Relaxed),
        dropped_full: counters.dropped_full.load(Ordering::Relaxed),
        dropped_closed: counters.dropped_closed.load(Ordering::Relaxed),
        delivered: counters.delivered.load(Ordering::Relaxed),
        not_ready: counters.not_ready.load(Ordering::Relaxed),
        failed: counters.failed.load(Ordering::Relaxed),
        timed_out: counters.timed_out.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(source: &str, shadow: &str, sensory_channels: u32) -> ShadowRoute {
        ShadowRoute {
            source: source.to_owned(),
            shadow: shadow.to_owned(),
            sensory_channels,
        }
    }

    fn frame(network_id: &str, indices: Option<Vec<u32>>, dense: Vec<u8>) -> SensoryInputFrame {
        SensoryInputFrame {
            schema_version: 1,
            network_id: network_id.to_owned(),
            source_node_id: "orchestrator".to_owned(),
            session_id: "nao".to_owned(),
            frame_sequence: 7,
            step_index: 7,
            spikes: dense,
            active_spike_indices_present: indices.is_some(),
            active_spike_indices: indices.unwrap_or_default(),
        }
    }

    #[test]
    fn unset_or_empty_settings_feed_nothing() {
        assert_eq!(ShadowFeedConfig::parse(""), ShadowFeedConfig::default());
        assert_eq!(
            ShadowFeedConfig::parse("  {} "),
            ShadowFeedConfig::default()
        );
    }

    #[test]
    fn a_route_names_its_shadow_and_the_source_width() {
        let parsed = ShadowFeedConfig::parse(
            r#"{"neuralmimicry-shared-snn": [{"network": "shared-brain-gen2", "sensory_channels": 32}]}"#,
        );
        assert!(parsed.rejected.is_empty(), "{:?}", parsed.rejected);
        assert_eq!(
            parsed.routes,
            vec![route("neuralmimicry-shared-snn", "shared-brain-gen2", 32)]
        );
        // A single object stands for a one-entry list.
        let single = ShadowFeedConfig::parse(
            r#"{"neuralmimicry-shared-snn": {"network": "shared-brain-gen2", "sensory_channels": 32}}"#,
        );
        assert_eq!(single.routes, parsed.routes);
    }

    #[test]
    fn malformed_json_switches_every_feed_off_without_failing() {
        let parsed = ShadowFeedConfig::parse("{not json");
        assert!(parsed.routes.is_empty());
        assert_eq!(parsed.rejected.len(), 1);
        assert!(parsed.rejected[0].contains("every feed is off"));
    }

    #[test]
    fn bad_entries_are_rejected_and_the_rest_kept() {
        let parsed = ShadowFeedConfig::parse(
            r#"{
                "a": [
                    {"network": "a", "sensory_channels": 4},
                    {"network": "b", "sensory_channels": 4},
                    {"network": "s1", "sensory_channels": 4},
                    {"network": "s2"},
                    {"network": "s3", "sensory_channels": 0},
                    {"network": "s4", "sensory_channels": 4, "channel_map": [1]},
                    "s5"
                ],
                "b": [{"network": "s1", "sensory_channels": 8}, {"network": "s6", "sensory_channels": 8}]
            }"#,
        );
        assert_eq!(
            parsed.routes,
            vec![route("a", "s1", 4), route("b", "s6", 8)],
            "rejected: {:?}",
            parsed.rejected
        );
        let reasons = parsed.rejected.join("\n");
        for expected in [
            "cannot shadow itself",
            "b is itself a source",
            "missing \"sensory_channels\"",
            "sensory_channels must be",
            "unknown field \"channel_map\"",
            "an entry is",
            "s1 is already fed by a",
        ] {
            assert!(reasons.contains(expected), "{expected:?} not in\n{reasons}");
        }
        assert_eq!(parsed.rejected.len(), 7);
    }

    #[test]
    fn a_source_feeds_a_bounded_number_of_shadows() {
        let entries = (0..=MAX_SHADOWS_PER_SOURCE)
            .map(|index| format!(r#"{{"network": "s{index}", "sensory_channels": 2}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let parsed = ShadowFeedConfig::parse(&format!(r#"{{"a": [{entries}]}}"#));
        assert_eq!(parsed.routes.len(), MAX_SHADOWS_PER_SOURCE);
        assert_eq!(parsed.rejected.len(), 1);
    }

    #[test]
    fn routes_are_checked_against_the_configured_networks() {
        let parsed = ShadowFeedConfig::parse(
            r#"{"old": [{"network": "new", "sensory_channels": 32}], "gone": [{"network": "other", "sensory_channels": 4}]}"#,
        );
        let widths = BTreeMap::from([("old".to_owned(), 30usize), ("new".to_owned(), 435usize)]);
        let alerts = parsed.check_against(&widths).join("\n");
        assert!(alerts.contains(
            "old -> new: sensory_channels 32 differs from the source's configured sensory width 30"
        ));
        assert!(alerts.contains("gone -> other: the source is not a configured network"));
        assert!(alerts.contains("gone -> other: the shadow is not a configured network"));
        let matching = BTreeMap::from([("old".to_owned(), 32usize), ("new".to_owned(), 435usize)]);
        let only_old =
            ShadowFeedConfig::parse(r#"{"old": [{"network": "new", "sensory_channels": 32}]}"#);
        assert!(only_old.check_against(&matching).is_empty());
    }

    #[test]
    fn a_frame_copy_keeps_its_identity_and_the_source_channels_only() {
        let sparse = frame("old", Some(vec![0, 31, 32, 200]), Vec::new());
        let copy = shadow_frame(&sparse, "new", 32);
        assert_eq!(copy.network_id, "new");
        assert_eq!(copy.source_node_id, "", "the orchestrator sets the source");
        assert_eq!(
            (
                copy.session_id.as_str(),
                copy.frame_sequence,
                copy.step_index
            ),
            ("nao", 7, 7)
        );
        assert!(copy.active_spike_indices_present);
        assert!(copy.spikes.is_empty());
        assert_eq!(copy.active_spike_indices, vec![0, 31]);

        // Dense frames become sparse; values past the width and negative
        // values (not representable sparsely) are not copied.
        let dense = frame("old", None, vec![1, 0, (-1i8) as u8, 1, 1]);
        let copy = shadow_frame(&dense, "new", 4);
        assert!(copy.active_spike_indices_present);
        assert_eq!(copy.active_spike_indices, vec![0, 3]);
    }

    #[test]
    fn a_batch_copy_is_decoded_like_the_source_bridge_decodes_it() {
        // A sender wider than the source (a 128-channel AER pattern; Gail's
        // mirror sends 32, its configured sensory_size) is decoded to the
        // source's 32 channels, and so is the copy.
        let mut pattern = vec![0i8; 128];
        for index in [1usize, 5, 31, 32, 64, 127] {
            pattern[index] = 1;
        }
        let exchange = crate::spike_io::transport::encode_exchange(1_000, 0, &pattern);
        let batch = SpikeBatch {
            network_id: "old".to_owned(),
            layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
            step_index: 0,
            spike_indices: exchange.spike_indices.clone(),
            is_backward: true,
            aer_payload: exchange.aer_payload.clone(),
            aer_base: exchange.aer_base,
            membrane_v: Vec::new(),
        };
        let source_view =
            spikes_from_transport(&batch.aer_payload, batch.aer_base, &batch.spike_indices, 32)
                .expect("decode");
        let copy = shadow_batch(&batch, "new", 32);
        assert_eq!(copy.network_id, "new");
        assert_eq!(copy.layer_index, EXTERNAL_SENSORY_LAYER_INDEX);
        assert!(copy.is_backward);
        assert!(copy.aer_payload.is_empty());
        assert_eq!(copy.spike_indices, vec![1, 5, 31]);
        // A wider shadow decodes the copy to the source's view, padded.
        let shadow_view =
            spikes_from_transport(&copy.aer_payload, copy.aer_base, &copy.spike_indices, 435)
                .expect("decode copy");
        assert_eq!(&shadow_view[..32], source_view.as_slice());
        assert!(shadow_view[32..].iter().all(|spike| *spike == 0));

        // Index-only batches are clipped the same way.
        let indices_only = SpikeBatch {
            aer_payload: Vec::new(),
            spike_indices: vec![3, 40],
            ..batch.clone()
        };
        assert_eq!(
            shadow_batch(&indices_only, "new", 32).spike_indices,
            vec![3]
        );
    }

    #[tokio::test]
    async fn offering_never_waits_and_counts_what_it_drops() {
        let config = ShadowFeedConfig {
            routes: vec![route("old", "new", 4)],
            rejected: Vec::new(),
        };
        let (feeds, mut drains) = ShadowFeeds::build(config, 2);
        assert!(feeds.is_source("old"));
        assert!(!feeds.is_source("new"));
        let input = ShadowInput::Frame(frame("old", Some(vec![1]), Vec::new()));
        let started = std::time::Instant::now();
        let enqueued = (0..1000).map(|_| feeds.offer(&input)).sum::<usize>();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "offering 1000 copies to a full queue took {:?}",
            started.elapsed()
        );
        assert_eq!(enqueued, 2, "the queue holds two copies");
        // Input of another network is not offered anywhere.
        assert_eq!(
            feeds.offer(&ShadowInput::Frame(frame(
                "other",
                Some(vec![1]),
                Vec::new()
            ))),
            0
        );
        let stats = feeds.stats();
        assert_eq!(stats.len(), 1);
        assert_eq!(
            (stats[0].offered, stats[0].enqueued, stats[0].dropped_full),
            (1000, 2, 998)
        );
        let mut drain = drains.pop().expect("one drain");
        assert_eq!(drain.route, route("old", "new", 4));
        assert_eq!(drain.next().await, Some(input.clone()));

        // Dropping the feeds closes the queues: the drain ends after the
        // copies already queued.
        drop(feeds);
        assert_eq!(drain.next().await, Some(input));
        assert_eq!(drain.next().await, None);
    }

    /// The robots' frames and Gail's mirror batches have separate queues: a
    /// frame stream that fills its queue does not drop a batch, and a
    /// waiting batch is delivered before waiting frames.
    #[tokio::test]
    async fn frames_never_crowd_out_mirror_batches() {
        let config = ShadowFeedConfig {
            routes: vec![route("old", "new", 4)],
            rejected: Vec::new(),
        };
        let (feeds, mut drains) = ShadowFeeds::build(config, 2);
        let frame = ShadowInput::Frame(frame("old", Some(vec![1]), Vec::new()));
        let batch = ShadowInput::Batch(SpikeBatch {
            network_id: "old".to_owned(),
            layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
            spike_indices: vec![2],
            ..Default::default()
        });
        for _ in 0..10 {
            feeds.offer(&frame);
        }
        assert_eq!(feeds.offer(&batch), 1, "the batch has its own queue");
        let stats = feeds.stats();
        assert_eq!(
            (stats[0].offered, stats[0].enqueued, stats[0].dropped_full),
            (11, 3, 8)
        );
        let mut drain = drains.pop().expect("one drain");
        assert_eq!(drain.next().await, Some(batch));
        assert_eq!(drain.next().await, Some(frame.clone()));
        assert_eq!(drain.next().await, Some(frame));
        drop(feeds);
        assert_eq!(drain.next().await, None);
    }

    #[test]
    fn a_closed_queue_counts_its_drops() {
        let config = ShadowFeedConfig {
            routes: vec![route("old", "new", 4)],
            rejected: Vec::new(),
        };
        let (feeds, drains) = ShadowFeeds::build(config, 4);
        drop(drains);
        let input = ShadowInput::Batch(SpikeBatch {
            network_id: "old".to_owned(),
            layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
            ..Default::default()
        });
        assert_eq!(feeds.offer(&input), 0);
        let stats = feeds.stats();
        assert_eq!((stats[0].offered, stats[0].dropped_closed), (1, 1));
    }

    #[test]
    fn queue_capacity_is_bounded() {
        let config = ShadowFeedConfig {
            routes: vec![route("old", "new", 4)],
            rejected: Vec::new(),
        };
        let (feeds, _drains) = ShadowFeeds::build(config.clone(), 0);
        assert_eq!(feeds.stats()[0].queue_capacity, 1);
        let (feeds, _drains) = ShadowFeeds::build(config, usize::MAX);
        assert_eq!(feeds.stats()[0].queue_capacity, MAX_QUEUE_CAPACITY);
    }
}
