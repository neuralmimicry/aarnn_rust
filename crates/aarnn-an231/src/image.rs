// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A chip's configuration memory as a linear byte map (bank * 32 + byte),
//! and the smallest set of blocks that turns one image into another.
//!
//! Reset zeroes the shadow SRAM except the LUT (UM000231 p. 20), so a primary
//! image only carries bytes that need ones. Here an image records the bytes a
//! stream wrote; `None` means "not written by this image". Diffs write a byte
//! whenever the target defines it and the current image does not hold the
//! same value.

use crate::config::{
    BANK_BYTES, BANKS, Block, ConfigError, Frame, MAX_BLOCK_DATA, Terminator, bank_writable,
};
use serde::{Deserialize, Serialize};

/// Header (address, bank, count) plus the standard terminator.
pub const BLOCK_OVERHEAD: usize = 4;
pub const CELLS: usize = BANKS * BANK_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigImage {
    cells: Vec<Option<u8>>,
}

impl Default for ConfigImage {
    fn default() -> Self {
        Self {
            cells: vec![None; CELLS],
        }
    }
}

impl ConfigImage {
    pub fn from_frame(frame: &Frame) -> Result<Self, ConfigError> {
        let mut image = Self::default();
        image.apply_blocks(&frame.blocks)?;
        Ok(image)
    }

    pub fn apply_blocks(&mut self, blocks: &[Block]) -> Result<(), ConfigError> {
        for block in blocks {
            block.validate()?;
            let start = block.linear_start();
            for (i, byte) in block.data.iter().enumerate() {
                self.cells[start + i] = Some(*byte);
            }
        }
        Ok(())
    }

    pub fn get(&self, bank: u8, byte: u8) -> Option<u8> {
        self.cells.get(linear(bank, byte)).copied().flatten()
    }

    pub fn set(&mut self, bank: u8, byte: u8, value: u8) -> Result<(), ConfigError> {
        if usize::from(byte) >= BANK_BYTES {
            return Err(ConfigError::BadByteOffset(byte));
        }
        if !bank_writable(bank) {
            return Err(ConfigError::ReservedBank { bank });
        }
        self.cells[linear(bank, byte)] = Some(value);
        Ok(())
    }

    pub fn defined(&self) -> usize {
        self.cells.iter().filter(|c| c.is_some()).count()
    }

    /// Defined bytes per bank, for banks that have any.
    pub fn bank_usage(&self) -> Vec<(u8, usize)> {
        (0..BANKS)
            .filter_map(|bank| {
                let n = self.cells[bank * BANK_BYTES..(bank + 1) * BANK_BYTES]
                    .iter()
                    .filter(|c| c.is_some())
                    .count();
                (n > 0).then_some((bank as u8, n))
            })
            .collect()
    }

    /// Blocks writing every defined byte of this image.
    pub fn to_blocks(&self) -> Vec<Block> {
        Self::default().diff(self)
    }

    /// Smallest standard-terminated block list that makes `self` agree with
    /// `target` on every byte `target` defines.
    ///
    /// Bytes to write form runs in the linear space. Two runs merge when the
    /// gap between them is fully defined in `target` (so the gap is rewritten
    /// with known values) and is no longer than a block's overhead. Runs
    /// longer than 256 bytes split. Blocks may span banks, as the chip writes
    /// linearly; `Block::validate` keeps them out of reserved banks.
    pub fn diff(&self, target: &ConfigImage) -> Vec<Block> {
        let needed: Vec<usize> = (0..CELLS)
            .filter(|&a| target.cells[a].is_some() && target.cells[a] != self.cells[a])
            .collect();
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for a in needed {
            if let Some(last) = runs.last_mut() {
                let gap = a - last.1;
                let gap_ok = (last.1..a).all(|g| target.cells[g].is_some());
                if gap == 0 || (gap_ok && gap <= BLOCK_OVERHEAD) {
                    last.1 = a + 1;
                    continue;
                }
            }
            runs.push((a, a + 1));
        }
        let mut blocks = Vec::new();
        for (start, end) in runs {
            let mut s = start;
            while s < end {
                let e = (s + MAX_BLOCK_DATA).min(end);
                let data = (s..e).map(|a| target.cells[a].unwrap_or(0)).collect();
                blocks.push(Block {
                    bank: (s / BANK_BYTES) as u8,
                    byte: (s % BANK_BYTES) as u8,
                    data,
                    terminator: Terminator::Standard,
                });
                s = e;
            }
        }
        blocks
    }

    /// (bank, byte, old, new) wherever the images differ.
    pub fn changes(&self, other: &ConfigImage) -> Vec<(u8, u8, Option<u8>, Option<u8>)> {
        (0..CELLS)
            .filter(|&a| self.cells[a] != other.cells[a])
            .map(|a| {
                (
                    (a / BANK_BYTES) as u8,
                    (a % BANK_BYTES) as u8,
                    self.cells[a],
                    other.cells[a],
                )
            })
            .collect()
    }
}

/// Bytes a block list occupies in a stream.
pub fn encoded_len(blocks: &[Block]) -> usize {
    blocks.iter().map(Block::encoded_len).sum()
}

fn linear(bank: u8, byte: u8) -> usize {
    usize::from(bank) * BANK_BYTES + usize::from(byte)
}
