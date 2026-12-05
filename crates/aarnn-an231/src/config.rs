// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AN231E04 configuration streams, as exported to `.ahf` files.
//!
//! Format: Anadigm AN231E04 user manual UM000231-U001 (pp. 20-28; repeated
//! in Okika AN231E04UM-G) and Okika's Pi.Ka Quick Start. Every Okika sample
//! file parses into this model and re-serialises byte for byte.
//!
//! ```text
//! 00 x N                       null header (40 clocks finish internal reset)
//! primary frame, per chip:
//!   D5                         sync
//!   B7 20 01 00                AN231E04 device ID
//!   ADDR1                      logical address (not FF)
//!   CONTROL                    see `Control`
//!   blocks
//!   00                         8 clocks to finish (doubles as the separator)
//! update frame:
//!   D5, ADDR (FF = every chip), CONTROL, blocks, 00     (no device ID)
//! block:
//!   1 | DATA_FOLLOWS | CRC_EN | BYTE[4:0]
//!   BANK
//!   COUNT                      0 means 256
//!   DATA x COUNT               written linearly from BANK*32 + BYTE
//!   2A, or CRC16 (CCITT) when CRC_EN
//! ```

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SYNC: u8 = 0xD5;
pub const AN231E04_ID: [u8; 4] = [0xB7, 0x20, 0x01, 0x00];
pub const BLOCK_END: u8 = 0x2A;
pub const BROADCAST: u8 = 0xFF;
pub const BANK_BYTES: usize = 32;
/// Bank byte range (8-bit bank field).
pub const BANKS: usize = 256;
pub const MAX_BLOCK_DATA: usize = 256;
const BLOCK_MARK: u8 = 0x80;
const DATA_FOLLOWS: u8 = 0x40;
const CRC_ENABLE: u8 = 0x20;
const BYTE_MASK: u8 = 0x1F;

/// Banks the host may write: 00 clocks/power, 01 LUT and IO control,
/// 02 IO and routing, 03-0A CAB1..4 banks A/B, 10-17 the 256-byte LUT.
/// Everything else is factory reserved.
pub fn bank_writable(bank: u8) -> bool {
    matches!(bank, 0x00..=0x0A | 0x10..=0x17)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    /// The offending text is not echoed: the service reads files on a
    /// client's behalf and must not disclose their contents.
    #[error("line {line}: expected one hex byte")]
    BadHexLine { line: usize },
    #[error("no configuration data")]
    Empty,
    #[error("offset {offset}: expected sync byte D5, found {found:02X}")]
    NoSync { offset: usize, found: u8 },
    #[error("offset {offset}: stream ends inside {what}")]
    Truncated { offset: usize, what: &'static str },
    #[error("offset {offset}: byte {found:02X} is not a block address (bit 7 clear)")]
    BadBlockMark { offset: usize, found: u8 },
    #[error("offset {offset}: block terminator {found:02X} is not 2A")]
    BadTerminator { offset: usize, found: u8 },
    #[error("offset {offset}: expected the null byte that ends a frame, found {found:02X}")]
    NoFrameEnd { offset: usize, found: u8 },
    #[error("bank {bank:02X} is factory reserved")]
    ReservedBank { bank: u8 },
    #[error("block at bank {bank:02X} byte {byte} has {len} data bytes (1..=256 allowed)")]
    BadBlockLength { bank: u8, byte: u8, len: usize },
    #[error("byte offset {0} is outside a 32-byte bank")]
    BadByteOffset(u8),
    #[error("frame has no blocks")]
    NoBlocks,
    #[error("update frames carry no device ID; a primary header was found")]
    IdInUpdate,
    #[error(
        "primary frame at offset {offset}: device ID {found:02X?} is not the AN231E04's B7 20 01 00"
    )]
    WrongDeviceId { offset: usize, found: [u8; 4] },
    #[error("primary frame at offset {offset}: ADDR1 FF is the broadcast address")]
    BroadcastPrimary { offset: usize },
    #[error("the stream ends without the null byte that closes its last frame")]
    MissingFrameEnd,
    #[error("linear address {0} is outside the 8192-byte configuration space")]
    AddressOutOfRange(usize),
    #[error("chip {0} is not in the board state")]
    NoChip(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Terminator {
    Standard,
    Crc16([u8; 2]),
}

/// One data block: `data` written from linear address `bank * 32 + byte`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub bank: u8,
    pub byte: u8,
    pub data: Vec<u8>,
    pub terminator: Terminator,
}

impl Block {
    pub fn new(bank: u8, byte: u8, data: Vec<u8>) -> Result<Self, ConfigError> {
        let block = Self {
            bank,
            byte,
            data,
            terminator: Terminator::Standard,
        };
        block.validate()?;
        Ok(block)
    }

    /// Block starting at a linear address.
    pub fn at_linear(address: usize, data: Vec<u8>) -> Result<Self, ConfigError> {
        if address >= 256 * BANK_BYTES {
            return Err(ConfigError::AddressOutOfRange(address));
        }
        Self::new(
            (address / BANK_BYTES) as u8,
            (address % BANK_BYTES) as u8,
            data,
        )
    }

    pub fn linear_start(&self) -> usize {
        usize::from(self.bank) * BANK_BYTES + usize::from(self.byte)
    }

    /// Every bank this block touches must be writable.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if usize::from(self.byte) >= BANK_BYTES {
            return Err(ConfigError::BadByteOffset(self.byte));
        }
        let len = self.data.len();
        if len == 0 || len > MAX_BLOCK_DATA {
            return Err(ConfigError::BadBlockLength {
                bank: self.bank,
                byte: self.byte,
                len,
            });
        }
        let start = self.linear_start();
        let end = start + len;
        if end > BANKS * BANK_BYTES {
            return Err(ConfigError::BadBlockLength {
                bank: self.bank,
                byte: self.byte,
                len,
            });
        }
        for bank in start / BANK_BYTES..=(end - 1) / BANK_BYTES {
            if !bank_writable(bank as u8) {
                return Err(ConfigError::ReservedBank { bank: bank as u8 });
            }
        }
        Ok(())
    }

    pub fn encoded_len(&self) -> usize {
        3 + self.data.len()
            + match self.terminator {
                Terminator::Standard => 1,
                Terminator::Crc16(_) => 2,
            }
    }

    fn encode(&self, follows: bool, out: &mut Vec<u8>) {
        let crc = matches!(self.terminator, Terminator::Crc16(_));
        out.push(
            BLOCK_MARK
                | if follows { DATA_FOLLOWS } else { 0 }
                | if crc { CRC_ENABLE } else { 0 }
                | (self.byte & BYTE_MASK),
        );
        out.push(self.bank);
        out.push(if self.data.len() == MAX_BLOCK_DATA {
            0
        } else {
            self.data.len() as u8
        });
        out.extend_from_slice(&self.data);
        match self.terminator {
            Terminator::Standard => out.push(BLOCK_END),
            Terminator::Crc16(crc) => out.extend_from_slice(&crc),
        }
    }
}

/// The CONTROL byte (UM000231 p. 23; bit names as in generated C code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control(pub u8);

impl Control {
    /// Copy shadow SRAM to the live configuration when the frame ends.
    pub const END_EXECUTE: u8 = 0x80;
    /// Enable the internal CFGFLGb/ACTIVATE pull-ups (one chip only).
    pub const PULLUPS: u8 = 0x40;
    /// "1 constant" in the manual; 0 selects short error pulses (Okika).
    pub const RESET_ALL: u8 = 0x20;
    pub const SAFD: u8 = 0x10;
    pub const WRITE_MASK: u8 = 0x07;
    pub const WRITE_DATA: u8 = 0x00;
    /// Write data and apply the clock dividers in the stream.
    pub const WRITE_DATA_CLK: u8 = 0x01;
    pub const SOFT_RESET: u8 = 0x07;

    pub fn end_execute(self) -> bool {
        self.0 & Self::END_EXECUTE != 0
    }
    pub fn pullups(self) -> bool {
        self.0 & Self::PULLUPS != 0
    }
    pub fn write_mode(self) -> u8 {
        self.0 & Self::WRITE_MASK
    }
}

/// Frame header: a primary configuration carries the device ID, an update
/// does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Header {
    Primary { device_id: [u8; 4], addr1: u8 },
    Update { addr: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub header: Header,
    pub control: Control,
    pub blocks: Vec<Block>,
}

impl Frame {
    /// An update frame for chip `addr` (or `BROADCAST`) applying `blocks`
    /// and executing them when it ends.
    pub fn update(addr: u8, blocks: Vec<Block>) -> Self {
        Self {
            header: Header::Update { addr },
            control: Control(Control::END_EXECUTE),
            blocks,
        }
    }

    pub fn data_bytes(&self) -> usize {
        self.blocks.iter().map(|b| b.data.len()).sum()
    }

    /// Frame bytes from sync to the last terminator (without the trailing 00).
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), ConfigError> {
        if self.blocks.is_empty() {
            return Err(ConfigError::NoBlocks);
        }
        out.push(SYNC);
        match self.header {
            Header::Primary { device_id, addr1 } => {
                out.extend_from_slice(&device_id);
                out.push(addr1);
            }
            Header::Update { addr } => out.push(addr),
        }
        out.push(self.control.0);
        let last = self.blocks.len() - 1;
        for (i, block) in self.blocks.iter().enumerate() {
            block.validate()?;
            block.encode(i != last, out);
        }
        Ok(())
    }

    /// A complete stand-alone update stream: sync, header, blocks, `00`.
    pub fn to_update_stream(&self) -> Result<Vec<u8>, ConfigError> {
        let mut out = Vec::new();
        self.encode(&mut out)?;
        out.push(0);
        Ok(out)
    }
}

/// A primary configuration stream: null header, one frame per chip, nulls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigStream {
    pub leading_nulls: usize,
    pub frames: Vec<Frame>,
    /// Null bytes after each frame but the last (one in every sample).
    pub frame_end_nulls: usize,
    pub trailing_nulls: usize,
}

impl ConfigStream {
    pub fn parse(bytes: &[u8]) -> Result<Self, ConfigError> {
        if bytes.is_empty() {
            return Err(ConfigError::Empty);
        }
        let mut pos = 0;
        while pos < bytes.len() && bytes[pos] == 0 {
            pos += 1;
        }
        let leading = pos;
        let mut frames = Vec::new();
        let mut separator = 1;
        let mut trailing = 0;
        while pos < bytes.len() {
            if bytes[pos] != SYNC {
                return Err(ConfigError::NoSync {
                    offset: pos,
                    found: bytes[pos],
                });
            }
            let (frame, next) = parse_frame(bytes, pos, true)?;
            frames.push(frame);
            pos = next;
            let start = pos;
            while pos < bytes.len() && bytes[pos] == 0 {
                pos += 1;
            }
            if pos == start {
                let found = bytes.get(pos).copied().unwrap_or(0);
                if pos < bytes.len() {
                    return Err(ConfigError::NoFrameEnd { offset: pos, found });
                }
            }
            if pos >= bytes.len() {
                trailing = pos - start;
            } else {
                separator = pos - start;
            }
        }
        if frames.is_empty() {
            return Err(ConfigError::Empty);
        }
        if trailing == 0 {
            // The closing null clocks the last frame's data through.
            return Err(ConfigError::MissingFrameEnd);
        }
        Ok(Self {
            leading_nulls: leading,
            frames,
            frame_end_nulls: separator,
            trailing_nulls: trailing,
        })
    }

    pub fn parse_ahf(text: &str) -> Result<Self, ConfigError> {
        Self::parse(&ahf_bytes(text)?)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ConfigError> {
        let mut out = vec![0u8; self.leading_nulls];
        for (i, frame) in self.frames.iter().enumerate() {
            if i > 0 {
                out.extend(std::iter::repeat_n(0u8, self.frame_end_nulls));
            }
            frame.encode(&mut out)?;
        }
        out.extend(std::iter::repeat_n(0u8, self.trailing_nulls));
        Ok(out)
    }

    pub fn to_ahf(&self, crlf: bool) -> Result<String, ConfigError> {
        let eol = if crlf { "\r\n" } else { "\n" };
        Ok(self
            .to_bytes()?
            .iter()
            .map(|b| format!("{b:02X}{eol}"))
            .collect())
    }
}

/// Parse one update stream (`D5 ADDR CONTROL blocks 00`).
pub fn parse_update(bytes: &[u8]) -> Result<Frame, ConfigError> {
    let mut pos = 0;
    while pos < bytes.len() && bytes[pos] == 0 {
        pos += 1;
    }
    if bytes.get(pos) != Some(&SYNC) {
        return Err(ConfigError::NoSync {
            offset: pos,
            found: bytes.get(pos).copied().unwrap_or(0),
        });
    }
    Ok(parse_frame(bytes, pos, false)?.0)
}

/// Bytes of an `.ahf` file (one hex byte per line, blank lines ignored).
pub fn ahf_bytes(text: &str) -> Result<Vec<u8>, ConfigError> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let token = line.trim();
        if token.is_empty() {
            continue;
        }
        let byte = (token.len() <= 2)
            .then(|| u8::from_str_radix(token, 16).ok())
            .flatten()
            .ok_or(ConfigError::BadHexLine { line: i + 1 })?;
        out.push(byte);
    }
    if out.is_empty() {
        return Err(ConfigError::Empty);
    }
    Ok(out)
}

/// CRC16-CCITT (x^16 + x^12 + x^5 + 1), MSB first. The initial value the
/// AN231E04 expects is not documented; no sample uses CRC terminators yet.
pub fn crc16_ccitt(data: &[u8], init: u16) -> u16 {
    let mut crc = init;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn take<'a>(
    bytes: &'a [u8],
    pos: usize,
    n: usize,
    what: &'static str,
) -> Result<&'a [u8], ConfigError> {
    bytes
        .get(pos..pos + n)
        .ok_or(ConfigError::Truncated { offset: pos, what })
}

fn parse_frame(bytes: &[u8], start: usize, primary: bool) -> Result<(Frame, usize), ConfigError> {
    let (header, mut pos) = if primary {
        let h = take(bytes, start, 7, "a primary header")?;
        // A wrong ID makes the chips flag an error, and streaming a guessed
        // ID is a known way to stress the part: refuse before sending.
        let device_id = [h[1], h[2], h[3], h[4]];
        if device_id != AN231E04_ID {
            return Err(ConfigError::WrongDeviceId {
                offset: start,
                found: device_id,
            });
        }
        if h[5] == 0xFF {
            return Err(ConfigError::BroadcastPrimary { offset: start });
        }
        (
            Header::Primary {
                device_id: [h[1], h[2], h[3], h[4]],
                addr1: h[5],
            },
            start + 6,
        )
    } else {
        let h = take(bytes, start, 3, "an update header")?;
        if h[1] == AN231E04_ID[0] && bytes.get(start + 2..start + 5) == Some(&AN231E04_ID[1..4]) {
            return Err(ConfigError::IdInUpdate);
        }
        (Header::Update { addr: h[1] }, start + 2)
    };
    let control = Control(take(bytes, pos, 1, "the control byte")?[0]);
    pos += 1;
    let mut blocks = Vec::new();
    loop {
        let head = take(bytes, pos, 3, "a block header")?;
        if head[0] & BLOCK_MARK == 0 {
            return Err(ConfigError::BadBlockMark {
                offset: pos,
                found: head[0],
            });
        }
        let follows = head[0] & DATA_FOLLOWS != 0;
        let crc = head[0] & CRC_ENABLE != 0;
        let byte = head[0] & BYTE_MASK;
        let bank = head[1];
        let count = if head[2] == 0 {
            MAX_BLOCK_DATA
        } else {
            usize::from(head[2])
        };
        let data = take(bytes, pos + 3, count, "block data")?.to_vec();
        let end = pos + 3 + count;
        let terminator = if crc {
            let t = take(bytes, end, 2, "a block CRC")?;
            pos = end + 2;
            Terminator::Crc16([t[0], t[1]])
        } else {
            let t = take(bytes, end, 1, "a block terminator")?[0];
            if t != BLOCK_END {
                return Err(ConfigError::BadTerminator {
                    offset: end,
                    found: t,
                });
            }
            pos = end + 1;
            Terminator::Standard
        };
        let block = Block {
            bank,
            byte,
            data,
            terminator,
        };
        block.validate()?;
        blocks.push(block);
        if !follows {
            break;
        }
    }
    Ok((
        Frame {
            header,
            control,
            blocks,
        },
        pos,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid one-chip primary stream: 5 nulls, sync, ID, ADDR1 1,
    /// CONTROL C1, one 1-byte block in bank 03, frame-end null.
    fn primary(id: [u8; 4], addr1: u8, closing_null: bool) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 0, 0, SYNC];
        v.extend_from_slice(&id);
        v.extend_from_slice(&[addr1, 0xC1, 0x80, 0x03, 0x01, 0x55, BLOCK_END]);
        if closing_null {
            v.push(0);
        }
        v
    }

    #[test]
    fn primary_streams_are_checked_before_they_reach_a_chip() {
        assert!(ConfigStream::parse(&primary(AN231E04_ID, 1, true)).is_ok());
        assert!(matches!(
            ConfigStream::parse(&primary([0xB7, 0x20, 0x01, 0x01], 1, true)),
            Err(ConfigError::WrongDeviceId { .. })
        ));
        assert!(matches!(
            ConfigStream::parse(&primary(AN231E04_ID, 0xFF, true)),
            Err(ConfigError::BroadcastPrimary { .. })
        ));
        assert!(matches!(
            ConfigStream::parse(&primary(AN231E04_ID, 1, false)),
            Err(ConfigError::MissingFrameEnd)
        ));
    }

    #[test]
    fn bad_ahf_lines_are_not_echoed() {
        let e = ahf_bytes("00\nroot:secret:1:2\n").unwrap_err();
        assert_eq!(e, ConfigError::BadHexLine { line: 2 });
        assert!(!e.to_string().contains("secret"));
    }

    #[test]
    fn linear_addresses_beyond_the_configuration_space_are_refused() {
        assert!(Block::at_linear(3 * 32, vec![1]).is_ok());
        assert_eq!(
            Block::at_linear(8196, vec![1]),
            Err(ConfigError::AddressOutOfRange(8196))
        );
    }

    #[test]
    fn crc16_ccitt_matches_the_standard_check_values() {
        assert_eq!(crc16_ccitt(b"123456789", 0xFFFF), 0x29B1);
        assert_eq!(crc16_ccitt(b"123456789", 0x0000), 0x31C3);
    }

    #[test]
    fn update_frames_round_trip_and_refuse_device_ids() {
        let frame = Frame::update(
            0x01,
            vec![Block::new(0x03, 0, vec![0xFE, 0xFE, 0x04, 0x78]).unwrap()],
        );
        let bytes = frame.to_update_stream().unwrap();
        assert_eq!(
            bytes,
            vec![
                0xD5, 0x01, 0x80, 0x80, 0x03, 0x04, 0xFE, 0xFE, 0x04, 0x78, 0x2A, 0x00
            ]
        );
        assert_eq!(parse_update(&bytes).unwrap(), frame);
        let with_id = [
            0xD5, 0xB7, 0x20, 0x01, 0x00, 0x01, 0xC1, 0x80, 0x03, 0x01, 0x00, 0x2A, 0x00,
        ];
        assert_eq!(parse_update(&with_id), Err(ConfigError::IdInUpdate));
    }

    #[test]
    fn reserved_banks_are_refused() {
        assert_eq!(
            Block::new(0x0B, 0, vec![1]),
            Err(ConfigError::ReservedBank { bank: 0x0B })
        );
        assert_eq!(
            Block::new(0x18, 0, vec![1]),
            Err(ConfigError::ReservedBank { bank: 0x18 })
        );
        // A block that runs from CAB4 bank B (0A) into reserved bank 0B.
        assert_eq!(
            Block::new(0x0A, 30, vec![1, 2, 3]),
            Err(ConfigError::ReservedBank { bank: 0x0B })
        );
        assert!(
            Block::new(0x10, 0, vec![0; 256]).is_ok(),
            "the whole LUT in one block"
        );
    }
}
