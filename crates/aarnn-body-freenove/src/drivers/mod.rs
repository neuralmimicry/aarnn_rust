// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Chip drivers written from the manufacturers' datasheets (no Freenove
//! code). Each is a small value type; the bus is passed to every call, so
//! the three chips share one `embedded_hal::i2c::I2c` (the Pi's bus 1).
pub mod ads7830;
pub mod mpu6050;
pub mod pca9685;

/// Map a bus error to a message naming the chip and operation.
pub(crate) fn bus_error<E: embedded_hal::i2c::Error>(chip: &str, address: u8, error: E) -> String {
    format!("{chip} at 0x{address:02x}: {:?}", error.kind())
}
