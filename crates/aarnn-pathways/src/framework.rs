// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Which pathways a body gets, and how much detail to instantiate.
//!
//! The biomimicry selected for a body decides the pathway family (owner,
//! 17 Dec: mammalian and insect neurons are topologically different, so a
//! mammal-like body gets a vertebrate retina, thalamus and cortex, and an
//! insect-like body gets a compound eye and optic lobes). The depth tier is
//! the complexity ladder of the senses: the same cell classes and rules at
//! every tier, with more of the biology instantiated at deeper tiers. It is
//! separate from the runtime's per-cell `aarnn_layer_depth`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fragment::Fragment;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Biomimicry {
    /// Vertebrate, primate-like (NAO): camera eyes, retina -> LGN -> V1, SC.
    Primate,
    /// Insect (hexapod, Drosophila): compound eyes, optic lobes, DNs.
    Insect,
}

impl Biomimicry {
    /// Default biomimicry of a runtime spike-I/O / embodiment profile.
    pub fn for_profile(profile: &str) -> Option<Self> {
        let p = profile.to_ascii_lowercase();
        if p.starts_with("nao") || p.contains("primate") || p.contains("human") {
            Some(Self::Primate)
        } else if p.starts_with("hexapod") || p.starts_with("drosophila") || p.contains("insect") {
            Some(Self::Insect)
        } else {
            None
        }
    }
}

/// Sensory complexity ladder (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PathwayDepth {
    /// Receptor -> hub relay only (orienting reflexes).
    Reflex = 0,
    /// Receptor -> first-order -> projection neurons -> hub.
    Core = 1,
    /// Every stage, literature convergence ratios, moderate sampling.
    Standard = 2,
    /// Dense sampling, every modelled subtype, feedback loops.
    Detailed = 3,
}

impl PathwayDepth {
    pub const ALL: [PathwayDepth; 4] = [Self::Reflex, Self::Core, Self::Standard, Self::Detailed];

    pub fn from_index(i: u8) -> Option<Self> {
        Self::ALL.get(i as usize).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Reflex => "reflex",
            Self::Core => "core",
            Self::Standard => "standard",
            Self::Detailed => "detailed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PathwayKind {
    Vision,
    Audition,
    Olfaction,
    Echolocation,
}

/// A camera as mounted on the body: head frame (+x anterior, +y left,
/// +z up), optical axis given by yaw (left positive) and pitch (DOWN
/// positive, as the robots' datasheets give it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraSpec {
    pub name: String,
    pub mount_m: [f64; 3],
    pub yaw_rad: f64,
    pub pitch_down_rad: f64,
    pub hfov_deg: f64,
    pub vfov_deg: f64,
}

/// What a microphone is for (the hearing modules pick their receivers by
/// role).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MicRole {
    /// Primate ear (left/right by the mount's +y).
    Ear,
    /// Rear receiver of a primate head (front/back cue).
    RearEar,
    /// Insect tympanum (cricket-like pressure-difference pair).
    Tympanum,
    /// Front / back microphone of an antenna's pressure-gradient pair
    /// (Johnston's organ); names contain "left" or "right".
    AntennaFront,
    AntennaBack,
}

/// A microphone as mounted (head frame for the NAO, body frame for the
/// hexapod; +x anterior, +y left, +z up).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicSpec {
    pub name: String,
    pub mount_m: [f64; 3],
    pub role: MicRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum OlfactoryOrgan {
    /// Mammal nose: one sniff-sampled epithelium.
    Nose,
    /// Insect antennae: left and right, continuously sampled.
    Antennae,
}

/// The body's odour sensors: device labels and mounts (same frame as mics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OlfactorySpec {
    pub organ: OlfactoryOrgan,
    pub devices: Vec<String>,
    pub mount_m: Vec<[f64; 3]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodySpec {
    pub profile: String,
    pub cameras: Vec<CameraSpec>,
    /// Gaze effectors (motor output labels): yaw then pitch.
    #[serde(default)]
    pub gaze_outputs: Vec<String>,
    /// Real brain scale this body is modelled on, for anatomy.
    pub brain_half_extent_mm: f64,
    /// Microphones (audition).
    #[serde(default)]
    pub mics: Vec<MicSpec>,
    /// Ultrasonic head (`aarnn_embodiment::sonar_echo::SonarHead` name:
    /// "nao" or "hexapod"); echolocation.
    #[serde(default)]
    pub sonar: Option<String>,
    /// Odour sensors (olfaction).
    #[serde(default)]
    pub olfactory: Option<OlfactorySpec>,
}

fn mic(name: &str, mount_m: [f64; 3], role: MicRole) -> MicSpec {
    MicSpec {
        name: name.into(),
        mount_m,
        role,
    }
}

impl BodySpec {
    /// NAO V6: two OV5640 cameras (56.3 x 43.7 deg), the top one pitched
    /// 1.2 deg and the bottom one 39.7 deg down (Aldebaran V6 datasheet;
    /// mounts as in `scripts/embodiment_neural.py` NAO_CAMERAS). Gaze by
    /// HeadYaw / HeadPitch. Brain scale: small primate (marmoset-like
    /// ~17 mm half-extent; `bio_profile.species = small_primate_approx`).
    pub fn nao_v6() -> Self {
        Self {
            profile: "nao".into(),
            cameras: vec![
                CameraSpec {
                    name: "CameraTop".into(),
                    mount_m: [0.05871, 0.0, 0.06364],
                    yaw_rad: 0.0,
                    pitch_down_rad: 0.0209435,
                    hfov_deg: 56.3,
                    vfov_deg: 43.7,
                },
                CameraSpec {
                    name: "CameraBottom".into(),
                    mount_m: [0.05071, 0.0, 0.01774],
                    yaw_rad: 0.0,
                    pitch_down_rad: 0.692896,
                    hfov_deg: 56.3,
                    vfov_deg: 43.7,
                },
            ],
            gaze_outputs: vec!["HeadYaw".into(), "HeadPitch".into()],
            brain_half_extent_mm: 17.0,
            // NAO V6 head microphones (Aldebaran V6 datasheet; NaoPlus.proto
            // headSlot) and the two chest sonars.
            mics: vec![
                mic(
                    "Microphone/FrontLeft",
                    [0.0206, 0.0309, 0.04507],
                    MicRole::Ear,
                ),
                mic(
                    "Microphone/FrontRight",
                    [0.0206, -0.0309, 0.04507],
                    MicRole::Ear,
                ),
                mic(
                    "Microphone/RearLeft",
                    [-0.0215, 0.0558, 0.02387],
                    MicRole::RearEar,
                ),
                mic(
                    "Microphone/RearRight",
                    [-0.0215, -0.0558, 0.02387],
                    MicRole::RearEar,
                ),
            ],
            sonar: Some("nao".into()),
            olfactory: None,
        }
    }

    /// NAO+ (sim-env `NaoPlus.proto`): the NAO V6 plus a simulated nose in
    /// the face below the cameras, sniff-sampled. Simulation only: a real
    /// NAO has no odour sensor.
    pub fn nao_plus() -> Self {
        Self {
            olfactory: Some(OlfactorySpec {
                organ: OlfactoryOrgan::Nose,
                devices: vec!["Nose".into()],
                mount_m: vec![[0.055, 0.0, 0.035]],
            }),
            ..Self::nao_v6()
        }
    }

    /// Freenove Big Hexapod: one Raspberry Pi camera (OV5647, ~54 x 41 deg)
    /// on the head plate (`hex_s_26_head_camera`), no gaze joints. Brain
    /// scale: insect (Drosophila ~0.35 mm half-extent).
    pub fn freenove_hexapod() -> Self {
        Self {
            profile: "hexapod".into(),
            cameras: vec![CameraSpec {
                name: "hex_s_26_head_camera".into(),
                // Freenove head module (scripts/embodiment_legacy.HEX_HEAD),
                // beside the two ultrasonic transducers.
                mount_m: [0.10, 0.0, 0.085],
                yaw_rad: 0.0,
                pitch_down_rad: 0.0,
                hfov_deg: 54.0,
                vfov_deg: 41.0,
            }],
            gaze_outputs: Vec::new(),
            brain_half_extent_mm: 0.35,
            mics: Vec::new(),
            // HC-SR04 on the front plate, modelled as the simulated body's
            // two sonar DistanceSensors (hex_s_27/28_ultrasonic_*)
            sonar: Some("hexapod".into()),
            olfactory: None,
        }
    }

    /// The simulated hexapod with hearing and smell added (opt-in proto
    /// fields in sim-env): a tympanum microphone pair a quarter wavelength
    /// of 4.7 kHz apart on the front plate, a pressure-gradient pair on each
    /// antenna (10 mm along x) and an odour sensor at each antenna tip.
    /// The real Freenove robot has none of these (hardware is an owner
    /// decision).
    pub fn hexapod_plus() -> Self {
        let mut b = Self::freenove_hexapod();
        b.mics = vec![
            mic(
                "hex_mic_tympanum_left",
                [0.17, 0.009, 0.045],
                MicRole::Tympanum,
            ),
            mic(
                "hex_mic_tympanum_right",
                [0.17, -0.009, 0.045],
                MicRole::Tympanum,
            ),
            mic(
                "hex_mic_antenna_left_front",
                [0.205, 0.035, 0.07],
                MicRole::AntennaFront,
            ),
            mic(
                "hex_mic_antenna_left_back",
                [0.195, 0.035, 0.07],
                MicRole::AntennaBack,
            ),
            mic(
                "hex_mic_antenna_right_front",
                [0.205, -0.035, 0.07],
                MicRole::AntennaFront,
            ),
            mic(
                "hex_mic_antenna_right_back",
                [0.195, -0.035, 0.07],
                MicRole::AntennaBack,
            ),
        ];
        b.olfactory = Some(OlfactorySpec {
            organ: OlfactoryOrgan::Antennae,
            devices: vec!["hex_antenna_l".into(), "hex_antenna_r".into()],
            mount_m: vec![[0.21, 0.035, 0.07], [0.21, -0.035, 0.07]],
        });
        b
    }
}

/// What a body gets. `options` carries per-modality choices owned by the
/// modality modules (e.g. `"audition.insect_hearing": "johnstons_organ"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub biomimicry: Biomimicry,
    pub depth: PathwayDepth,
    pub pathways: Vec<PathwayKind>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

/// Runtime `aarnn_layer_depth` each biomimicry's pathways are calibrated
/// at. Primate: 1. The AMPA/GABA kernels spread each spike's charge over
/// the kernel time constant; at 0 the whole charge lands in one 1 ms step,
/// and an inhibitory spike (IBN -> EBN) threw Izhikevich cells to the
/// -185 mV clamp and back into rebound spikes, locking the saccade
/// generator at 116/190 Hz. At 1 it rests physiologically (EBN/IBN 0-8 Hz,
/// OPN 38 Hz tonic, fixation 12 Hz), and neuromodulators scale
/// transmission. Insect: 0, where the optic lobe and LC -> DN drive were
/// calibrated (at 1 T4 keeps DSI 0.37 but T5 and LC -> DN steering need
/// recalibrating at their sparse design rates).
pub fn runtime_depth(b: Biomimicry) -> u8 {
    match b {
        Biomimicry::Insect => 0,
        _ => 1,
    }
}

/// Default pathways for a body: every sense whose receptors the body has.
/// Vision whenever there is a camera; audition with ear microphones
/// (primate) or tympanum / antenna pairs (insect); olfaction with odour
/// sensors; echolocation with a sonar head. Option defaults: insect hearing
/// tympanal when there is a tympanum pair (else Johnston's organ), insect
/// sonar the cross-species echo-delay graft.
pub fn select_pathways(
    body: &BodySpec,
    biomimicry: Option<Biomimicry>,
    depth: PathwayDepth,
) -> Option<Selection> {
    let biomimicry = biomimicry.or_else(|| Biomimicry::for_profile(&body.profile))?;
    let mut pathways = Vec::new();
    let mut options = BTreeMap::new();
    if !body.cameras.is_empty() {
        pathways.push(PathwayKind::Vision);
    }
    let has = |r: MicRole| body.mics.iter().any(|m| m.role == r);
    match biomimicry {
        Biomimicry::Primate if has(MicRole::Ear) => pathways.push(PathwayKind::Audition),
        Biomimicry::Insect if has(MicRole::Tympanum) || has(MicRole::AntennaFront) => {
            pathways.push(PathwayKind::Audition);
            let h = if has(MicRole::Tympanum) {
                "tympanal"
            } else {
                "johnstons_organ"
            };
            options.insert(
                crate::audition::insect::OPTION.into(),
                Value::String(h.into()),
            );
        }
        _ => {}
    }
    if body.olfactory.is_some() {
        pathways.push(PathwayKind::Olfaction);
    }
    if body.sonar.is_some() {
        pathways.push(PathwayKind::Echolocation);
        if biomimicry == Biomimicry::Insect {
            options.insert(
                crate::sonar::OPTION.into(),
                Value::String("echo_delay_graft".into()),
            );
        }
    }
    Some(Selection {
        biomimicry,
        depth,
        pathways,
        options,
    })
}

/// Builds the selected pathways at one depth. Vision is built as a separate
/// fragment and merged first; audition, olfaction and echolocation build
/// into the merged fragment, because they project onto hub cells (the SC,
/// the insect descending centre) that vision may already have made.
pub fn build(body: &BodySpec, sel: &Selection) -> Result<Fragment, String> {
    let mut frag = Fragment::new();
    frag.meta.insert(
        "biomimicry".into(),
        serde_json::to_value(sel.biomimicry).unwrap(),
    );
    frag.meta.insert(
        "pathway_depth".into(),
        Value::String(sel.depth.name().into()),
    );
    frag.meta.insert(
        "brain_half_extent_mm".into(),
        body.brain_half_extent_mm.into(),
    );
    let mut kinds = sel.pathways.clone();
    kinds.sort();
    kinds.dedup();
    for kind in &kinds {
        match (kind, sel.biomimicry) {
            (PathwayKind::Vision, Biomimicry::Primate) => {
                frag.merge(crate::vision::primate::build(body, sel.depth)?)?
            }
            (PathwayKind::Vision, Biomimicry::Insect) => {
                frag.merge(crate::vision::insect::build(body, sel.depth)?)?
            }
            (PathwayKind::Audition, Biomimicry::Primate) => {
                crate::audition::primate::build_into(&mut frag, body, sel.depth)?
            }
            (PathwayKind::Audition, Biomimicry::Insect) => {
                crate::audition::insect::build_into(&mut frag, body, sel)?
            }
            (PathwayKind::Olfaction, Biomimicry::Primate) => {
                crate::olfaction::primate::build_into(&mut frag, body, sel.depth)?
            }
            (PathwayKind::Olfaction, Biomimicry::Insect) => {
                crate::olfaction::insect::build_into(&mut frag, body, sel.depth)?
            }
            (PathwayKind::Echolocation, Biomimicry::Primate) => {
                crate::sonar::primate::build_into(&mut frag, body, sel.depth)?
            }
            (PathwayKind::Echolocation, Biomimicry::Insect) => {
                crate::sonar::insect::build_into(&mut frag, body, sel)?
            }
        }
    }
    frag.validate()?;
    Ok(frag)
}

/// The deepest tier whose pathways fit `max_cells` hidden cells (sensors
/// are not counted: they are the body's receptors). `None` if not even the
/// reflex tier fits.
pub fn select_depth(
    body: &BodySpec,
    sel: &Selection,
    max_cells: usize,
) -> Option<(PathwayDepth, usize)> {
    for depth in PathwayDepth::ALL.iter().rev() {
        let s = Selection {
            depth: *depth,
            ..sel.clone()
        };
        if let Ok(f) = build(body, &s) {
            if f.cells.len() <= max_cells {
                return Some((*depth, f.cells.len()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn biomimicry_follows_the_profile() {
        assert_eq!(Biomimicry::for_profile("nao"), Some(Biomimicry::Primate));
        assert_eq!(Biomimicry::for_profile("hexapod"), Some(Biomimicry::Insect));
        assert_eq!(
            Biomimicry::for_profile("drosophila_banc"),
            Some(Biomimicry::Insect)
        );
        assert_eq!(Biomimicry::for_profile("celegans"), None);
        let sel = select_pathways(&BodySpec::nao_v6(), None, PathwayDepth::Standard).unwrap();
        assert!(sel.pathways.contains(&PathwayKind::Vision));
    }

    #[test]
    fn senses_follow_the_body_devices() {
        use PathwayKind::*;
        let p = |b: &BodySpec| select_pathways(b, None, PathwayDepth::Core).unwrap();
        assert_eq!(
            p(&BodySpec::nao_v6()).pathways,
            vec![Vision, Audition, Echolocation]
        );
        assert_eq!(
            p(&BodySpec::nao_plus()).pathways,
            vec![Vision, Audition, Olfaction, Echolocation]
        );
        assert_eq!(
            p(&BodySpec::freenove_hexapod()).pathways,
            vec![Vision, Echolocation]
        );
        let hx = p(&BodySpec::hexapod_plus());
        assert_eq!(hx.pathways, vec![Vision, Audition, Olfaction, Echolocation]);
        assert_eq!(hx.options[crate::audition::insect::OPTION], "tympanal");
        assert_eq!(hx.options[crate::sonar::OPTION], "echo_delay_graft");
    }

    #[test]
    fn every_sense_builds_together_with_vision() {
        for body in [BodySpec::nao_plus(), BodySpec::hexapod_plus()] {
            let sel = select_pathways(&body, None, PathwayDepth::Core).unwrap();
            let f = build(&body, &sel).unwrap();
            let c = f.stage_counts();
            let has = |p: &str| c.keys().any(|k| k.starts_with(p));
            assert!(
                has("vis.") && has("aud.") && has("olf.") && has("sonar."),
                "{}",
                body.profile
            );
            // body devices survive a JSON round trip
            let back: BodySpec =
                serde_json::from_value(serde_json::to_value(&body).unwrap()).unwrap();
            assert_eq!(back, body);
        }
    }
}
