// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Robot-level hardware interface. `BoardHal` is the one implementation: the
//! Freenove control board's three I2C chips (datasheet drivers) plus a GPIO
//! side. The real robot instantiates it with the Pi's bus and GPIO
//! (`crate::rpi`), the tests with the register-level simulation
//! (`crate::mock`), so the same driver code runs in both.
//!
//! Every call may block for a bus transaction; only the dedicated hardware
//! thread (`crate::bridge::HardwareThread`) or a CLI tool calls it, never the
//! async runtime.
use crate::drivers::{ads7830::Ads7830, mpu6050::Mpu6050, pca9685::Pca9685};
use crate::hardware::{HardwareMap, map};
use embedded_hal::i2c::I2c;
use std::time::{Duration, Instant};

pub use crate::drivers::mpu6050::Sample as ImuSample;

/// One servo output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ServoOut {
    /// No pulses: the servo is unpowered and back-drivable.
    Relax,
    /// Pulse width in microseconds.
    PulseUs(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatterySample {
    pub load_v: f64,
    pub pi_v: f64,
    pub load_count: u8,
    pub pi_count: u8,
}

/// Latest HC-SR04 measurement: `None` distance = no echo within range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SonarSample {
    pub at: Instant,
    pub distance_m: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaSample {
    pub at: Instant,
    pub luminance: f64,
}

/// The non-I2C side of the board: sonar, buzzer, optional servo-power line,
/// optional e-stop button, optional camera luminance. Slow sources (sonar
/// pings, camera frames) run on their own threads; these calls only read
/// their latest results.
pub trait BoardGpio: Send {
    fn sonar(&mut self) -> Option<SonarSample>;
    fn set_buzzer(&mut self, on: bool) -> Result<(), String>;
    /// Switch servo power when a power line is configured. Returns whether a
    /// line exists.
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String>;
    /// `Some(pressed)` when an e-stop button input is configured.
    fn estop_button(&mut self) -> Option<bool>;
    fn luminance(&mut self) -> Option<LumaSample>;
}

/// What the hardware thread needs from a robot.
pub trait RobotHal: Send {
    /// Bring up the chips with every servo relaxed.
    fn init(&mut self) -> Result<(), String>;
    /// Write outputs by Freenove channel number (0..31).
    fn write_servos(&mut self, outputs: &[(u8, ServoOut)]) -> Result<(), String>;
    /// Every output of both boards off.
    fn relax_all(&mut self) -> Result<(), String>;
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String>;
    /// IMU sample in the sensor's own axes.
    fn read_imu(&mut self) -> Result<ImuSample, String>;
    fn read_battery(&mut self) -> Result<BatterySample, String>;
    fn sonar(&mut self) -> Option<SonarSample>;
    fn estop_button(&mut self) -> Option<bool>;
    fn set_buzzer(&mut self, on: bool) -> Result<(), String>;
    fn luminance(&mut self) -> Option<LumaSample>;
}

/// A boxed robot is a robot (the CLI picks the real or simulated one at run
/// time).
impl<T: RobotHal + ?Sized> RobotHal for Box<T> {
    fn init(&mut self) -> Result<(), String> {
        (**self).init()
    }
    fn write_servos(&mut self, outputs: &[(u8, ServoOut)]) -> Result<(), String> {
        (**self).write_servos(outputs)
    }
    fn relax_all(&mut self) -> Result<(), String> {
        (**self).relax_all()
    }
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String> {
        (**self).set_servo_power(on)
    }
    fn read_imu(&mut self) -> Result<ImuSample, String> {
        (**self).read_imu()
    }
    fn read_battery(&mut self) -> Result<BatterySample, String> {
        (**self).read_battery()
    }
    fn sonar(&mut self) -> Option<SonarSample> {
        (**self).sonar()
    }
    fn estop_button(&mut self) -> Option<bool> {
        (**self).estop_button()
    }
    fn set_buzzer(&mut self, on: bool) -> Result<(), String> {
        (**self).set_buzzer(on)
    }
    fn luminance(&mut self) -> Option<LumaSample> {
        (**self).luminance()
    }
}

/// Board configuration that is not a fixed hardware fact.
#[derive(Debug, Clone)]
pub struct BoardConfig {
    pub pwm_hz: f64,
    pub oscillator_hz: f64,
    pub volts_per_count: f64,
    pub load_channel: u8,
    pub pi_channel: u8,
    pub imu: Mpu6050,
}
impl BoardConfig {
    pub fn from_map(m: &HardwareMap) -> Self {
        Self {
            pwm_hz: m.pca9685.pwm_hz,
            oscillator_hz: m.pca9685.oscillator_hz,
            volts_per_count: m.adc.volts_per_count,
            load_channel: m.adc.load_channel,
            pi_channel: m.adc.pi_channel,
            imu: Mpu6050 {
                address: m.imu.address,
                ..Mpu6050::default()
            },
        }
    }
}

pub struct BoardHal<B, G> {
    pub bus: B,
    pub gpio: G,
    boards: Vec<(u8, Pca9685)>,
    imu: Mpu6050,
    adc: Ads7830,
    cfg: BoardConfig,
    delay: fn(Duration),
}
impl<B: I2c + Send, G: BoardGpio> BoardHal<B, G> {
    pub fn new(bus: B, gpio: G, cfg: BoardConfig) -> Self {
        let m = map();
        Self {
            bus,
            gpio,
            boards: m
                .pca9685
                .boards
                .iter()
                .map(|b| {
                    (
                        b.first_channel,
                        Pca9685::new(b.address, cfg.oscillator_hz, cfg.pwm_hz),
                    )
                })
                .collect(),
            imu: cfg.imu,
            adc: Ads7830 {
                address: m.adc.address,
            },
            cfg,
            delay: std::thread::sleep,
        }
    }
    /// Replace the blocking delay (tests use a no-op).
    pub fn with_delay(mut self, delay: fn(Duration)) -> Self {
        self.delay = delay;
        self
    }
    fn board(&self, freenove: u8) -> Result<(Pca9685, u8), String> {
        self.boards
            .iter()
            .find(|(first, _)| (*first..first + 16).contains(&freenove))
            .map(|(first, p)| (*p, freenove - first))
            .ok_or_else(|| format!("servo channel {freenove} outside 0..31"))
    }
}
impl<B: I2c + Send, G: BoardGpio> RobotHal for BoardHal<B, G> {
    fn init(&mut self) -> Result<(), String> {
        let sleep = self.delay;
        let mut delay = move |d| sleep(d);
        for (_, board) in &self.boards {
            board.init(&mut self.bus, &mut delay)?;
        }
        self.imu.init(&mut self.bus, &mut delay)?;
        Ok(())
    }
    fn write_servos(&mut self, outputs: &[(u8, ServoOut)]) -> Result<(), String> {
        for &(channel, out) in outputs {
            let (board, ch) = self.board(channel)?;
            match out {
                ServoOut::Relax => board.set_off(&mut self.bus, ch)?,
                ServoOut::PulseUs(us) => board.set_pulse_us(&mut self.bus, ch, us)?,
            }
        }
        Ok(())
    }
    fn relax_all(&mut self) -> Result<(), String> {
        // Try every board even if one fails; report the first failure.
        let mut first = Ok(());
        for (_, board) in &self.boards {
            if let Err(e) = board.all_off(&mut self.bus)
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String> {
        self.gpio.set_servo_power(on)
    }
    fn read_imu(&mut self) -> Result<ImuSample, String> {
        self.imu.read(&mut self.bus)
    }
    fn read_battery(&mut self) -> Result<BatterySample, String> {
        let load_count = self.adc.read(&mut self.bus, self.cfg.load_channel)?;
        let pi_count = self.adc.read(&mut self.bus, self.cfg.pi_channel)?;
        Ok(BatterySample {
            load_v: f64::from(load_count) * self.cfg.volts_per_count,
            pi_v: f64::from(pi_count) * self.cfg.volts_per_count,
            load_count,
            pi_count,
        })
    }
    fn sonar(&mut self) -> Option<SonarSample> {
        self.gpio.sonar()
    }
    fn estop_button(&mut self) -> Option<bool> {
        self.gpio.estop_button()
    }
    fn set_buzzer(&mut self, on: bool) -> Result<(), String> {
        self.gpio.set_buzzer(on)
    }
    fn luminance(&mut self) -> Option<LumaSample> {
        self.gpio.luminance()
    }
}
