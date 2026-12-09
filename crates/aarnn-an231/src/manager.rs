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
use crate::routing::{DigitalSignal, Io5Output, Io5Pin, PinRoute, pin_routes};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChipState {
    pub addr: u8,
    /// The chip's configuration as minimal blocks (compact to persist).
    pub blocks: Vec<Block>,
    /// Which oscillator each IO5 pin carries: `routing::pin_routes` of
    /// `blocks`, kept in step by every change made through this record
    /// (recomputed when a change touches more than oscillator capacitors,
    /// and on load, so a record written before routes existed gains them).
    /// Empty for a design without comparator outputs, such as Okika `4osc`,
    /// whose IO5 pins both carry CAB1's analogue sine (measured on IO5P).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<PinRoute>,
}

/// Capacitor arrays only (bank A bytes 0-7 of a CAB): such a change cannot
/// alter which layout a CAB holds or where IO5 is routed.
fn capacitors_only(blocks: &[Block]) -> bool {
    blocks.iter().all(|b| {
        matches!(b.bank, 0x03 | 0x05 | 0x07 | 0x09) && usize::from(b.byte) + b.data.len() <= 8
    })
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
    /// Oscillator code sets the chips rejected (an update that left them
    /// mid-frame), per chip, CAB and clock; synthesis skips them so a retry
    /// after the heal sends different codes.
    #[serde(default)]
    pub avoided: Vec<AvoidedCodes>,
    /// Learned measured/predicted frequency ratio of each tuned oscillator,
    /// used to aim open-loop (`set_rhythm`) updates.
    #[serde(default)]
    pub osc_corrections: Vec<OscCorrection>,
}

/// Measured / model-predicted frequency of one oscillator, in parts per
/// million from 1 (integer so the record stays `Eq`), as an exponentially
/// weighted average over closed-loop measurements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscCorrection {
    pub chip: usize,
    pub cab: u8,
    pub ppm: i32,
    pub samples: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvoidedCodes {
    pub chip: usize,
    pub cab: u8,
    /// (system prescaler code, Clock0 code) the rejection happened on.
    pub clocks: (u8, u8),
    pub caps: [u8; 8],
}

/// At most this many avoided code sets are kept (oldest dropped).
pub const MAX_AVOIDED: usize = 256;

/// Observations further than this from the model are treated as a bad
/// measurement (or a CAB that is not the modelled oscillator) and ignored.
pub const OSC_CORRECTION_LIMIT_PPM: i32 = 50_000;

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
                let image = ConfigImage::from_frame(frame)?;
                Ok(ChipState {
                    addr,
                    blocks: image.to_blocks(),
                    routes: pin_routes(&image),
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
            avoided: Vec::new(),
            osc_corrections: Vec::new(),
        })
    }

    pub fn image(&self, chip: usize) -> Result<ConfigImage, ConfigError> {
        let state = self.chips.get(chip).ok_or(ConfigError::NoChip(chip))?;
        let mut image = ConfigImage::default();
        image.apply_blocks(&state.blocks)?;
        Ok(image)
    }

    /// Recompute `chip`'s routes from its recorded contents.
    pub fn refresh_routes(&mut self, chip: usize) -> Result<(), ConfigError> {
        let routes = pin_routes(&self.image(chip)?);
        self.chips
            .get_mut(chip)
            .ok_or(ConfigError::NoChip(chip))?
            .routes = routes;
        Ok(())
    }

    /// Recompute every chip's routes (a record loaded from disk).
    pub fn refresh_all_routes(&mut self) -> Result<(), ConfigError> {
        (0..self.chips.len()).try_for_each(|c| self.refresh_routes(c))
    }

    /// The measured paths of `chip`, one per pin at most.
    pub fn routes(&self, chip: usize) -> &[PinRoute] {
        self.chips.get(chip).map_or(&[], |c| c.routes.as_slice())
    }

    /// Every measured slot of the board: (chip, pin, path).
    pub fn measured_slots(&self) -> Vec<(usize, PinRoute)> {
        self.chips
            .iter()
            .enumerate()
            .flat_map(|(chip, c)| c.routes.iter().map(move |r| (chip, *r)))
            .collect()
    }

    /// The pin that carries the oscillator in `cab` of `chip`: its route's
    /// pin, or, when the chip records no routes (an analogue-output design
    /// such as Okika `4osc`), IO5P for CAB1, whose output that pin carries
    /// (the reading before routes were recorded). `None`: no pin shows this
    /// CAB's oscillator, so a measurement would read another one.
    pub fn pin_for_oscillator(&self, chip: usize, cab: u8) -> Option<Io5Pin> {
        let routes = self.routes(chip);
        if routes.is_empty() {
            return (cab == 1).then_some(Io5Pin::P);
        }
        routes
            .iter()
            .find(|r| r.path.oscillator_cab == cab)
            .map(|r| r.pin)
    }

    /// The oscillator CAB the route on `pin` of `chip` ends at.
    pub fn oscillator_on_pin(&self, chip: usize, pin: Io5Pin) -> Option<u8> {
        self.routes(chip)
            .iter()
            .find(|r| r.pin == pin)
            .map(|r| r.path.oscillator_cab)
    }

    /// The pin carrying comparator `cab` of `chip` (its IO5 selector), or
    /// IO5P for a chip whose IO5 is not a digital output (as before).
    pub fn pin_for_comparator(&self, chip: usize, cab: u8) -> Result<Option<Io5Pin>, ConfigError> {
        let image = self.image(chip)?;
        Ok(match Io5Output::decode(&image) {
            None => Some(Io5Pin::P),
            Some(io) => [(Io5Pin::P, io.p), (Io5Pin::N, io.n)]
                .into_iter()
                .find(|(_, s)| *s == DigitalSignal::Comparator(cab))
                .map(|(pin, _)| pin),
        })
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

    /// Code sets to avoid for `chip`/`cab` on this clock.
    pub fn avoided_caps(&self, chip: usize, cab: u8, clocks: (u8, u8)) -> Vec<[u8; 8]> {
        self.avoided
            .iter()
            .filter(|a| a.chip == chip && a.cab == cab && a.clocks == clocks)
            .map(|a| a.caps)
            .collect()
    }

    /// Remember that the chips rejected `caps`.
    pub fn avoid(&mut self, chip: usize, cab: u8, clocks: (u8, u8), caps: [u8; 8]) {
        let entry = AvoidedCodes {
            chip,
            cab,
            clocks,
            caps,
        };
        if !self.avoided.contains(&entry) {
            if self.avoided.len() >= MAX_AVOIDED {
                self.avoided.remove(0);
            }
            self.avoided.push(entry);
        }
    }

    /// measured / predicted ratio learned for `chip`'s oscillator in `cab`
    /// (1.0 when none has been measured).
    pub fn osc_gain(&self, chip: usize, cab: u8) -> f64 {
        self.osc_corrections
            .iter()
            .find(|c| c.chip == chip && c.cab == cab)
            .map(|c| 1.0 + f64::from(c.ppm) * 1e-6)
            .unwrap_or(1.0)
    }

    /// Fold one closed-loop observation (measured / predicted) into the
    /// oscillator's correction (weight 1/2, so it tracks drift but one odd
    /// reading cannot dominate). Returns false when the observation was
    /// rejected as implausible.
    pub fn observe_osc(&mut self, chip: usize, cab: u8, ratio: f64) -> bool {
        let ppm = (ratio - 1.0) * 1e6;
        if !ppm.is_finite() || ppm.abs() > f64::from(OSC_CORRECTION_LIMIT_PPM) {
            return false;
        }
        let ppm = ppm.round() as i32;
        match self
            .osc_corrections
            .iter_mut()
            .find(|c| c.chip == chip && c.cab == cab)
        {
            Some(c) => {
                c.ppm = (c.ppm + ppm) / 2;
                c.samples = c.samples.saturating_add(1);
            }
            None => self.osc_corrections.push(OscCorrection {
                chip,
                cab,
                ppm,
                samples: 1,
            }),
        }
        true
    }

    /// Change one byte of the record only (no hardware). For a record that
    /// is `needs_heal`: the next heal programs whatever the record says, so
    /// this decides what the chips will hold after it.
    pub fn set_recorded(
        &mut self,
        chip: usize,
        bank: u8,
        byte: u8,
        value: u8,
    ) -> Result<(), ConfigError> {
        let mut image = self.image(chip)?;
        image.set(bank, byte, value)?;
        self.chips
            .get_mut(chip)
            .ok_or(ConfigError::NoChip(chip))?
            .blocks = image.to_blocks();
        if !(matches!(bank, 0x03 | 0x05 | 0x07 | 0x09) && byte < 8) {
            self.refresh_routes(chip)?;
        }
        Ok(())
    }

    /// Replace `chip`'s recorded contents (no hardware), keeping its routes
    /// in step.
    pub fn set_chip_blocks(&mut self, chip: usize, blocks: Vec<Block>) -> Result<(), ConfigError> {
        self.chips
            .get_mut(chip)
            .ok_or(ConfigError::NoChip(chip))?
            .blocks = blocks;
        self.refresh_routes(chip)
    }

    /// Record a plan the board accepted.
    pub fn commit(&mut self, plan: &UpdatePlan) -> Result<(), ConfigError> {
        let mut image = self.image(plan.chip)?;
        image.apply_blocks(&plan.frame.blocks)?;
        let chip = self
            .chips
            .get_mut(plan.chip)
            .ok_or(ConfigError::NoChip(plan.chip))?;
        chip.blocks = image.to_blocks();
        // Capacitor-only changes (every fast rhythm update) skip the decode.
        if !capacitors_only(&plan.frame.blocks) {
            chip.routes = pin_routes(&image);
        }
        self.updates_applied += 1;
        Ok(())
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut state: Self = serde_json::from_str(&text).map_err(std::io::Error::other)?;
        state.refresh_all_routes().map_err(std::io::Error::other)?;
        Ok(state)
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
