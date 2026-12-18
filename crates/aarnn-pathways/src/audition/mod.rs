// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Ear-to-brain auditory pathways, chosen by the body's biomimicry.
//!
//! Sound is resolved at audio rate body-side (the runtime's 1 ms step cannot
//! hold the 10-250 us interaural delays): the cochlea, auditory nerve and
//! brainstem (mammal) or the receptor organ (insect) are spiking models in
//! `aarnn_embodiment`, and their output cells are this pathway's sensors
//! (`kind = "periphery_population"`, one runtime event per frame in which
//! the cell spiked). Everything after them is network cells built here.
//!
//! * [`primate`]: cochlear nucleus / superior olive outputs -> inferior
//!   colliculus (tonotopic central nucleus and an auditory space map) ->
//!   medial geniculate -> tonotopic A1; the space map projects onto the
//!   deep superior colliculus for orienting.
//! * [`insect`]: cricket-like tympanal ears (ON1, AN1, the brain's
//!   pulse-pattern recogniser, phonotactic steering) or a fly-like
//!   Johnston's organ (AMMC, wedge).
pub mod insect;
pub mod primate;

use serde_json::{Map, Value, json};

use crate::fragment::Fragment;

/// Declares a periphery-population sensor: the body runs `module` and
/// relays the named output cell's spikes.
pub fn periphery_sensor(
    f: &mut Fragment,
    label: &str,
    modality: &str,
    module: &str,
    mut spec: Map<String, Value>,
) -> String {
    spec.insert("module".into(), json!(module));
    spec.entry("neuromod").or_insert_with(|| json!("other"));
    if f.has_sensor(label) {
        return label.to_string();
    }
    f.sensor(label, modality, "periphery_population", Value::Object(spec))
}

/// Normalised position along a tonotopic axis (0 = lowest band).
pub fn tono(b: usize, n: usize) -> f64 {
    if n <= 1 {
        0.5
    } else {
        b as f64 / (n - 1) as f64
    }
}

pub fn side_name(s: usize) -> &'static str {
    if s == 0 { "left" } else { "right" }
}

pub fn side_tag(s: usize) -> char {
    if s == 0 { 'l' } else { 'r' }
}
