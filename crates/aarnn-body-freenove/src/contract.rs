// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The engine-side contract: the twin's own body record, embedded in the
//! binary and digest-checked, plus the provenance of every sensory channel on
//! the real robot.
//!
//! The I/O count and order are never reduced. Channels the kit cannot
//! measure are still sent: as efference-copy or kinematic estimates (labelled
//! `Estimated`), as known constants, or as an explicit neutral value with an
//! `Unavailable` flag, so analysis never mistakes an estimate for a reading.
use aarnn_embodiment::{aer::Model, schema};
use serde::Serialize;
use serde_json::Value;

/// The twin's generated hexapod record (`sim/content/embodiments/generated/hexapod.json`).
pub const RECORD: &[u8] = include_bytes!("../../../sim/content/embodiments/generated/hexapod.json");

/// Parse and digest-check a body record (no MJCF: the real robot has none).
pub fn load_record(bytes: &[u8]) -> Result<Model, String> {
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("model record budget".into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    schema::verify_record(&value)?;
    let model: Model = serde_json::from_value(value).map_err(|e| e.to_string())?;
    if model.profile_id != "hexapod" {
        return Err(format!(
            "record profile {} is not the hexapod",
            model.profile_id
        ));
    }
    if model.io.dt_us != 2000 {
        return Err("record clock is not the 2 ms AER1 frame".into());
    }
    if model.actuators.len() != crate::JOINTS || model.io.output_names.len() != crate::JOINTS {
        return Err("hexapod record must carry 18 joints".into());
    }
    for (i, (a, name)) in model
        .actuators
        .iter()
        .zip(&model.io.output_names)
        .enumerate()
    {
        if &a.joint != name
            || !a.position_readout
            || a.readout.len() != 1
            || a.readout[0].channel != i
            || crate::hardware::split_joint(name).is_none()
        {
            return Err(format!(
                "hexapod actuator {i} ({name}) is not a single position readout"
            ));
        }
    }
    Ok(model)
}
pub fn embedded_model() -> Result<Model, String> {
    load_record(RECORD)
}

/// Where a channel's value comes from on the real robot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// A physical measurement of the same quantity the twin reads.
    Measured,
    /// Derived from commands and kinematics (efference copy), not sensed.
    Estimated,
    /// Known by construction (e.g. the kit cannot charge on board).
    Constant,
    /// No source: a fixed neutral value is sent instead.
    Unavailable,
}

/// One sensory channel of the record and its real-robot source.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelInfo {
    pub index: usize,
    pub name: String,
    pub kind: String,
    pub provenance: Provenance,
    /// Value sent while the source is missing or stale.
    pub neutral: f64,
    pub source: String,
}

/// Neutral value of a kind: the twin's reading of a body at rest, level and
/// alone (no contact event, no obstacle, no light change, full store).
pub fn neutral(kind: &str, axis: Option<usize>, range: [f64; 2]) -> f64 {
    let norm = |v: f64, a: f64, b: f64| ((v - a) / (b - a)).clamp(0., 1.);
    match kind {
        // Joint at the calibration pose (q = 0) on the -3.14..3.14 map.
        "legacy-angle" => 0.5,
        // At rest an accelerometer reads +g on the up axis only.
        "legacy-accel" => norm(if axis == Some(2) { 9.81 } else { 0. }, -20., 20.),
        "legacy-gyro" => 0.5,
        // Without a needs model the twin's store is never drawn down.
        "needs-energy" => 1.,
        _ => range[0].clamp(0., 1.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_embedded_record_is_the_twins_and_verifies() {
        let m = embedded_model().unwrap();
        assert_eq!(m.profile_id, "hexapod");
        assert_eq!(m.io.sensors.len(), 38);
        assert_eq!(m.io.output_names.len(), 18);
        assert_eq!((m.io.sensory_base, m.io.output_base), (4096, 16384));
        assert_eq!(m.io.output_names[0], "hex_o_000_lf_coxa");
        // A tampered record is refused.
        let mut v: Value = serde_json::from_slice(RECORD).unwrap();
        v["io"]["sensors"][0]["name"] = "renamed".into();
        assert!(load_record(&serde_json::to_vec(&v).unwrap()).is_err());
    }
}
