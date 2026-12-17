// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! NXP PCA9685 16-channel, 12-bit PWM controller (datasheet Rev. 4).
//!
//! Registers (datasheet section 7.3): MODE1 0x00, MODE2 0x01, LED0_ON_L 0x06
//! (four bytes per channel: ON_L, ON_H, OFF_L, OFF_H), ALL_LED_OFF_H 0xFD,
//! PRE_SCALE 0xFE. MODE1 bits: RESTART 7, AI (auto-increment) 5, SLEEP 4.
//! Bit 4 of LEDn_OFF_H is "full off" and wins over full on (7.3.3). PRE_SCALE
//! is writable only while SLEEP is set; the oscillator needs 500 us after
//! SLEEP is cleared (7.3.1). prescale = round(osc / (4096 x f)) - 1 (7.3.5).
use super::bus_error;
use embedded_hal::i2c::I2c;
use std::time::Duration;

pub const MODE1: u8 = 0x00;
pub const MODE2: u8 = 0x01;
pub const LED0_ON_L: u8 = 0x06;
pub const ALL_LED_OFF_H: u8 = 0xFD;
pub const PRE_SCALE: u8 = 0xFE;
pub const MODE1_RESTART: u8 = 0x80;
pub const MODE1_AI: u8 = 0x20;
pub const MODE1_SLEEP: u8 = 0x10;
pub const MODE2_OUTDRV: u8 = 0x04;
/// Full on/off bit in LEDn_ON_H / LEDn_OFF_H and ALL_LED_OFF_H.
pub const FULL: u8 = 0x10;

/// PRE_SCALE value for a PWM frequency (the register's range is 3..=255).
pub fn prescale(oscillator_hz: f64, pwm_hz: f64) -> u8 {
    ((oscillator_hz / (4096. * pwm_hz)).round() - 1.).clamp(3., 255.) as u8
}
/// Actual PWM period (s) of a prescale value.
pub fn period_s(oscillator_hz: f64, prescale: u8) -> f64 {
    4096. * (f64::from(prescale) + 1.) / oscillator_hz
}

#[derive(Debug, Clone, Copy)]
pub struct Pca9685 {
    pub address: u8,
    pub oscillator_hz: f64,
    pub prescale: u8,
    /// Every pulse is clamped into this range before it reaches the chip
    /// (the servos' documented 0..180 deg travel), whatever the caller asks.
    pub pulse_range_us: [f64; 2],
}
impl Pca9685 {
    pub fn new(address: u8, oscillator_hz: f64, pwm_hz: f64, pulse_range_us: [f64; 2]) -> Self {
        Self {
            address,
            oscillator_hz,
            prescale: prescale(oscillator_hz, pwm_hz),
            pulse_range_us,
        }
    }
    /// Bring the chip up with every output off. The outputs are switched off
    /// first: a stock server that ran before may have left servos driven.
    pub fn init<B: I2c>(&self, bus: &mut B, delay: &mut dyn FnMut(Duration)) -> Result<(), String> {
        let a = self.address;
        let w =
            |bus: &mut B, bytes: &[u8]| bus.write(a, bytes).map_err(|e| bus_error("PCA9685", a, e));
        w(bus, &[ALL_LED_OFF_H, FULL])?;
        // Oscillator off (SLEEP) so PRE_SCALE is writable; AI for channel writes.
        w(bus, &[MODE1, MODE1_SLEEP | MODE1_AI])?;
        w(bus, &[PRE_SCALE, self.prescale])?;
        w(bus, &[MODE2, MODE2_OUTDRV])?;
        w(bus, &[MODE1, MODE1_AI])?;
        delay(Duration::from_micros(600));
        Ok(())
    }
    pub fn period_s(&self) -> f64 {
        period_s(self.oscillator_hz, self.prescale)
    }
    /// 12-bit OFF count for a pulse width (ON at count 0).
    pub fn counts(&self, pulse_us: f64) -> u16 {
        (pulse_us * 1e-6 / self.period_s() * 4096.)
            .round()
            .clamp(0., 4095.) as u16
    }
    /// The pulse a request becomes on the wire (clamped to the servo range).
    pub fn clamp_pulse_us(&self, pulse_us: f64) -> f64 {
        let [lo, hi] = self.pulse_range_us;
        pulse_us.clamp(lo.min(hi), hi.max(lo))
    }
    pub fn set_pulse_us<B: I2c>(
        &self,
        bus: &mut B,
        channel: u8,
        pulse_us: f64,
    ) -> Result<(), String> {
        if channel > 15 || !pulse_us.is_finite() {
            return Err(format!("PCA9685 channel {channel} pulse {pulse_us}"));
        }
        let off = self.counts(self.clamp_pulse_us(pulse_us));
        bus.write(
            self.address,
            &[
                LED0_ON_L + 4 * channel,
                0,
                0,
                (off & 0xFF) as u8,
                (off >> 8) as u8,
            ],
        )
        .map_err(|e| bus_error("PCA9685", self.address, e))
    }
    /// Output off (servo relaxed: no pulses).
    pub fn set_off<B: I2c>(&self, bus: &mut B, channel: u8) -> Result<(), String> {
        if channel > 15 {
            return Err(format!("PCA9685 channel {channel}"));
        }
        bus.write(self.address, &[LED0_ON_L + 4 * channel, 0, 0, 0, FULL])
            .map_err(|e| bus_error("PCA9685", self.address, e))
    }
    /// Every output off in one write (ALL_LED_OFF_H full-off bit).
    pub fn all_off<B: I2c>(&self, bus: &mut B) -> Result<(), String> {
        bus.write(self.address, &[ALL_LED_OFF_H, FULL])
            .map_err(|e| bus_error("PCA9685", self.address, e))
    }
    /// Relax the whole chip and report whether every write was acknowledged:
    /// ALL_LED_OFF_H full off, then each channel's LEDn_OFF_H full off. Each
    /// write is a single register (two bytes), so it works whether or not
    /// auto-increment is set (a chip reset by a brown-out has AI clear), and
    /// a write cut short by a NACK cannot leave a half-written channel. Every
    /// write is attempted even after a failure.
    pub fn relax_chip<B: I2c>(&self, bus: &mut B) -> Result<(), String> {
        let mut first = self.all_off(bus).err();
        for ch in 0..16u8 {
            if let Err(e) = bus.write(self.address, &[LED0_ON_L + 4 * ch + 3, FULL])
                && first.is_none()
            {
                first = Some(bus_error("PCA9685", self.address, e));
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prescale_and_counts_follow_the_datasheet() {
        // 25 MHz / (4096 x 50 Hz) = 122.07 -> 121 (period 19.99 ms).
        assert_eq!(prescale(25e6, 50.), 121);
        assert_eq!(prescale(25e6, 1526.), 3);
        // 0xFF is about 23.8 Hz (the datasheet rounds it to 24 Hz); slower
        // requests clamp to it.
        assert_eq!(prescale(25e6, 23.84), 255);
        assert_eq!(prescale(25e6, 10.), 255);
        let p = Pca9685::new(0x40, 25e6, 50., [500., 2500.]);
        assert!((p.period_s() - 0.019_988).abs() < 1e-5);
        // 1500 us centre ~ 307 counts; the servo range 500..2500 us.
        assert_eq!(p.counts(1500.), 307);
        assert_eq!(p.counts(500.), 102);
        assert_eq!(p.counts(2500.), 512);
        assert_eq!(p.counts(1e9), 4095);
        // Requests outside the servo range are clamped before the wire.
        assert_eq!(p.clamp_pulse_us(2611.), 2500.);
        assert_eq!(p.clamp_pulse_us(120.), 500.);
        assert_eq!(p.clamp_pulse_us(1500.), 1500.);
    }
}
