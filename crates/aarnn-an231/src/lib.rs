// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AN231E04 FPAA configuration and Okika Pi.Ka board control.
//!
//! - [`cam`]: CAM parameter models mapped from hardware (sine oscillator,
//!   comparator, clocks).
//! - [`client`]: client for `pika serve`, for programs that drive the FPAA
//!   without owning the board (AMES experiments, AARNN networks).
//! - [`config`]: configuration streams (`.ahf`) parsed and re-serialised byte
//!   for byte.
//! - [`image`]: a chip's configuration memory as a bank/address map, and the
//!   minimal block list between two images (the basis for dynamic
//!   reconfiguration).
//! - [`manager`]: the host's record of what every chip holds (there is no
//!   readback) and the minimal update frame to a target image.
//! - [`measure`]: frequency estimates from sampled IO5 levels.
//! - [`routing`]: decoded clocks, CAB layouts and their input selects, the
//!   IO5 output selector, the LUT, and models of the bilinear filter, gain
//!   and biquad CAMs (docs/an231/routing.md).
//! - `pika` (feature `pika`, Linux): GPIO/SPI access to a Pi.Ka HAT.
//! - `control` and `service` (feature `pika`): checked live updates,
//!   closed-loop CAM tuning, self-healing, and `pika serve`.

pub mod cam;
pub mod client;
pub mod config;
#[cfg(all(feature = "pika", target_os = "linux"))]
pub mod control;
pub mod image;
pub mod manager;
pub mod measure;
#[cfg(all(feature = "pika", target_os = "linux"))]
pub mod pika;
pub mod routing;
#[cfg(all(feature = "pika", target_os = "linux"))]
pub mod service;
