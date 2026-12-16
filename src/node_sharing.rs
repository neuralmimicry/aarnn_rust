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
//!   regrown successor). An empty value or `none` turns N5 off. A protected
//!   network is placed as before and is never moved for N5.
//! - **Large networks**: a payload of at least `NM_PLACEMENT_LARGE_NETWORK_MB`
//!   (default 64 MiB), or at least `NM_PLACEMENT_LARGE_NETWORK_NEURONS`
//!   neurons (default 50,000). 0 turns that criterion off. The fly
//!   connectomes are about 330 MB each; the NAO body network is 2 MB.
//! - **The preference.** When placement chooses nodes for a large network,
//!   it leaves out every node that hosts a protected network's primary, as
//!   long as another candidate has the room. If none has, the network still
//!   shares the node (one node, or no other node with room). Room is the
//!   share of the node's memory headroom that its own load budget would give
//!   loads ([`crate::node_loads::usable_share_of_headroom`]), less what loads
//!   already sent to it and not yet reported will take. A node that reports
//!   no memory limit (older workers) counts as having room, and so does a
//!   node that runs the network or holds its placement (its own footprint
//!   is already in that node's memory, or promised to it).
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
        let protected = match protected.map(str::trim) {
            None => defaults.protected,
            Some(value) if value.eq_ignore_ascii_case("none") => BTreeSet::new(),
            Some(value) => value
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let number = |value: Option<&str>| value.and_then(|value| value.trim().parse::<u64>().ok());
        Self {
            protected,
            large_bytes: number(large_mb)
                .map_or(defaults.large_bytes, |mb| mb.saturating_mul(1 << 20)),
            large_neurons: number(large_neurons).unwrap_or(defaults.large_neurons),
        }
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

/// The preference's answer for one placement of a large network.
#[derive(Clone, Debug, PartialEq)]
pub enum Preference {
    /// No candidate hosts a protected primary (or it may stay there): the
    /// candidates are unchanged.
    Unchanged,
    /// The nodes to place it on: the candidates with room that host no
    /// protected primary. `avoided`: the protected nodes left out.
    Avoided {
        candidates: Vec<(String, f32)>,
        avoided: Vec<String>,
    },
    /// No other candidate has room (or there is none): it shares a
    /// protected node, candidates unchanged. `others`: the candidates that
    /// host no protected primary but have no room.
    Shared {
        protected: Vec<String>,
        others: Vec<String>,
    },
}

impl Preference {
    /// What the verdict decided, the same from pass to pass while the
    /// decision is (node order and scores left out), so the caller logs a
    /// verdict only when it changes; `None` for [`Preference::Unchanged`].
    pub fn signature(&self) -> Option<String> {
        let sorted = |nodes: &mut dyn Iterator<Item = &str>| {
            let mut nodes = nodes.collect::<Vec<_>>();
            nodes.sort_unstable();
            nodes.join(",")
        };
        match self {
            Preference::Unchanged => None,
            Preference::Avoided {
                candidates,
                avoided,
            } => Some(format!(
                "off [{}] onto [{}]",
                sorted(&mut avoided.iter().map(String::as_str)),
                sorted(&mut candidates.iter().map(|(node_id, _)| node_id.as_str()))
            )),
            Preference::Shared { protected, others } => Some(format!(
                "share [{}], no room on [{}]",
                sorted(&mut protected.iter().map(String::as_str)),
                sorted(&mut others.iter().map(String::as_str))
            )),
        }
    }
}

/// N5 for one placement: `candidates` are the nodes placement would choose
/// from, `avoid` the nodes hosting a protected primary that this network
/// may be moved off (the caller leaves out nodes that run it or are
/// assigned to it), `has_room` whether a node can take its load.
pub fn prefer_off_protected(
    candidates: &[(String, f32)],
    avoid: &BTreeSet<String>,
    has_room: impl Fn(&str) -> bool,
) -> Preference {
    let protected = candidates
        .iter()
        .filter(|(node_id, _)| avoid.contains(node_id))
        .map(|(node_id, _)| node_id.clone())
        .collect::<Vec<_>>();
    if protected.is_empty() {
        return Preference::Unchanged;
    }
    let (roomy, cramped): (Vec<_>, Vec<_>) = candidates
        .iter()
        .filter(|(node_id, _)| !avoid.contains(node_id))
        .cloned()
        .partition(|(node_id, _)| has_room(node_id));
    if roomy.is_empty() {
        return Preference::Shared {
            protected,
            others: cramped.into_iter().map(|(node_id, _)| node_id).collect(),
        };
    }
    Preference::Avoided {
        candidates: roomy,
        avoided: protected,
    }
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
            NodeSharing::parse(Some(""), None, None)
                .protected
                .is_empty()
        );
        let unparsed = NodeSharing::parse(None, Some("big"), Some("many"));
        assert_eq!(unparsed.large_bytes, DEFAULT_LARGE_MB << 20);
        assert_eq!(unparsed.large_neurons, DEFAULT_LARGE_NEURONS);
    }

    #[test]
    fn a_large_network_avoids_the_protected_node_when_another_has_room() {
        let all = candidates(&["node-a", "node-b", "node-c"]);
        let avoid = nodes(&["node-a"]);
        assert_eq!(
            prefer_off_protected(&all, &avoid, |_| true),
            Preference::Avoided {
                candidates: candidates(&["node-a", "node-b", "node-c"])[1..].to_vec(),
                avoided: vec!["node-a".to_owned()],
            }
        );
        // Only the nodes with room are kept.
        assert_eq!(
            prefer_off_protected(&all, &avoid, |node| node != "node-b"),
            Preference::Avoided {
                candidates: vec![all[2].clone()],
                avoided: vec!["node-a".to_owned()],
            }
        );
    }

    #[test]
    fn a_large_network_shares_the_protected_node_when_no_other_fits() {
        let avoid = nodes(&["node-a"]);
        // One node.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a"]), &avoid, |_| true),
            Preference::Shared {
                protected: vec!["node-a".to_owned()],
                others: Vec::new(),
            }
        );
        // Another node, without room.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a", "node-b"]), &avoid, |node| {
                node == "node-a"
            }),
            Preference::Shared {
                protected: vec!["node-a".to_owned()],
                others: vec!["node-b".to_owned()],
            }
        );
        // No protected node among the candidates, or none to avoid.
        assert_eq!(
            prefer_off_protected(&candidates(&["node-b"]), &avoid, |_| false),
            Preference::Unchanged
        );
        assert_eq!(
            prefer_off_protected(&candidates(&["node-a", "node-b"]), &BTreeSet::new(), |_| {
                true
            }),
            Preference::Unchanged
        );
    }

    #[test]
    fn a_verdict_signature_changes_only_with_the_decision() {
        let avoid = nodes(&["node-a"]);
        let ordered =
            prefer_off_protected(&candidates(&["node-a", "node-b", "node-c"]), &avoid, |_| {
                true
            });
        let mut reversed = candidates(&["node-c", "node-b", "node-a"]);
        reversed[0].1 = 9.0;
        let reversed = prefer_off_protected(&reversed, &avoid, |_| true);
        assert_eq!(
            ordered.signature(),
            reversed.signature(),
            "node order and scores do not change it"
        );
        assert_eq!(
            ordered.signature().as_deref(),
            Some("off [node-a] onto [node-b,node-c]")
        );
        let cramped = prefer_off_protected(
            &candidates(&["node-a", "node-b", "node-c"]),
            &avoid,
            |node| node != "node-c",
        );
        assert_ne!(ordered.signature(), cramped.signature(), "room changed");
        let shared = prefer_off_protected(&candidates(&["node-a", "node-b"]), &avoid, |node| {
            node == "node-a"
        });
        assert_eq!(
            shared.signature().as_deref(),
            Some("share [node-a], no room on [node-b]")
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
