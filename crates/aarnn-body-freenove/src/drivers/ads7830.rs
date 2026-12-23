// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! TI ADS7830 8-channel 8-bit ADC (SBAS302C).
//!
//! Command byte: SD C2 C1 C0 PD1 PD0 X X. Single-ended (SD = 1) channel
//! codes: CH0 000, CH1 100, CH2 001, CH3 101, CH4 010, CH5 110, CH6 011,
//! CH7 111. PD = 01: internal reference off, converter on (the Freenove
//! board's setting). The result is one straight-binary byte.
use super::bus_error;
use embedded_hal::i2c::I2c;

pub fn command(channel: u8) -> u8 {
    let code = ((channel << 2) | (channel >> 1)) & 0x07;
    0x80 | (code << 4) | 0x04
}
/// Channel addressed by a single-ended command byte.
pub fn channel(command: u8) -> u8 {
    let code = (command >> 4) & 0x07;
    ((code & 0x03) << 1) | (code >> 2)
}

#[derive(Debug, Clone, Copy)]
pub struct Ads7830 {
    pub address: u8,
}
impl Ads7830 {
    /// Median of three conversions (one byte each).
    pub fn read<B: I2c>(&self, bus: &mut B, ch: u8) -> Result<u8, String> {
        if ch > 7 {
            return Err(format!("ADS7830 channel {ch}"));
        }
        let mut samples = [0u8; 3];
        for s in &mut samples {
            let mut b = [0u8];
            bus.write_read(self.address, &[command(ch)], &mut b)
                .map_err(|e| bus_error("ADS7830", self.address, e))?;
            *s = b[0];
        }
        samples.sort_unstable();
        Ok(samples[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_bytes_follow_the_datasheet_table() {
        assert_eq!(command(0), 0x84);
        assert_eq!(command(4), 0xA4);
        assert_eq!(command(1), 0xC4);
        assert_eq!(command(7), 0xF4);
        for ch in 0..8 {
            assert_eq!(channel(command(ch)), ch);
        }
    }
}
