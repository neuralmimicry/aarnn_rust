// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hardware facts of the Freenove Big Hexapod, loaded from
//! `data/freenove_hexapod_map.json`. That file names the public source of
//! every fact and is also read by `scripts/qa/test_simulator_content.py`, so
//! the Rust bridge and the cross-engine contract test cannot drift apart.
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

pub const MAP_JSON: &str = include_str!("../data/freenove_hexapod_map.json");

#[derive(Debug, Clone, Deserialize)]
pub struct HardwareMap {
    pub schema: String,
    pub kit: String,
    pub twin_profile: String,
    pub source_policy: String,
    pub sources: BTreeMap<String, String>,
    pub i2c_bus: u8,
    pub pca9685: PcaMap,
    pub legs: Vec<LegMap>,
    pub joint_directions: Directions,
    pub head_servos: HeadServos,
    pub default_limits_deg: Limits,
    pub safe_pose: SafePose,
    pub imu: ImuMap,
    pub adc: AdcMap,
    pub gpio_bcm: GpioMap,
    pub sensor_sources: BTreeMap<String, SensorSource>,
    pub upgrade_hooks: BTreeMap<String, String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct PcaMap {
    pub boards: Vec<Board>,
    pub pwm_hz: f64,
    pub oscillator_hz: f64,
    pub pulse_us_at_0_deg: f64,
    pub pulse_us_at_180_deg: f64,
    pub servo_range_deg: f64,
    pub neutral_servo_deg: f64,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Board {
    pub address: u8,
    pub first_channel: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct LegMap {
    pub twin: String,
    pub freenove_leg: u8,
    pub position: String,
    pub channels: LegChannels,
}
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct LegChannels {
    pub coxa: u8,
    pub femur: u8,
    pub tibia: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Directions {
    pub coxa: i8,
    pub femur: i8,
    pub tibia: i8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct HeadServos {
    pub board_address: u8,
    pub tilt_channel: u8,
    pub pan_channel: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Limits {
    pub coxa: [f64; 2],
    pub femur_left: [f64; 2],
    pub femur_right: [f64; 2],
    pub tibia_left: [f64; 2],
    pub tibia_right: [f64; 2],
}
#[derive(Debug, Clone, Deserialize)]
pub struct SafePose {
    pub height_m: f64,
    pub reach_m: f64,
}
#[derive(Debug, Clone, Deserialize)]
pub struct ImuMap {
    pub address: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct AdcMap {
    pub address: u8,
    pub load_channel: u8,
    pub pi_channel: u8,
    pub volts_per_count: f64,
}
#[derive(Debug, Clone, Deserialize)]
pub struct GpioMap {
    pub sonar_trigger: u8,
    pub sonar_echo: u8,
    pub buzzer: u8,
    pub servo_power_disable: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct SensorSource {
    pub provenance: String,
    pub source: String,
    #[serde(default)]
    pub neutral: Option<f64>,
}

/// The parsed hardware map (validated by the tests below).
pub fn map() -> &'static HardwareMap {
    static MAP: OnceLock<HardwareMap> = OnceLock::new();
    MAP.get_or_init(|| serde_json::from_str(MAP_JSON).expect("valid embedded hardware map"))
}

impl HardwareMap {
    /// Freenove's single 0..31 servo numbering to (PCA9685 address, channel).
    pub fn board_channel(&self, freenove: u8) -> Option<(u8, u8)> {
        self.pca9685
            .boards
            .iter()
            .find(|b| (b.first_channel..b.first_channel + 16).contains(&freenove))
            .map(|b| (b.address, freenove - b.first_channel))
    }
    /// Freenove channels of the two head servos (never driven by the bridge).
    pub fn head_channels(&self) -> [u8; 2] {
        let first = self
            .pca9685
            .boards
            .iter()
            .find(|b| b.address == self.head_servos.board_address)
            .map(|b| b.first_channel)
            .unwrap_or(0);
        [
            first + self.head_servos.tilt_channel,
            first + self.head_servos.pan_channel,
        ]
    }
    /// The leg entry and joint channel of a twin joint name such as
    /// `hex_o_000_lf_coxa`.
    pub fn joint(&self, name: &str) -> Option<(&LegMap, &'static str, u8)> {
        let (leg, kind) = split_joint(name)?;
        let entry = self.legs.iter().find(|l| l.twin == leg)?;
        let channel = match kind {
            "coxa" => entry.channels.coxa,
            "femur" => entry.channels.femur,
            "tibia" => entry.channels.tibia,
            _ => return None,
        };
        Some((entry, kind, channel))
    }
    pub fn direction(&self, kind: &str) -> Option<i8> {
        match kind {
            "coxa" => Some(self.joint_directions.coxa),
            "femur" => Some(self.joint_directions.femur),
            "tibia" => Some(self.joint_directions.tibia),
            _ => None,
        }
    }
    pub fn limits_deg(&self, side: char, kind: &str) -> Option<[f64; 2]> {
        let l = &self.default_limits_deg;
        match (kind, side) {
            ("coxa", _) => Some(l.coxa),
            ("femur", 'l') => Some(l.femur_left),
            ("femur", 'r') => Some(l.femur_right),
            ("tibia", 'l') => Some(l.tibia_left),
            ("tibia", 'r') => Some(l.tibia_right),
            _ => None,
        }
    }
}

/// `hex_o_000_lf_coxa` -> (`lf`, `coxa`).
pub fn split_joint(name: &str) -> Option<(&str, &'static str)> {
    let mut parts = name.split('_');
    if parts.next()? != "hex" || parts.next()? != "o" {
        return None;
    }
    let index = parts.next()?;
    if index.len() != 3 || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let leg = parts.next()?;
    let kind = match parts.next()? {
        "coxa" => "coxa",
        "femur" => "femur",
        "tibia" => "tibia",
        _ => return None,
    };
    if parts.next().is_some() || leg.len() != 2 {
        return None;
    }
    Some((leg, kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_map_parses_and_every_channel_is_unique_and_off_the_head() {
        let m = map();
        assert_eq!(m.schema, "aarnn-freenove-hexapod-map-v1");
        assert_eq!(m.twin_profile, "hexapod");
        assert_eq!(m.legs.len(), 6);
        let mut seen = std::collections::BTreeSet::new();
        for leg in &m.legs {
            for ch in [leg.channels.coxa, leg.channels.femur, leg.channels.tibia] {
                assert!(ch < 32, "channel {ch}");
                assert!(seen.insert(ch), "channel {ch} twice");
                assert!(!m.head_channels().contains(&ch));
                assert!(m.board_channel(ch).is_some());
            }
        }
        assert_eq!(m.board_channel(0), Some((0x41, 0)));
        assert_eq!(m.board_channel(15), Some((0x41, 15)));
        assert_eq!(m.board_channel(16), Some((0x40, 0)));
        assert_eq!(m.board_channel(31), Some((0x40, 15)));
        assert_eq!(m.board_channel(32), None);
        assert_eq!(m.head_channels(), [0, 1]);
        assert_eq!((m.imu.address, m.adc.address), (0x68, 0x48));
    }
    #[test]
    fn joint_names_resolve_to_freenove_channels() {
        let m = map();
        let (leg, kind, ch) = m.joint("hex_o_000_lf_coxa").unwrap();
        assert_eq!((leg.freenove_leg, kind, ch), (6, "coxa", 16));
        let (leg, kind, ch) = m.joint("hex_o_017_rr_tibia").unwrap();
        assert_eq!((leg.freenove_leg, kind, ch), (3, "tibia", 31));
        assert!(m.joint("hex_o_17_rr_tibia").is_none());
        assert!(m.joint("hex_o_017_rr_knee").is_none());
        assert!(m.joint("nao_o_017_rr_tibia").is_none());
    }
}
