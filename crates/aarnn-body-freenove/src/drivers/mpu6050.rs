// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! InvenSense MPU-6050 accelerometer and gyroscope (register map
//! RM-MPU-6000A-00 rev 4.2).
//!
//! SMPLRT_DIV 0x19, CONFIG 0x1A (DLPF_CFG [2:0]), GYRO_CONFIG 0x1B (FS_SEL
//! [4:3]), ACCEL_CONFIG 0x1C (AFS_SEL [4:3]), ACCEL_XOUT_H 0x3B (accel,
//! temperature, gyro: 14 big-endian bytes), PWR_MGMT_1 0x6B (reset value 0x40
//! = asleep; bit 7 device reset; CLKSEL 1 = PLL on the X gyro), WHO_AM_I 0x75
//! = 0x68. Sensitivity: 16384/8192/4096/2048 LSB/g, 131/65.5/32.8/16.4
//! LSB/(deg/s); temperature = raw / 340 + 36.53 C.
use super::bus_error;
use embedded_hal::i2c::I2c;
use std::time::Duration;

pub const SMPLRT_DIV: u8 = 0x19;
pub const CONFIG: u8 = 0x1A;
pub const GYRO_CONFIG: u8 = 0x1B;
pub const ACCEL_CONFIG: u8 = 0x1C;
pub const ACCEL_XOUT_H: u8 = 0x3B;
pub const PWR_MGMT_1: u8 = 0x6B;
pub const WHO_AM_I: u8 = 0x75;
pub const WHO_AM_I_VALUE: u8 = 0x68;
pub const G: f64 = 9.80665;

/// PWR_MGMT_1 SLEEP bit.
pub const PWR_MGMT_1_SLEEP: u8 = 0x40;

/// One sample in the sensor's own axes (SI units).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sample {
    pub accel_mps2: [f64; 3],
    pub gyro_rps: [f64; 3],
    pub temp_c: f64,
    /// The 14 register bytes it came from. A live sensor's noise changes
    /// them every sample; a run of identical bytes means a frozen chip.
    pub raw: [u8; 14],
}

#[derive(Debug, Clone, Copy)]
pub struct Mpu6050 {
    pub address: u8,
    /// AFS_SEL 0..=3 (+-2/4/8/16 g).
    pub accel_range: u8,
    /// FS_SEL 0..=3 (+-250/500/1000/2000 deg/s).
    pub gyro_range: u8,
    /// DLPF_CFG 0..=6.
    pub dlpf: u8,
}
impl Default for Mpu6050 {
    /// +-4 g and +-1000 deg/s cover the twin's normalisation bounds (+-20
    /// m/s^2, +-10 rad/s); DLPF 3 (44/42 Hz) rejects servo vibration.
    fn default() -> Self {
        Self {
            address: 0x68,
            accel_range: 1,
            gyro_range: 2,
            dlpf: 3,
        }
    }
}
impl Mpu6050 {
    pub fn accel_lsb_per_g(&self) -> f64 {
        16384. / f64::from(1u16 << self.accel_range.min(3))
    }
    pub fn gyro_lsb_per_dps(&self) -> f64 {
        [131., 65.5, 32.8, 16.4][usize::from(self.gyro_range.min(3))]
    }
    pub fn init<B: I2c>(&self, bus: &mut B, delay: &mut dyn FnMut(Duration)) -> Result<(), String> {
        let a = self.address;
        let err = |e| bus_error("MPU-6050", a, e);
        bus.write(a, &[PWR_MGMT_1, 0x80]).map_err(err)?;
        delay(Duration::from_millis(100));
        bus.write(a, &[PWR_MGMT_1, 0x01]).map_err(err)?;
        delay(Duration::from_millis(10));
        let mut who = [0u8];
        bus.write_read(a, &[WHO_AM_I], &mut who).map_err(err)?;
        if who[0] != WHO_AM_I_VALUE {
            return Err(format!(
                "MPU-6050 at 0x{a:02x}: WHO_AM_I 0x{:02x}, expected 0x68",
                who[0]
            ));
        }
        bus.write(a, &[SMPLRT_DIV, 0]).map_err(err)?;
        bus.write(a, &[CONFIG, self.dlpf.min(6)]).map_err(err)?;
        bus.write(a, &[GYRO_CONFIG, self.gyro_range.min(3) << 3])
            .map_err(err)?;
        bus.write(a, &[ACCEL_CONFIG, self.accel_range.min(3) << 3])
            .map_err(err)?;
        Ok(())
    }
    pub fn read<B: I2c>(&self, bus: &mut B) -> Result<Sample, String> {
        let mut raw = [0u8; 14];
        bus.write_read(self.address, &[ACCEL_XOUT_H], &mut raw)
            .map_err(|e| bus_error("MPU-6050", self.address, e))?;
        Ok(self.convert(&raw))
    }
    /// Is the chip awake? (PWR_MGMT_1 SLEEP clear; a brown-out or reset
    /// puts it back to sleep, and an asleep chip returns stale registers.)
    pub fn awake<B: I2c>(&self, bus: &mut B) -> Result<bool, String> {
        let mut reg = [0u8];
        bus.write_read(self.address, &[PWR_MGMT_1], &mut reg)
            .map_err(|e| bus_error("MPU-6050", self.address, e))?;
        Ok(reg[0] & (PWR_MGMT_1_SLEEP | 0x80) == 0)
    }
    pub fn convert(&self, raw: &[u8; 14]) -> Sample {
        let word = |i: usize| f64::from(i16::from_be_bytes([raw[2 * i], raw[2 * i + 1]]));
        let a = G / self.accel_lsb_per_g();
        let w = 1f64.to_radians() / self.gyro_lsb_per_dps();
        Sample {
            accel_mps2: [word(0) * a, word(1) * a, word(2) * a],
            temp_c: word(3) / 340. + 36.53,
            gyro_rps: [word(4) * w, word(5) * w, word(6) * w],
            raw: *raw,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversion_follows_the_register_map() {
        let m = Mpu6050::default();
        assert_eq!(m.accel_lsb_per_g(), 8192.);
        assert_eq!(m.gyro_lsb_per_dps(), 32.8);
        let mut raw = [0u8; 14];
        raw[4..6].copy_from_slice(&8192i16.to_be_bytes()); // +1 g on Z
        raw[6..8].copy_from_slice(&(-521i16).to_be_bytes()); // 35.0 C
        raw[8..10].copy_from_slice(&328i16.to_be_bytes()); // 10 deg/s on X
        let s = m.convert(&raw);
        assert!((s.accel_mps2[2] - G).abs() < 1e-12);
        assert!((s.temp_c - (36.53 - 521. / 340.)).abs() < 1e-12);
        assert!((s.gyro_rps[0] - 10f64.to_radians()).abs() < 1e-12);
    }
}
