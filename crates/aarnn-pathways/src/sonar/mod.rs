// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Ultrasonic (sonar) pathways.
//!
//! Echo timing and level come from sensor physics body-side
//! (`aarnn_embodiment::sonar_echo`: beam cone, ray hits, spreading and
//! absorption, the transducer envelope), not from the scalar distance the
//! DeviceMapper encodes for networks that do not select this pathway.
//!
//! * [`primate`] (NAO chest sonars): a bat-like echo-delay analysis joins
//!   the NAO's auditory pathway: FM-FM delay-tuned cells (computed at 50 us
//!   body-side, as they are in the bat's IC; Mittmann & Wenstrup 1995) ->
//!   MGB -> a chronotopic range map in auditory cortex (Suga & O'Neill 1979),
//!   and binaural echo EI cells -> an echo-azimuth map on the deep SC
//!   (echo-evoked orienting; Valentine & Moss 1997).
//! * [`insect`] (hexapod front sonars), `options["sonar.mode"]`:
//!   - `"echo_delay_graft"` (default): the bat circuit grafted onto an
//!     insect brain, **explicitly cross-species**: no insect computes echo
//!     delay. Range and echo azimuth feed lateral-accessory-lobe premotor
//!     cells and the descending steering/backing neurons;
//!   - `"tympanal_detect"`: a moth-like ultrasound ear (A1/A2 receptors, no
//!     range) driving thoracic interneurons and evasive turning (Roeder
//!     1967).
pub mod insect;
pub mod primate;

use serde_json::{Map, json};

use aarnn_embodiment::sonar_echo::{EchoDelayNet, SonarHead, SonarOutput};

use crate::audition::periphery_sensor;
use crate::fragment::Fragment;
use crate::framework::PathwayDepth;

pub const MODULE: &str = "aarnn_embodiment::sonar_echo::EchoDelayNet";
pub const TYMPANAL_MODULE: &str = "aarnn_embodiment::sonar_echo::TympanalUltrasound";
pub const OPTION: &str = "sonar.mode";

/// Delay-tuned cells per receiver and fovea fibres at each depth.
pub fn net_size(depth: PathwayDepth) -> (usize, usize) {
    match depth {
        PathwayDepth::Reflex | PathwayDepth::Core => (16, 12),
        PathwayDepth::Standard => (32, 24),
        PathwayDepth::Detailed => (64, 48),
    }
}

pub fn head_for(name: &str) -> Option<SonarHead> {
    match name {
        "nao" => Some(SonarHead::nao()),
        "hexapod" => Some(SonarHead::hexapod()),
        _ => None,
    }
}

pub fn echo_net(head: SonarHead, depth: PathwayDepth) -> EchoDelayNet {
    let (cells, fibres) = net_size(depth);
    EchoDelayNet::new(head, cells, fibres, 17)
}

pub fn sensor_of(f: &mut Fragment, o: &SonarOutput, head: &SonarHead) -> String {
    let mut spec = Map::new();
    spec.insert("cell_type".into(), json!(o.cell_type));
    spec.insert(
        "receiver".into(),
        json!(head.receivers.get(o.receiver).map(|r| r.0.clone())),
    );
    spec.insert("description".into(), json!(o.detail));
    if let Some(d) = o.best_delay_s {
        spec.insert("best_delay_us".into(), json!(d * 1e6));
    }
    if let Some(r) = o.best_range_m {
        spec.insert("best_range_m".into(), json!(r));
    }
    spec.insert("ping_period_s".into(), json!(head.period_s));
    periphery_sensor(f, &o.label, "echolocation", MODULE, spec)
}
