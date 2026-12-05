// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What each chip holds now, and the update frame that moves it to a target.
//!
//! The Pi.Ka has no readback (MISO is not connected), so the host is the
//! only record of a chip's configuration. `BoardState` is that record: it is
//! created from the primary stream that configured the board, changed only
//! after an update was sent and confirmed (ERR_B and ACTIVATE still high),
//! and persisted so later processes plan against the real contents.

use std::path::Path;

use crate::config::{Block, ConfigError, ConfigStream, Control, Frame, Header};
use crate::image::{ConfigImage, encoded_len};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChipState {
    pub addr: u8,
    /// The chip's configuration as minimal blocks (compact to persist).
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardState {
    pub schema_version: u32,
    pub chips: Vec<ChipState>,
    /// FNV-1a of the primary stream the board was configured with.
    pub primary_fingerprint: String,
    pub updates_applied: u64,
    /// The primary stream itself, so a board that lost its configuration
    /// (brown-out, reset) can be restored without the original file.
    #[serde(default)]
    pub primary_stream: Vec<u8>,
    /// Set when the chips may no longer hold what this record says (an
    /// update was rejected or failed part way, or a heal did not finish).
    /// Live updates are refused, and `pika serve` heals, until a heal
    /// succeeds.
    #[serde(default)]
    pub needs_heal: bool,
}

/// A planned change for one chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePlan {
    pub chip: usize,
    pub frame: Frame,
    pub stream: Vec<u8>,
    pub changed_bytes: usize,
}

impl BoardState {
    pub fn from_primary(stream: &ConfigStream, raw: &[u8]) -> Result<Self, ConfigError> {
        let chips = stream
            .frames
            .iter()
            .map(|frame| {
                let addr = match frame.header {
                    Header::Primary { addr1, .. } => addr1,
                    Header::Update { addr } => addr,
                };
                Ok(ChipState {
                    addr,
                    blocks: ConfigImage::from_frame(frame)?.to_blocks(),
                })
            })
            .collect::<Result<_, ConfigError>>()?;
        Ok(Self {
            schema_version: 1,
            chips,
            primary_fingerprint: fingerprint(raw),
            updates_applied: 0,
            primary_stream: raw.to_vec(),
            needs_heal: false,
        })
    }

    pub fn image(&self, chip: usize) -> Result<ConfigImage, ConfigError> {
        let state = self.chips.get(chip).ok_or(ConfigError::NoChip(chip))?;
        let mut image = ConfigImage::default();
        image.apply_blocks(&state.blocks)?;
        Ok(image)
    }

    /// The smallest update frame that makes `chip` hold `target`, or None if
    /// it already does. The frame ends with END_EXECUTE so the new values go
    /// live together when the frame completes.
    pub fn plan(
        &self,
        chip: usize,
        target: &ConfigImage,
    ) -> Result<Option<UpdatePlan>, ConfigError> {
        self.plan_with(chip, target, Control(Control::END_EXECUTE))
    }

    /// As `plan`, with an explicit CONTROL byte (for example
    /// END_EXECUTE | WRITE_DATA_CLK when clock dividers change).
    pub fn plan_with(
        &self,
        chip: usize,
        target: &ConfigImage,
        control: Control,
    ) -> Result<Option<UpdatePlan>, ConfigError> {
        let current = self.image(chip)?;
        let blocks = current.diff(target);
        if blocks.is_empty() {
            return Ok(None);
        }
        let changed_bytes = current
            .changes(target)
            .iter()
            .filter(|(_, _, _, new)| new.is_some())
            .count();
        let frame = Frame {
            header: Header::Update {
                addr: self.chips.get(chip).ok_or(ConfigError::NoChip(chip))?.addr,
            },
            control,
            blocks,
        };
        let stream = frame.to_update_stream()?;
        Ok(Some(UpdatePlan {
            chip,
            frame,
            stream,
            changed_bytes,
        }))
    }

    /// Update frames that take a freshly primary-configured board back to
    /// the recorded contents of every chip (after a heal). Frames that touch
    /// bank 00 use WRITE_DATA_CLK so clock dividers take effect.
    pub fn restore_plans(&self) -> Result<Vec<UpdatePlan>, ConfigError> {
        let primary = ConfigStream::parse(&self.primary_stream)?;
        let mut plans = Vec::new();
        for (chip, frame) in primary.frames.iter().enumerate().take(self.chips.len()) {
            let base = ConfigImage::from_frame(frame)?;
            let target = self.image(chip)?;
            let blocks = base.diff(&target);
            if blocks.is_empty() {
                continue;
            }
            let clocks = blocks.iter().any(|b| b.bank == 0x00);
            let control = Control(
                Control::END_EXECUTE
                    | if clocks {
                        Control::WRITE_DATA_CLK
                    } else {
                        Control::WRITE_DATA
                    },
            );
            let frame = Frame {
                header: Header::Update {
                    addr: self.chips[chip].addr,
                },
                control,
                blocks,
            };
            let stream = frame.to_update_stream()?;
            let changed_bytes = base
                .changes(&target)
                .iter()
                .filter(|c| c.3.is_some())
                .count();
            plans.push(UpdatePlan {
                chip,
                frame,
                stream,
                changed_bytes,
            });
        }
        Ok(plans)
    }

    /// Record a plan the board accepted.
    pub fn commit(&mut self, plan: &UpdatePlan) -> Result<(), ConfigError> {
        let mut image = self.image(plan.chip)?;
        image.apply_blocks(&plan.frame.blocks)?;
        self.chips
            .get_mut(plan.chip)
            .ok_or(ConfigError::NoChip(plan.chip))?
            .blocks = image.to_blocks();
        self.updates_applied += 1;
        Ok(())
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text).map_err(std::io::Error::other)
    }

    /// Durable atomic write: temporary file, fsync, rename, fsync of the
    /// directory, so a power cut leaves either the old or the new record.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(
                serde_json::to_string_pretty(self)
                    .map_err(std::io::Error::other)?
                    .as_bytes(),
            )?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        // Persist the rename itself (best effort where directories cannot
        // be opened).
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }

    /// Stream bytes a full primary reconfiguration of every chip would take.
    pub fn primary_bytes(&self) -> usize {
        self.chips
            .iter()
            .map(|c| 7 + encoded_len(&c.blocks) + 1)
            .sum::<usize>()
            + 5
    }
}

pub fn fingerprint(raw: &[u8]) -> String {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in raw {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    format!("fnv1a64:{h:016x}:{}", raw.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_without_newer_fields_load_and_unknown_chips_are_errors() {
        // A record written before needs_heal existed.
        let old = r#"{"schema_version":1,"chips":[{"addr":1,"blocks":[]}],
            "primary_fingerprint":"x","updates_applied":3}"#;
        let state: BoardState = serde_json::from_str(old).unwrap();
        assert!(!state.needs_heal);
        assert!(state.primary_stream.is_empty());
        assert!(state.image(0).is_ok());
        assert_eq!(state.image(9).unwrap_err(), ConfigError::NoChip(9));
        assert!(state.plan(9, &ConfigImage::default()).is_err());
    }

    #[test]
    fn saves_are_durable_and_atomic() {
        let dir = std::env::temp_dir().join(format!("an231-save-{}", std::process::id()));
        let path = dir.join("board.json");
        let mut state: BoardState = serde_json::from_str(
            r#"{"schema_version":1,"chips":[],"primary_fingerprint":"x","updates_applied":0}"#,
        )
        .unwrap();
        state.needs_heal = true;
        state.save(&path).unwrap();
        assert_eq!(BoardState::load(&path).unwrap(), state);
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
