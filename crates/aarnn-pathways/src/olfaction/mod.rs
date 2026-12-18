// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Nose-to-brain olfactory pathways, chosen by the body's biomimicry.
//!
//! The receptor surface is body-side (`aarnn_embodiment::olfaction`): the
//! world's odour field at the nose or antennae, one receptor type per
//! olfactory receptor neuron, sniff-gated (mammal) or continuous (insect).
//! ORNs are this pathway's sensors; everything after them is network cells.
//!
//! * [`primate`]: glomeruli -> olfactory bulb (mitral, tufted,
//!   periglomerular, granule) -> piriform cortex, olfactory tubercle,
//!   cortical amygdala and lateral entorhinal cortex.
//! * [`insect`]: antennal lobe (uniglomerular PNs, GABAergic LNs) -> mushroom
//!   body calyx (Kenyon cells, APL) and lateral horn -> MBONs, with DANs.
//!
//! Nothing is wired from odour to approach: which odours predict food is
//! learned. The only innate link is the reward signal itself (an energy
//! gain at the body drives dopaminergic cells, as sugar drives PAM DANs in
//! flies and food drives VTA cells in mammals), and the dopaminergic cells
//! gate plasticity on the synapses that can come to carry the association.
pub mod insect;
pub mod primate;

use serde_json::json;

use crate::fragment::Fragment;

/// Interoceptive reward sensor: the body's energy gain (feeding), one event
/// per frame while energy rises. Shared by the mammal and insect pathways.
pub const REWARD_SENSOR: &str = "Body.energy_gain.0000";

pub fn reward_sensor(f: &mut Fragment) -> String {
    if f.has_sensor(REWARD_SENSOR) {
        return REWARD_SENSOR.into();
    }
    f.sensor(
        REWARD_SENSOR,
        "interoception",
        "body_state",
        json!({"quantity": "energy_gain", "neuromod": "energy",
               "note": "innate consummatory signal; feeding on contact raises it"}),
    )
}
