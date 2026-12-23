// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The real Freenove Big Hexapod (FNK0052) as one more AARNN body.
//!
//! The robot presents the twin's body record (`sim/content/embodiments/
//! generated/hexapod.json`) to the engine unchanged: the same model and IO
//! digests, the same 38 sensory and 18 output names, the same AER1 reference
//! transport and the same shared motor decoder
//! (`aarnn_embodiment::actuation::Actuation`) as the MuJoCo and Webots
//! adapters. A network grown or trained on the twin therefore binds to the
//! robot without change.
//!
//! Physical actuation is risk class R5: every session starts disarmed, and
//! only a person at the robot's own command line can arm it (`safety`).
//!
//! Layout:
//! - `hardware`: documented hardware facts (single source:
//!   `data/freenove_hexapod_map.json`, shared with the Python contract test);
//! - `drivers`: PCA9685, MPU-6050 and ADS7830 written from their datasheets
//!   over `embedded_hal::i2c::I2c`;
//! - `hal`: the robot-level hardware trait and the board implementation;
//! - `mock`: a register-level simulated robot (the same drivers run on it);
//! - `rpi` (feature `rpi`): the Raspberry Pi bus and GPIO through rppal;
//! - `calibration`, `kinematics`, `servo_model`, `sensors`, `contract`;
//! - `safety`: the supervisor every command passes through;
//! - `bridge`: the 2 ms control loop and the dedicated hardware thread;
//! - `control`: the local arm/disarm/e-stop socket;
//! - `record`, `replay`, `compare`: sim-to-real support.
pub mod bridge;
pub mod calibration;
pub mod compare;
pub mod contract;
pub mod control;
pub mod drivers;
pub mod hal;
pub mod hardware;
pub mod kinematics;
pub mod mock;
pub mod record;
pub mod replay;
#[cfg(feature = "rpi")]
pub mod rpi;
pub mod safety;
pub mod sensors;
pub mod servo_model;

/// Number of leg joints (the twin's 18 outputs).
pub const JOINTS: usize = 18;
/// The engine frame (the record's `io.dt_us`).
pub const FRAME_S: f64 = 0.002;
