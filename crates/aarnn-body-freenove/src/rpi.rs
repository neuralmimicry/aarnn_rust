// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The Raspberry Pi side (feature `rpi`, through `rppal`, MIT): I2C bus 1
//! for the three chips, and GPIO for the HC-SR04 sonar, the buzzer, the
//! optional servo-power line, the optional e-stop button and the optional
//! camera luminance.
//!
//! Slow sources run on their own threads and leave their newest result in a
//! slot; `BoardGpio` calls only read the slots, so the hardware thread never
//! waits for an echo or a camera frame.
use crate::{
    drivers::pca9685::Pca9685,
    hal::{BoardConfig, BoardGpio, BoardHal, LumaSample, SonarSample},
    hardware::map,
};
use rppal::{
    gpio::{Gpio, InputPin, OutputPin, Trigger},
    i2c::I2c,
};
use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Speed of sound used for the sonar (m/s, ~20 C dry air).
pub const SPEED_OF_SOUND: f64 = 343.0;

#[derive(Debug, Clone, Default)]
pub struct PiOptions {
    /// Drive the servo-power line (Freenove code: BCM4, high = servos off).
    /// Off until the owner has verified it on the board. Once driven it is
    /// left high (servos off) when the process exits.
    pub servo_power_gpio: Option<u8>,
    /// E-stop button input, NORMALLY CLOSED to ground with the internal
    /// pull-up: closed = low = run; pressed (contact open) or a cut wire =
    /// high = stop. Off by default: the hook for a button added later.
    pub estop_gpio: Option<u8>,
    /// Centre-patch luminance from the Pi camera via `rpicam-vid`.
    pub camera: bool,
    pub sonar: bool,
}

pub struct PiGpio {
    buzzer: OutputPin,
    power: Option<OutputPin>,
    button: Option<InputPin>,
    sonar: Option<Arc<Mutex<Option<SonarSample>>>>,
    luma: Option<Arc<Mutex<Option<LumaSample>>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
    camera: Option<Arc<Mutex<Option<Child>>>>,
}

fn sonar_loop(
    mut trigger: OutputPin,
    mut echo: InputPin,
    slot: Arc<Mutex<Option<SonarSample>>>,
    stop: Arc<AtomicBool>,
) {
    if echo.set_interrupt(Trigger::Both, None).is_err() {
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        let cycle = Instant::now();
        trigger.set_high();
        let t = Instant::now();
        while t.elapsed() < Duration::from_micros(12) {
            std::hint::spin_loop();
        }
        trigger.set_low();
        // Rising edge within 30 ms, then the falling edge within 25 ms
        // (4 m round trip); edge times come from the kernel.
        let distance = match echo.poll_interrupt(true, Some(Duration::from_millis(30))) {
            Ok(Some(rise)) if rise.trigger == Trigger::RisingEdge => {
                match echo.poll_interrupt(false, Some(Duration::from_millis(25))) {
                    Ok(Some(fall)) if fall.trigger == Trigger::FallingEdge => {
                        let s = fall.timestamp.saturating_sub(rise.timestamp).as_secs_f64();
                        Some(s * SPEED_OF_SOUND / 2.)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Ok(mut s) = slot.lock() {
            *s = Some(SonarSample {
                at: Instant::now(),
                distance_m: distance.filter(|d| (0.02..=4.0).contains(d)),
            });
        }
        // HC-SR04: at least 60 ms between pings.
        let wait = Duration::from_millis(60).saturating_sub(cycle.elapsed());
        thread::sleep(wait);
    }
}

fn camera_loop(
    child: Arc<Mutex<Option<Child>>>,
    slot: Arc<Mutex<Option<LumaSample>>>,
    stop: Arc<AtomicBool>,
    w: usize,
    h: usize,
) {
    let Some(mut out) = child
        .lock()
        .ok()
        .and_then(|mut c| c.as_mut().and_then(|c| c.stdout.take()))
    else {
        return;
    };
    let frame = w * h * 3 / 2;
    let mut buf = vec![0u8; frame];
    while !stop.load(Ordering::Relaxed) {
        if out.read_exact(&mut buf).is_err() {
            return;
        }
        // Luma plane, centre quarter.
        let (x0, x1, y0, y1) = (w / 4, 3 * w / 4, h / 4, 3 * h / 4);
        let mut sum = 0u64;
        for y in y0..y1 {
            sum += buf[y * w + x0..y * w + x1]
                .iter()
                .map(|v| u64::from(*v))
                .sum::<u64>();
        }
        let n = ((x1 - x0) * (y1 - y0)) as f64;
        if let Ok(mut s) = slot.lock() {
            *s = Some(LumaSample {
                at: Instant::now(),
                luminance: sum as f64 / n / 255.,
            });
        }
    }
}

impl PiGpio {
    pub fn open(opts: &PiOptions) -> Result<Self, String> {
        let m = map();
        let gpio = Gpio::new().map_err(|e| format!("gpio: {e}"))?;
        let pin = |n: u8| gpio.get(n).map_err(|e| format!("gpio {n}: {e}"));
        let buzzer = pin(m.gpio_bcm.buzzer)?.into_output_low();
        let power = match opts.servo_power_gpio {
            // High = servo power off (from the vendor code; unverified).
            // Not reset on drop: the line stays high (off) after exit
            // instead of floating back to an input.
            Some(n) => {
                let mut p = pin(n)?.into_output_high();
                p.set_reset_on_drop(false);
                Some(p)
            }
            None => None,
        };
        let button = match opts.estop_gpio {
            Some(n) => Some(pin(n)?.into_input_pullup()),
            None => None,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let sonar = if opts.sonar {
            let slot = Arc::new(Mutex::new(None));
            let trigger = pin(m.gpio_bcm.sonar_trigger)?.into_output_low();
            let echo = pin(m.gpio_bcm.sonar_echo)?.into_input();
            let (s, st) = (slot.clone(), stop.clone());
            threads.push(
                thread::Builder::new()
                    .name("freenove-sonar".into())
                    .spawn(move || sonar_loop(trigger, echo, s, st))
                    .map_err(|e| e.to_string())?,
            );
            Some(slot)
        } else {
            None
        };
        let (luma, camera) = if opts.camera {
            let (w, h) = (64, 48);
            let child = Command::new("rpicam-vid")
                .args([
                    "-t",
                    "0",
                    "-n",
                    "--codec",
                    "yuv420",
                    "--width",
                    "64",
                    "--height",
                    "48",
                    "--framerate",
                    "15",
                    "-o",
                    "-",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("rpicam-vid: {e}"))?;
            let child = Arc::new(Mutex::new(Some(child)));
            let slot = Arc::new(Mutex::new(None));
            let (c, s, st) = (child.clone(), slot.clone(), stop.clone());
            threads.push(
                thread::Builder::new()
                    .name("freenove-camera".into())
                    .spawn(move || camera_loop(c, s, st, w, h))
                    .map_err(|e| e.to_string())?,
            );
            (Some(slot), Some(child))
        } else {
            (None, None)
        };
        Ok(Self {
            buzzer,
            power,
            button,
            sonar,
            luma,
            stop,
            threads,
            camera,
        })
    }
}
impl Drop for PiGpio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.buzzer.set_low();
        if let Some(p) = self.power.as_mut() {
            p.set_high();
        }
        if let Some(c) = &self.camera
            && let Ok(mut c) = c.lock()
            && let Some(child) = c.as_mut()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
impl BoardGpio for PiGpio {
    fn sonar(&mut self) -> Option<SonarSample> {
        self.sonar.as_ref().and_then(|s| *s.lock().ok()?)
    }
    fn set_buzzer(&mut self, on: bool) -> Result<(), String> {
        if on {
            self.buzzer.set_high();
        } else {
            self.buzzer.set_low();
        }
        Ok(())
    }
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String> {
        Ok(match self.power.as_mut() {
            Some(p) => {
                if on {
                    p.set_low();
                } else {
                    p.set_high();
                }
                true
            }
            None => false,
        })
    }
    fn estop_button(&mut self) -> Option<bool> {
        // Normally closed: anything but a closed contact to ground stops.
        self.button.as_ref().map(|b| b.is_high())
    }
    fn luminance(&mut self) -> Option<LumaSample> {
        self.luma.as_ref().and_then(|s| *s.lock().ok()?)
    }
}

pub type PiRobot = BoardHal<I2c, PiGpio>;

fn open_bus() -> Result<I2c, String> {
    let m = map();
    let i2c = I2c::with_bus(m.i2c_bus).map_err(|e| format!("i2c bus {}: {e}", m.i2c_bus))?;
    // Bound every transaction (10 ms resolution).
    i2c.set_timeout(20)
        .map_err(|e| format!("i2c timeout: {e}"))?;
    Ok(i2c)
}

/// The real robot: I2C bus 1 (400 kHz set in `config.txt`) and the GPIO,
/// with the drivers configured from the calibration (`BoardConfig`).
pub fn robot(opts: &PiOptions, cfg: BoardConfig) -> Result<PiRobot, String> {
    let i2c = open_bus()?;
    let gpio = PiGpio::open(opts)?;
    Ok(BoardHal::new(i2c, gpio, cfg))
}

/// Drive the servo-power line off (high, the vendor code's "servo power
/// disable") and leave it so after this process exits. Needs no bus and no
/// hardware lock: the guard uses it while the bus is still held by a dying
/// process.
pub fn cut_servo_power(gpio: u8) -> Result<(), String> {
    let pin = Gpio::new()
        .and_then(|g| g.get(gpio))
        .map_err(|e| format!("servo-power GPIO {gpio}: {e}"))?;
    let mut p = pin.into_output_high();
    p.set_reset_on_drop(false);
    Ok(())
}

/// The guard's last resort after the bridge died without relaxing: open the
/// bus on its own (no sonar, camera or buzzer), relax both PCA9685s
/// (ALL_LED_OFF plus every channel's full-off bit), retrying each chip for
/// up to `retry_for`, and drive the servo-power line off when one is
/// configured. Returns each chip's outcome.
pub fn last_resort_relax(
    servo_power_gpio: Option<u8>,
    retry_for: Duration,
) -> Vec<(u8, Result<(), String>)> {
    let m = map();
    if let Some(n) = servo_power_gpio {
        let _ = cut_servo_power(n);
    }
    let mut bus = match open_bus() {
        Ok(b) => b,
        Err(e) => {
            return m
                .pca9685
                .boards
                .iter()
                .map(|b| (b.address, Err(e.clone())))
                .collect();
        }
    };
    let deadline = Instant::now() + retry_for;
    let chips: Vec<Pca9685> = m
        .pca9685
        .boards
        .iter()
        .map(|b| {
            Pca9685::new(
                b.address,
                m.pca9685.oscillator_hz,
                m.pca9685.pwm_hz,
                [m.pca9685.pulse_us_at_0_deg, m.pca9685.pulse_us_at_180_deg],
            )
        })
        .collect();
    let mut out: Vec<(u8, Result<(), String>)> = chips
        .iter()
        .map(|c| (c.address, c.relax_chip(&mut bus)))
        .collect();
    while out.iter().any(|(_, r)| r.is_err()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        for (c, (_, r)) in chips.iter().zip(out.iter_mut()) {
            if r.is_err() {
                *r = c.relax_chip(&mut bus);
            }
        }
    }
    out
}
