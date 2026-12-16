// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! N5: large networks are kept off the node that hosts the shared brain's
//! primary.
//!
//! Since the node work of PR-6, a co-hosted network's load no longer
//! stalls or thins the shared brain. Its stepping still costs the shared
//! brain, though. With both flies running beside it on one node, `nao_0`'s
//! step-gap p99 rose from 5-7 s to 8-10 s (15 Dec 2026 acceptance runs). The
//! shared brain serves the Webots NAO and the Gail interfaces, and Gail has
//! priority, so the orchestrator's placement prefers to put a large network
//! elsewhere:
//!
//! - **Protected networks** (`NM_PLACEMENT_PROTECTED_NETWORKS`, a comma
//!   list; default [`DEFAULT_PROTECTED`]: the production shared brain and its
//!   regrown successor). `none` turns N5 off; an empty value (what a
//!   template renders for an unset variable) means the default. A protected
//!   network is placed as before and is never moved for N5. The policy is
//!   logged once, at the orchestrator's first placement pass, with any value
//!   it could not parse.
//! - **Large networks**: a payload of at least `NM_PLACEMENT_LARGE_NETWORK_MB`
//!   (default 64 MiB), or at least `NM_PLACEMENT_LARGE_NETWORK_NEURONS`
//!   neurons (default 50,000). 0 turns that criterion off. The fly
//!   connectomes are about 330 MB each; the NAO body network is 2 MB.
//! - **The preference.** When placement chooses nodes for a large network,
//!   it leaves out every node that hosts a protected network's primary, as
//!   long as another candidate can take it ([`Room`]):
//!   - first the candidates with room now: the share of the node's memory
//!     headroom that its own load budget gives loads
//!     ([`crate::node_loads::usable_share_of_headroom`]) covers the network's
//!     whole load, less every load queued for that node and not yet reported
//!     applied;
//!   - else the candidates that could hold it once their queued loads are
//!     done, beside the runners those loads leave ([`room_for`]): their
//!     load budget queues it behind them, which pauses nothing that runs
//!     (loading must never block or pause the shared brain, so waiting in
//!     another node's queue beats sharing its node). An import under way
//!     counts with what it will give back ([`node_memory`]), and every
//!     queued load with what its runner keeps;
//!   - only when no other candidate could hold it at all does it share the
//!     protected node (one node, or every other node too small).
//!
//!   Every node of a network gets the whole payload and imports the whole
//!   network, whatever its share of the layers, so room is always judged for
//!   the whole load. A node that reports no memory limit (older workers)
//!   counts as having room now, and so does a node that runs the network or
//!   holds its placement (its own footprint is already in that node's
//!   memory, or queued for it).
//! - **Nothing moves for it.** The preference applies only to a choice
//!   placement makes anyway: a new network (registration, startup), a
//!   network whose owner was lost, or a replan. A node that runs the network
//!   or is already assigned to it is never left out, so N5 never moves a
//!   running network: a move would pause it for its handoff, or reload it
//!   from an older checkpoint. Placement keeps its stickiness, load grace
//!   and hysteresis as they are, so N5 adds no oscillation.

use std::collections::BTreeSet;

use crate::distributed::proto::Resources;

/// `NM_PLACEMENT_PROTECTED_NETWORKS`: comma list of the networks whose
/// primary's node large networks avoid.
pub const PROTECTED_ENV: &str = "NM_PLACEMENT_PROTECTED_NETWORKS";
/// `NM_PLACEMENT_LARGE_NETWORK_MB`: payload size from which a network is
/// large (0: size never makes a network large).
pub const LARGE_MB_ENV: &str = "NM_PLACEMENT_LARGE_NETWORK_MB";
/// `NM_PLACEMENT_LARGE_NETWORK_NEURONS`: neuron count from which a network
/// is large (0: the count never makes a network large).
pub const LARGE_NEURONS_ENV: &str = "NM_PLACEMENT_LARGE_NETWORK_NEURONS";

/// The production shared brain (`aarnn_native_node_brain_id` and
/// `continuum_shared_neuralmimicry_snn_network_id` in the swarmhpc
/// inventory) and its regrown successor (`shared_brain_seed`'s
/// `REGROW_NETWORK_ID`).
pub const DEFAULT_PROTECTED: [&str; 2] = ["neuralmimicry-shared-snn", "shared-brain-gen2"];
const DEFAULT_LARGE_MB: u64 = 64;
const DEFAULT_LARGE_NEURONS: u64 = 50_000;

/// Which networks are protected and which are large (see the module
/// documentation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSharing {
    pub protected: BTreeSet<String>,
    /// Payload bytes from which a network is large; 0: never by size.
    pub large_bytes: u64,
    /// Neurons from which a network is large; 0: never by count.
    pub large_neurons: u64,
    /// Values the environment gave that were not used as given, for the
    /// policy's log line.
    pub notes: Vec<String>,
}

impl Default for NodeSharing {
    fn default() -> Self {
        Self {
            protected: DEFAULT_PROTECTED
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            large_bytes: DEFAULT_LARGE_MB << 20,
            large_neurons: DEFAULT_LARGE_NEURONS,
            notes: Vec::new(),
        }
    }
}

impl NodeSharing {
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var(PROTECTED_ENV).ok().as_deref(),
            std::env::var(LARGE_MB_ENV).ok().as_deref(),
            std::env::var(LARGE_NEURONS_ENV).ok().as_deref(),
        )
    }

    fn parse(protected: Option<&str>, large_mb: Option<&str>, large_neurons: Option<&str>) -> Self {
        let defaults = Self::default();
        let mut notes = Vec::new();
        let listed = |value: &str| {
            value
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        };
        let protected = match protected.map(str::trim) {
            None => defaults.protected,
            Some(value) if value.eq_ignore_ascii_case("none") => BTreeSet::new(),
            // An unset variable rendered by a template: the default, not "off".
            Some(value) if listed(value).is_empty() => {
                notes.push(format!("{PROTECTED_ENV} is empty: the default list"));
                defaults.protected
            }
            Some(value) => listed(value),
        };
        let mut number = |name: &str, value: Option<&str>| {
            let value = value.map(str::trim).filter(|value| !value.is_empty())?;
            let parsed = value.parse::<u64>().ok();
            if parsed.is_none() {
                notes.push(format!("{name}={value:?} is not a number: the default"));
            }
            parsed
        };
        let large_bytes = number(LARGE_MB_ENV, large_mb)
            .map_or(defaults.large_bytes, |mb| mb.saturating_mul(1 << 20));
        let large_neurons =
            number(LARGE_NEURONS_ENV, large_neurons).unwrap_or(defaults.large_neurons);
        Self {
            protected,
            large_bytes,
            large_neurons,
            notes,
        }
    }

    /// The policy in one line, for the orchestrator's log.
    pub fn describe(&self) -> String {
        let mut line = if self.protected.is_empty() {
            format!("N5 node sharing is off ({PROTECTED_ENV}=none)")
        } else {
            format!(
                "N5 node sharing: large networks (payload >= {} MB or >= {} neurons; 0 = criterion off) are kept off the primary's node of {:?} while another node can take them ({PROTECTED_ENV}, {LARGE_MB_ENV}, {LARGE_NEURONS_ENV})",
                self.large_bytes >> 20,
                self.large_neurons,
                self.protected
            )
        };
        if !self.notes.is_empty() {
            line.push_str("; ");
            line.push_str(&self.notes.join("; "));
        }
        line
    }

    pub fn is_protected(&self, network_id: &str) -> bool {
        self.protected.contains(network_id)
    }

    /// Whether a network with this payload and neuron count is large.
    pub fn is_large(&self, payload_bytes: u64, neurons: u64) -> bool {
        (self.large_bytes > 0 && payload_bytes >= self.large_bytes)
            || (self.large_neurons > 0 && neurons >= self.large_neurons)
    }
}

/// What a node can still give a load, judged from its last heartbeat:
/// [`crate::node_loads::usable_share_of_headroom`] of its memory headroom.
/// `None` when it reports no memory limit (an older worker): unknown.
pub fn usable_memory(resources: &Resources) -> Option<u64> {
    (resources.memory_limit_bytes > 0).then(|| {
        crate::node_loads::usable_share_of_headroom(
            resources.memory_headroom_bytes,
            Some(resources.memory_limit_bytes),
        )
    })
}

/// A node's memory for loads, from its heartbeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeMemory {
    /// What loads may take now: [`usable_memory`].
    pub usable: u64,
    /// What the loads running on the node have already taken of the
    /// memory it had for loads, which they give back when they end (their
    /// runners then take their steady footprint, counted in
    /// [`QueuedLoads::steady`]).
    pub released: u64,
}

/// A node's memory for loads: [`usable_memory`] now, and what its running
/// loads will give back. `idle_usable` is its usable memory as of its last
/// heartbeat with no load running: what the running loads have taken is
/// the drop since then, at most their estimated peaks
/// (`load_bytes_running`). Without that sample (an orchestrator restarted
/// while the node loaded) they are taken to hold their whole peaks. A load
/// that ended while another ran is in neither the sample nor the queue, so
/// the sample can be high by its steady footprint; the peaks bound it.
/// `None` when the node reports no memory limit.
pub fn node_memory(resources: &Resources, idle_usable: Option<u64>) -> Option<NodeMemory> {
    let usable = usable_memory(resources)?;
    let released = if resources.loads_running > 0 {
        idle_usable
            .map_or(resources.load_bytes_running, |idle| {
                idle.saturating_sub(usable)
            })
            .min(resources.load_bytes_running)
    } else {
        0
    };
    Some(NodeMemory { usable, released })
}

/// The loads queued for a node and not yet reported applied (waiting,
/// fetching or importing), together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueuedLoads {
    /// Their estimated peaks, as the node's load budget charges them.
    pub peak: u64,
    /// What their runners keep once they are applied.
    pub steady: u64,
}

impl QueuedLoads {
    /// A load with this estimated peak and steady footprint (at most the
    /// peak; unknown: the peak).
    pub fn of(peak: u64, steady: Option<u64>) -> Self {
        Self {
            peak,
            steady: steady.map_or(peak, |steady| steady.min(peak)),
        }
    }
}

impl std::ops::Add for QueuedLoads {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            peak: self.peak.saturating_add(other.peak),
            steady: self.steady.saturating_add(other.steady),
        }
    }
}

/// Whether a node can take a large network's whole load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    /// Now: its usable memory covers the load beside the peaks of every
    /// load already queued for it (or it reports no memory limit, or it
    /// holds the network already).
    Now,
    /// Once its queued loads are done: its usable memory, with what its
    /// running loads give back and less what all its queued loads keep,
    /// covers the load. Its load budget queues it, and then starts it
    /// alone.
    Queued,
    /// Not even once its queued loads are done.
    Never,
}

/// The preference's answer for one placement of a large network.
#[derive(Clone, Debug, PartialEq)]
pub enum Preference {
    /// No candidate hosts a protected primary (or it may stay there): the
    /// candidates are unchanged.
    Unchanged,
    /// The nodes to place it on: the candidates that host no protected
    /// primary and have room now, else those that will have it once their
    /// queued loads are done (`queued`). `avoided`: the protected nodes left
    /// out.
    Avoided {
        candidates: Vec<(String, f32)>,
        avoided: Vec<String>,
        queued: bool,
    },
    /// No other candidate could ever take it (or there is none): it shares
    /// a protected node, candidates unchanged. `others`: the candidates that
    /// host no protected primary, all too small for it.
    Shared {
        protected: Vec<String>,
        others: Vec<String>,
    },
}

impl Preference {
    /// What the verdict decided: its kind and the protected nodes it is
    /// about, the same from pass to pass while the decision is, so the
    /// caller logs a verdict only when it changes; `None` for
    /// [`Preference::Unchanged`]. Which other nodes have room is left out:
    /// with three or more nodes it changes with every load.
    pub fn signature(&self) -> Option<String> {
        let sorted = |nodes: &[String]| {
            let mut nodes = nodes.iter().map(String::as_str).collect::<Vec<_>>();
            nodes.sort_unstable();
            nodes.join(",")
        };
        match self {
            Preference::Unchanged => None,
            Preference::Avoided { avoided, .. } => Some(format!("off [{}]", sorted(avoided))),
            Preference::Shared { protected, .. } => Some(format!("share [{}]", sorted(protected))),
        }
    }
}

/// N5 for one placement: `candidates` are the nodes placement would choose
/// from, `avoid` the nodes hosting a protected primary that this network
/// may be moved off (the caller leaves out nodes that run it or are
/// assigned to it), `room` whether a node can take its whole load.
pub fn prefer_off_protected(
    candidates: &[(String, f32)],
    avoid: &BTreeSet<String>,
    room: impl Fn(&str) -> Room,
) -> Preference {
    let protected = candidates
        .iter()
        .filter(|(node_id, _)| avoid.contains(node_id))
        .map(|(node_id, _)| node_id.clone())
        .collect::<Vec<_>>();
    if protected.is_empty() {
        return Preference::Unchanged;
    }
    let others = candidates
        .iter()
        .filter(|(node_id, _)| !avoid.contains(node_id))
        .map(|candidate| (candidate.clone(), room(&candidate.0)))
        .collect::<Vec<_>>();
    let with = |wanted: Room| {
        others
            .iter()
            .filter(|(_, room)| *room == wanted)
            .map(|(candidate, _)| candidate.clone())
            .collect::<Vec<_>>()
    };
    let now = with(Room::Now);
    if !now.is_empty() {
        return Preference::Avoided {
            candidates: now,
            avoided: protected,
            queued: false,
        };
    }
    let queued = with(Room::Queued);
    if !queued.is_empty() {
        return Preference::Avoided {
            candidates: queued,
            avoided: protected,
            queued: true,
        };
    }
    Preference::Shared {
        protected,
        others: others
            .into_iter()
            .map(|((node_id, _), _)| node_id)
            .collect(),
    }
}

/// Whether a node with `memory` for loads (`None`: unknown, no limit
/// reported) and `queued` loads queued for it can take a load whose peak
/// is `need`. Now: beside the queued loads' peaks, as its load budget
/// would admit it (an import under way is in `usable` in part as well, so
/// it counts twice until it ends, as in that budget: it errs toward
/// waiting). Queued: after them, beside the runners they leave. The load
/// budget starts the oldest waiting load alone even when it does not fit,
/// so a node judged by its peaks alone could take a load into memory
/// pressure behind a queue.
pub fn room_for(memory: Option<NodeMemory>, queued: QueuedLoads, need: u64) -> Room {
    let Some(memory) = memory else {
        return Room::Now;
    };
    if memory.usable.saturating_sub(queued.peak) >= need {
        return Room::Now;
    }
    let after = memory
        .usable
        .saturating_add(memory.released)
        .saturating_sub(queued.steady);
    if after >= need {
        Room::Queued
    } else {
        Room::Never
    }
}

/// Logs the policy once per process, at the orchestrator's first
/// placement pass.
pub fn log_policy_once(sharing: &NodeSharing) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        if sharing.notes.is_empty() {
            crate::nm_log!("[placement] {}", sharing.describe());
        } else {
            crate::nm_err!("[warn] [placement] {}", sharing.describe());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(ids: &[&str]) -> Vec<(String, f32)> {
        ids.iter()
            .enumerate()
            .map(|(index, id)| ((*id).to_owned(), 1.0 + index as f32))
            .collect()
    }

    fn nodes(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn the_policy_comes_from_the_environment() {
        let defaults = NodeSharing::parse(None, None, None);
        assert_eq!(defaults, NodeSharing::default());
        assert!(defaults.is_protected("neuralmimicry-shared-snn"));
        assert!(defaults.is_protected("shared-brain-gen2"));
        assert!(!defaults.is_protected("nao_0"));
        // The flies are large by size; the NAO body network is not.
        assert!(defaults.is_large(330 << 20, 0));
        assert!(!defaults.is_large(2 << 20, 3_000));
        assert!(defaults.is_large(2 << 20, 60_000), "large by neurons");

        let local = NodeSharing::parse(Some(" nao_0 , ,shared "), Some("100"), Some("0"));
        assert_eq!(local.protected, nodes(&["nao_0", "shared"]));
        assert_eq!(local.large_bytes, 100 << 20);
        assert!(
            !local.is_large(99 << 20, u64::MAX),
            "the count criterion is off"
        );
        assert!(local.is_large(100 << 20, 0));

        assert!(
            NodeSharing::parse(Some("none"), None, None)
                .protected
                .is_empty()
        );
        assert!(
            NodeSharing::parse(Some("none"), None, None)
                .notes
                .is_empty()
        );
        // An empty value is what a template renders for an unset variable:
        // the default list, with a note, never "off".
        for empty in ["", " ", " , "] {
            let rendered = NodeSharing::parse(Some(empty), Some(""), None);
            assert_eq!(
                rendered.protected,
                NodeSharing::default().protected,
                "{empty:?}"
            );
            assert_eq!(rendered.large_bytes, DEFAULT_LARGE_MB << 20);
            assert_eq!(rendered.notes.len(), 1, "{:?}", rendered.notes);
        }
        let unparsed = NodeSharing::parse(None, Some("big"), Some("many"));
        assert_eq!(unparsed.large_bytes, DEFAULT_LARGE_MB << 20);
        assert_eq!(unparsed.large_neurons, DEFAULT_LARGE_NEURONS);
        assert_eq!(unparsed.notes.len(), 2, "{:?}", unparsed.notes);
        let line = unparsed.describe();
        assert!(line.contains("\"big\" is not a number"), "{line}");
        assert!(
            NodeSharing::parse(Some("none"), None, None)
                .describe()
                .contains("off")
        );
    }

    #[test]
    fn a_large_network_avoids_the_protected_node_when_another_has_room() {
        let all = candidates(&["node-a", "node-b", "node-c"]);
        let avoid = nodes(&["node-a"]);
        assert_eq!(
            prefer_off_protected(&all, &avoid, |_| Room::Now),
            Preference::Avoided {
                candidates: all[1..].to_vec(),
                avoided: vec!["node-a".to_owned()],
                queued: false,
            }
        );
        // The nodes with room now come first.
        let room = |node: &str| {
            if node == "node-b" {
                Room::Queued
            } else {
                Room::Now
            }
        };
        assert_eq!(
            prefer_off_protected(&all, &avoid, room),
            Preference::Avoided {
                candidates: vec![all[2].clone()],
                avoided: vec!["node-a".to_owned()],
                queued: false,
            }
        );
        // A node busy with other loads that could take it once they are done
        // is still preferred to the protected node: its load budget queues it.
        let busy = |node: &str| {
            if node == "node-b" {
                Room::Queued
            } else {
                Room::Never
            }
        };
        assert_eq!(
            prefer_off_protected(&all, &avoid, busy),
            Preference::Avoided {
                candidates: vec![all[1].clone()],
                avoided: vec!["node-a".to_owned()],
                queued: true,
            }
        );
    }

    #[test]
    fn room_is_judged_for_the_whole_load_now_or_after_the_queue() {
        let gib = 1u64 << 30;
        let idle = |usable| {
            Some(NodeMemory {
                usable,
                released: 0,
            })
        };
        let queued = |peak, steady| QueuedLoads::of(peak, Some(steady));
        assert_eq!(
            room_for(None, queued(9 * gib, 9 * gib), 4 * gib),
            Room::Now,
            "no limit reported"
        );
        assert_eq!(
            room_for(idle(8 * gib), queued(4 * gib, 2 * gib), 4 * gib),
            Room::Now
        );
        // Not beside a queued 5 GiB peak, but beside the 2 GiB it keeps.
        assert_eq!(
            room_for(idle(8 * gib), queued(5 * gib, 2 * gib), 4 * gib),
            Room::Queued
        );
        // Review of #155, round 2, item 2: what the queued loads keep counts
        // once they are done.
        assert_eq!(
            room_for(idle(8 * gib), queued(5 * gib, 5 * gib), 4 * gib),
            Room::Never
        );
        assert_eq!(
            room_for(idle(3 * gib), QueuedLoads::default(), 4 * gib),
            Room::Never
        );
        // Round 2, item 1: an import under way has taken 4 GiB of the node's
        // memory and gives back all but the 1 GiB its runner keeps.
        let importing = Some(NodeMemory {
            usable: 3 * gib,
            released: 4 * gib,
        });
        assert_eq!(
            room_for(importing, queued(4 * gib, gib), 4 * gib),
            Room::Queued
        );
        assert_eq!(
            room_for(
                Some(NodeMemory {
                    usable: 3 * gib,
                    released: 0
                }),
                queued(4 * gib, gib),
                4 * gib
            ),
            Room::Never,
            "without what the import gives back"
        );
        // An unknown steady footprint counts as the whole peak.
        assert_eq!(QueuedLoads::of(4 * gib, None).steady, 4 * gib);
        assert_eq!(QueuedLoads::of(4 * gib, Some(9 * gib)).steady, 4 * gib);
    }

    #[test]
    fn what_running_loads_give_back_is_what_they_took_since_the_node_was_idle() {
        let gib = 1u64 << 30;
        let limit = 32 * gib;
        let warn = crate::monitor::memory_warn_band_bytes(Some(limit));
        // Headroom whose usable share is `usable`.
        let headroom = |usable: u64| warn + usable / 80 * 100;
        let resources = |usable, loads_running, load_bytes_running| Resources {
            memory_limit_bytes: limit,
            memory_headroom_bytes: headroom(usable),
            loads_running,
            load_bytes_running,
            ..Default::default()
        };
        let now = |r: &Resources| usable_memory(r).expect("a limit");
        // Nothing running: nothing to give back, whatever the sample.
        let idle = resources(8 * gib, 0, 0);
        assert_eq!(
            node_memory(&idle, Some(12 * gib)).map(|m| m.released),
            Some(0)
        );
        // An import with a 4 GiB peak has taken 3 GiB since the idle sample.
        let busy = resources(5 * gib, 1, 4 * gib);
        let sample = now(&busy) + 3 * gib;
        assert_eq!(
            node_memory(&busy, Some(sample)),
            Some(NodeMemory {
                usable: now(&busy),
                released: 3 * gib
            })
        );
        // At most its peak (the sample predates other growth too).
        assert_eq!(
            node_memory(&busy, Some(now(&busy) + 9 * gib)).map(|m| m.released),
            Some(4 * gib)
        );
        // A sample below the current memory: nothing taken.
        assert_eq!(node_memory(&busy, Some(gib)).map(|m| m.released), Some(0));
        // No sample: the whole peak.
        assert_eq!(node_memory(&busy, None).map(|m| m.released), Some(4 * gib));
        // No limit reported: unknown.
        assert_eq!(node_memory(&Resources::default(), None), None);
    }

    #[test]
    fn a_large_network_shares_the_protected_node_when_no_other_fits() {
        let avoid = nodes(&["node-a"]);
        // One node.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a"]), &avoid, |_| Room::Now),
            Preference::Shared {
                protected: vec!["node-a".to_owned()],
                others: Vec::new(),
            }
        );
        // Another node, too small for it even with nothing else loading.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a", "node-b"]), &avoid, |node| {
                if node == "node-a" {
                    Room::Now
                } else {
                    Room::Never
                }
            }),
            Preference::Shared {
                protected: vec!["node-a".to_owned()],
                others: vec!["node-b".to_owned()],
            }
        );
        // No protected node among the candidates, or none to avoid.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-b"]), &avoid, |_| Room::Never),
            Preference::Unchanged
        );
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a", "node-b"]), &BTreeSet::new(), |_| {
                Room::Now
            }),
            Preference::Unchanged
        );
    }

    #[test]
    fn a_verdict_signature_changes_only_with_the_decision() {
        let avoid = nodes(&["node-a"]);
        let three = candidates(&["node-a", "node-b", "node-c"]);
        let ordered = prefer_off_protected(&three, &avoid, |_| Room::Now);
        let mut reversed = candidates(&["node-c", "node-b", "node-a"]);
        reversed[0].1 = 9.0;
        let reversed = prefer_off_protected(&reversed, &avoid, |_| Room::Now);
        assert_eq!(
            ordered.signature(),
            reversed.signature(),
            "node order and scores do not change it"
        );
        assert_eq!(ordered.signature().as_deref(), Some("off [node-a]"));
        // Which other nodes have room, and whether they queue it, changes
        // with every load on three or more nodes: not the decision.
        for room in [
            |node: &str| {
                if node == "node-c" {
                    Room::Never
                } else {
                    Room::Now
                }
            },
            |node: &str| {
                if node == "node-b" {
                    Room::Queued
                } else {
                    Room::Never
                }
            },
        ] {
            assert_eq!(
                prefer_off_protected(&three, &avoid, room).signature(),
                ordered.signature()
            );
        }
        let shared = prefer_off_protected(&candidates(&["node-a", "node-b"]), &avoid, |node| {
            if node == "node-a" {
                Room::Now
            } else {
                Room::Never
            }
        });
        assert_eq!(shared.signature().as_deref(), Some("share [node-a]"));
        assert_ne!(
            shared.signature(),
            ordered.signature(),
            "the decision changed"
        );
        assert_eq!(Preference::Unchanged.signature(), None);
    }

    #[test]
    fn room_is_the_load_budget_share_of_the_reported_headroom() {
        assert_eq!(
            usable_memory(&Resources::default()),
            None,
            "no limit reported"
        );
        let limit = 16u64 << 30;
        let roomy = Resources {
            memory_limit_bytes: limit,
            memory_headroom_bytes: 10 << 30,
            ..Default::default()
        };
        let usable = usable_memory(&roomy).expect("known");
        assert_eq!(
            usable,
            crate::node_loads::usable_share_of_headroom(10 << 30, Some(limit))
        );
        assert!(usable < 10 << 30 && usable > 4 << 30, "{usable}");
        let full = Resources {
            memory_limit_bytes: limit,
            memory_headroom_bytes: 512 << 20,
            ..Default::default()
        };
        assert_eq!(usable_memory(&full), Some(0));
    }
}
