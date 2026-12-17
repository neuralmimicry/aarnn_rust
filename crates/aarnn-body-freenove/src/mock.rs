// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A register-level simulated Freenove control board. `SimBus` answers I2C
//! transactions like the PCA9685s, the MPU-6050 and the ADS7830 do
//! (including the datasheet rules the drivers depend on: PRE_SCALE only
//! while SLEEP, auto-increment only with AI, ALL_LED registers loading every
//! channel, an asleep IMU holding its last sample). `SimGpio` stands in for the sonar,
//! buzzer, servo-power line, e-stop button and camera.
//!
//! Tests share `Arc<Mutex<SimWorld>>` with the robot to inject faults (a
//! NACKing chip, a write cut short by a NACK, a frozen or sleeping IMU, a
//! hung or panicking bus call, a flat battery, a tilted body, a pressed
//! button) and to read back the pulses the bridge actually put on the wire.
//! The IMU adds a few LSB of deterministic noise, as a live sensor does.
//!
//! `SimWorld::on_board_file` keeps the PCA9685 registers in a file instead,
//! so several processes share one simulated board the way the bridge, its
//! guard and `relax` share the real chips on the bus: a test can kill or
//! stop the bridge and see what its guard put on the servo outputs, and
//! `nack_pca_while` fails that process's servo bus while a file exists.
use crate::drivers::{ads7830, mpu6050, pca9685};
use crate::hal::{BoardConfig, BoardGpio, BoardHal, LumaSample, SonarSample};
use crate::hardware::map;
use embedded_hal::i2c::{self, ErrorKind, I2c, NoAcknowledgeSource, Operation};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct SimWorld {
    /// PCA9685 register files by address.
    pub pca: BTreeMap<u8, [u8; 256]>,
    pub imu_regs: [u8; 128],
    /// True specific force and angular velocity in the sensor's axes.
    pub accel_mps2: [f64; 3],
    pub gyro_rps: [f64; 3],
    /// Battery-side volts on each ADC input.
    pub adc_volts: [f64; 8],
    pub volts_per_count: f64,
    /// Sonar: `Some(Some(d))` echo at d m, `Some(None)` no echo, `None` no
    /// sonar thread.
    pub sonar: Option<Option<f64>>,
    pub button: Option<bool>,
    pub buzzer: bool,
    /// `None`: no servo-power line configured.
    pub servo_power: Option<bool>,
    pub luminance: Option<f64>,
    /// Addresses that NACK every transaction.
    pub nack: BTreeSet<u8>,
    /// While this file exists, every PCA9685 transaction NACKs (process
    /// tests switch a failing servo bus on and off from outside).
    pub nack_pca_while: Option<std::path::PathBuf>,
    /// The next write to an address is cut short: only its first `n` bytes
    /// (register pointer included) are acknowledged and applied, then the
    /// chip NACKs. One-shot per entry.
    pub partial_nack: BTreeMap<u8, usize>,
    /// The PCA9685s' true oscillator (the drivers only know the calibrated
    /// value).
    pub oscillator_hz: f64,
    /// IMU noise amplitude (LSB, uniform) on every word; 0 = exact values.
    pub imu_noise_lsb: i32,
    noise_seed: u64,
    /// The IMU keeps returning its last data (a frozen chip or bus buffer).
    pub imu_frozen: bool,
    last_imu_data: Option<[u8; 128]>,
    /// Every bus call blocks while set (a hung I2C transaction).
    pub hang: bool,
    /// The next IMU transaction panics inside the driver call.
    pub panic_on_imu: bool,
    pub transactions: u64,
    /// Every pulse change put on a leg channel: (time, Freenove channel, us).
    pub pulse_log: Vec<(Instant, u8, Option<f64>)>,
    last_pulse: [Option<f64>; 32],
    /// The PCA9685 registers' home when the board is shared between
    /// processes (`on_board_file`).
    board_file: Option<File>,
}
impl SimWorld {
    pub fn new() -> Self {
        let m = map();
        let mut pca = BTreeMap::new();
        for b in &m.pca9685.boards {
            let mut regs = [0u8; 256];
            regs[pca9685::MODE1 as usize] = 0x11; // power-on: SLEEP | ALLCALL
            regs[pca9685::MODE2 as usize] = 0x04;
            regs[pca9685::PRE_SCALE as usize] = 0x1E;
            for ch in 0..16 {
                regs[pca9685::LED0_ON_L as usize + 4 * ch + 3] = pca9685::FULL;
            }
            pca.insert(b.address, regs);
        }
        let mut imu_regs = [0u8; 128];
        imu_regs[mpu6050::PWR_MGMT_1 as usize] = 0x40;
        imu_regs[mpu6050::WHO_AM_I as usize] = 0x68;
        let mut adc_volts = [0.; 8];
        adc_volts[usize::from(m.adc.load_channel)] = 8.2;
        adc_volts[usize::from(m.adc.pi_channel)] = 8.2;
        Self {
            pca,
            imu_regs,
            accel_mps2: [0., 0., mpu6050::G],
            gyro_rps: [0.; 3],
            adc_volts,
            volts_per_count: m.adc.volts_per_count,
            sonar: Some(None),
            button: None,
            buzzer: false,
            servo_power: None,
            luminance: None,
            nack: BTreeSet::new(),
            nack_pca_while: None,
            partial_nack: BTreeMap::new(),
            oscillator_hz: 25e6,
            imu_noise_lsb: 2,
            noise_seed: 0x2545_f491_4f6c_dd1d,
            imu_frozen: false,
            last_imu_data: None,
            hang: false,
            panic_on_imu: false,
            transactions: 0,
            pulse_log: Vec::new(),
            last_pulse: [None; 32],
            board_file: None,
        }
    }
    /// A board whose PCA9685 registers live in `path` (256 bytes per chip,
    /// in address order), created at power-on state if missing. Every
    /// process that opens the same file drives the same simulated servos.
    pub fn on_board_file(path: &Path) -> Result<Self, String> {
        let mut w = Self::new();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let fresh = file.metadata().map(|m| m.len()).unwrap_or(0) < w.board_len();
        w.board_file = Some(file);
        if fresh {
            w.store_board();
        } else {
            w.load_board();
        }
        Ok(w)
    }
    /// The servo outputs of a shared board file as they are now.
    pub fn read_board_file(path: &Path) -> Result<Self, String> {
        let mut w = Self::new();
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        w.board_file = Some(file);
        w.load_board();
        w.board_file = None;
        w.log_pulses();
        Ok(w)
    }
    fn board_len(&self) -> u64 {
        256 * self.pca.len() as u64
    }
    fn load_board(&mut self) {
        let Some(f) = &self.board_file else {
            return;
        };
        let mut buf = vec![0u8; 256 * self.pca.len()];
        if f.read_exact_at(&mut buf, 0).is_ok() {
            for (regs, chunk) in self.pca.values_mut().zip(buf.chunks_exact(256)) {
                regs.copy_from_slice(chunk);
            }
        }
    }
    fn store_board(&mut self) {
        let Some(f) = &self.board_file else {
            return;
        };
        let buf: Vec<u8> = self.pca.values().flatten().copied().collect();
        let _ = f.write_all_at(&buf, 0);
    }
    /// The state a stock Freenove server leaves behind: the chip awake at
    /// 50 Hz with auto-increment, and this servo still driven.
    pub fn drive_as_stock_server(&mut self, freenove: u8, pulse_us: f64) {
        let Some((address, ch)) = map().board_channel(freenove) else {
            return;
        };
        let osc = self.oscillator_hz;
        let Some(regs) = self.pca.get_mut(&address) else {
            return;
        };
        regs[pca9685::MODE1 as usize] = pca9685::MODE1_AI;
        regs[pca9685::PRE_SCALE as usize] = pca9685::prescale(osc, 50.);
        let period = pca9685::period_s(osc, regs[pca9685::PRE_SCALE as usize]);
        let off = (pulse_us * 1e-6 / period * 4096.).round() as u16;
        let base = pca9685::LED0_ON_L as usize + 4 * usize::from(ch);
        regs[base..base + 4].copy_from_slice(&[0, 0, (off & 0xFF) as u8, (off >> 8) as u8]);
        self.log_pulses();
    }
    fn noise(&mut self) -> i32 {
        if self.imu_noise_lsb <= 0 {
            return 0;
        }
        let mut x = self.noise_seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.noise_seed = x;
        let span = 2 * self.imu_noise_lsb as u64 + 1;
        (x % span) as i32 - self.imu_noise_lsb
    }
    /// Pulse width (us) on a Freenove channel, `None` when no pulses leave
    /// the chip (channel full off, or the oscillator asleep).
    pub fn pulse_us(&self, freenove: u8) -> Option<f64> {
        let (address, ch) = map().board_channel(freenove)?;
        let regs = self.pca.get(&address)?;
        if regs[pca9685::MODE1 as usize] & pca9685::MODE1_SLEEP != 0 {
            return None;
        }
        let base = pca9685::LED0_ON_L as usize + 4 * usize::from(ch);
        let [on_l, on_h, off_l, off_h] =
            [regs[base], regs[base + 1], regs[base + 2], regs[base + 3]];
        if off_h & pca9685::FULL != 0 {
            return None;
        }
        let period = pca9685::period_s(self.oscillator_hz, regs[pca9685::PRE_SCALE as usize]);
        if on_h & pca9685::FULL != 0 {
            return Some(period * 1e6);
        }
        let on = u16::from(on_h & 0x0F) << 8 | u16::from(on_l);
        let off = u16::from(off_h & 0x0F) << 8 | u16::from(off_l);
        let width = (i32::from(off) - i32::from(on)).rem_euclid(4096);
        Some(f64::from(width) / 4096. * period * 1e6)
    }
    /// PWM frequency programmed into a board.
    pub fn pwm_hz(&self, address: u8) -> Option<f64> {
        let regs = self.pca.get(&address)?;
        Some(1. / pca9685::period_s(self.oscillator_hz, regs[pca9685::PRE_SCALE as usize]))
    }
    fn log_pulses(&mut self) {
        let now = Instant::now();
        for ch in 0..32u8 {
            let p = self.pulse_us(ch);
            if p != self.last_pulse[usize::from(ch)] {
                self.last_pulse[usize::from(ch)] = p;
                self.pulse_log.push((now, ch, p));
            }
        }
    }
    fn pca_write(&mut self, address: u8, bytes: &[u8]) {
        let Some(regs) = self.pca.get_mut(&address) else {
            return;
        };
        let Some((&reg, data)) = bytes.split_first() else {
            return;
        };
        let ai = regs[pca9685::MODE1 as usize] & pca9685::MODE1_AI != 0;
        for (k, &value) in data.iter().enumerate() {
            let r = if ai { reg.wrapping_add(k as u8) } else { reg };
            match r {
                pca9685::PRE_SCALE => {
                    // Writable only while the oscillator sleeps.
                    if regs[pca9685::MODE1 as usize] & pca9685::MODE1_SLEEP != 0 {
                        regs[r as usize] = value;
                    }
                }
                0xFA..=0xFD => {
                    // ALL_LED_* loads the same byte into every channel.
                    for ch in 0..16 {
                        regs[pca9685::LED0_ON_L as usize + 4 * ch + usize::from(r - 0xFA)] = value;
                    }
                }
                _ => regs[r as usize] = value,
            }
        }
    }
    fn imu_write(&mut self, bytes: &[u8]) {
        let Some((&reg, data)) = bytes.split_first() else {
            return;
        };
        for (k, &value) in data.iter().enumerate() {
            let r = usize::from(reg) + k;
            if r == mpu6050::PWR_MGMT_1 as usize && value & 0x80 != 0 {
                let who = self.imu_regs[mpu6050::WHO_AM_I as usize];
                self.imu_regs = [0; 128];
                self.imu_regs[mpu6050::PWR_MGMT_1 as usize] = 0x40;
                self.imu_regs[mpu6050::WHO_AM_I as usize] = who;
            } else if r < 128 && r != mpu6050::WHO_AM_I as usize {
                self.imu_regs[r] = value;
            }
        }
    }
    fn imu_read(&mut self, reg: u8, buffer: &mut [u8]) {
        let out = |data: &[u8; 128], buffer: &mut [u8]| {
            for (k, b) in buffer.iter_mut().enumerate() {
                *b = data.get(usize::from(reg) + k).copied().unwrap_or(0);
            }
        };
        if self.imu_frozen
            && let Some(data) = self.last_imu_data
        {
            out(&data, buffer);
            return;
        }
        let mut data = self.imu_regs;
        let samples = mpu6050::ACCEL_XOUT_H as usize..mpu6050::ACCEL_XOUT_H as usize + 14;
        let asleep = self.imu_regs[mpu6050::PWR_MGMT_1 as usize] & 0x40 != 0;
        if asleep {
            // Asleep: no new samples; the data registers hold the last one.
            if let Some(last) = self.last_imu_data {
                data[samples.clone()].copy_from_slice(&last[samples]);
            }
            out(&data, buffer);
            return;
        }
        let afs = (self.imu_regs[mpu6050::ACCEL_CONFIG as usize] >> 3) & 3;
        let fs = (self.imu_regs[mpu6050::GYRO_CONFIG as usize] >> 3) & 3;
        let lsb_g = 16384. / f64::from(1u16 << afs);
        let lsb_dps = [131., 65.5, 32.8, 16.4][usize::from(fs)];
        let values: Vec<f64> = self
            .accel_mps2
            .iter()
            .map(|a| a / mpu6050::G * lsb_g)
            .chain([(30. - 36.53) * 340.])
            .chain(self.gyro_rps.iter().map(|w| w.to_degrees() * lsb_dps))
            .collect();
        for (i, v) in values.into_iter().enumerate() {
            let w = (v.round() + f64::from(self.noise())).clamp(-32768., 32767.) as i16;
            let at = mpu6050::ACCEL_XOUT_H as usize + 2 * i;
            data[at..at + 2].copy_from_slice(&w.to_be_bytes());
        }
        out(&data, buffer);
        self.last_imu_data = Some(data);
    }
}
impl Default for SimWorld {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub struct SimError(ErrorKind);
impl i2c::Error for SimError {
    fn kind(&self) -> ErrorKind {
        self.0
    }
}

/// The simulated I2C bus 1.
pub struct SimBus(pub Arc<Mutex<SimWorld>>);
impl i2c::ErrorType for SimBus {
    type Error = SimError;
}
impl I2c for SimBus {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        let m = map();
        // A hung transaction blocks the caller (never while holding the
        // world, so tests can release it).
        let mut w = loop {
            let w = self.0.lock().unwrap();
            if !w.hang {
                break w;
            }
            drop(w);
            std::thread::sleep(Duration::from_millis(1));
        };
        w.transactions += 1;
        if w.panic_on_imu && address == m.imu.address {
            w.panic_on_imu = false;
            drop(w);
            panic!("simulated panic inside an MPU-6050 bus call");
        }
        let pca = w.pca.contains_key(&address);
        if pca {
            // Another process may have written the shared board.
            w.load_board();
        }
        let known = pca || address == m.imu.address || address == m.adc.address;
        let switched_off = pca && w.nack_pca_while.as_ref().is_some_and(|p| p.exists());
        if !known || switched_off || w.nack.contains(&address) {
            return Err(SimError(ErrorKind::NoAcknowledge(
                NoAcknowledgeSource::Address,
            )));
        }
        let mut pointer: Option<u8> = None;
        for op in operations.iter_mut() {
            match op {
                Operation::Write(bytes) => {
                    pointer = bytes.first().copied();
                    let cut = w.partial_nack.remove(&address);
                    let applied = &bytes[..cut.unwrap_or(bytes.len()).min(bytes.len())];
                    if pca {
                        w.pca_write(address, applied);
                        w.store_board();
                        w.log_pulses();
                    } else if address == m.imu.address {
                        w.imu_write(applied);
                    }
                    if let Some(n) = cut {
                        return Err(SimError(ErrorKind::NoAcknowledge(if n == 0 {
                            NoAcknowledgeSource::Address
                        } else {
                            NoAcknowledgeSource::Data
                        })));
                    }
                }
                Operation::Read(buffer) => {
                    if address == m.imu.address {
                        w.imu_read(pointer.unwrap_or(0), buffer);
                    } else if address == m.adc.address {
                        let ch = ads7830::channel(pointer.unwrap_or(0x84));
                        let count = (w.adc_volts[usize::from(ch)] / w.volts_per_count)
                            .round()
                            .clamp(0., 255.) as u8;
                        buffer.fill(count);
                    } else if let Some(regs) = w.pca.get(&address) {
                        // Registers as loaded at the start of the transaction.
                        let reg = pointer.unwrap_or(0);
                        for (k, b) in buffer.iter_mut().enumerate() {
                            *b = regs[usize::from(reg.wrapping_add(k as u8))];
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The simulated GPIO side.
pub struct SimGpio(pub Arc<Mutex<SimWorld>>);
impl BoardGpio for SimGpio {
    fn sonar(&mut self) -> Option<SonarSample> {
        let w = self.0.lock().unwrap();
        w.sonar.map(|distance_m| SonarSample {
            at: Instant::now(),
            distance_m,
        })
    }
    fn set_buzzer(&mut self, on: bool) -> Result<(), String> {
        self.0.lock().unwrap().buzzer = on;
        Ok(())
    }
    fn set_servo_power(&mut self, on: bool) -> Result<bool, String> {
        let mut w = self.0.lock().unwrap();
        Ok(match &mut w.servo_power {
            Some(state) => {
                *state = on;
                true
            }
            None => false,
        })
    }
    fn estop_button(&mut self) -> Option<bool> {
        self.0.lock().unwrap().button
    }
    fn luminance(&mut self) -> Option<LumaSample> {
        let w = self.0.lock().unwrap();
        w.luminance.map(|luminance| LumaSample {
            at: Instant::now(),
            luminance,
        })
    }
}

pub type MockRobot = BoardHal<SimBus, SimGpio>;

/// A simulated robot and the handle tests use to inspect and inject.
pub fn mock_robot() -> (MockRobot, Arc<Mutex<SimWorld>>) {
    mock_robot_with(SimWorld::new(), BoardConfig::from_map(map()))
}
/// A simulated robot starting from a prepared world (a stock server's
/// leftovers, an odd oscillator) with the drivers configured by `cfg`.
pub fn mock_robot_with(world: SimWorld, cfg: BoardConfig) -> (MockRobot, Arc<Mutex<SimWorld>>) {
    let world = Arc::new(Mutex::new(world));
    let hal = BoardHal::new(SimBus(world.clone()), SimGpio(world.clone()), cfg).with_delay(|_| {});
    (hal, world)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::{RobotHal, ServoOut};
    #[test]
    fn the_drivers_bring_the_simulated_board_up_relaxed_at_50_hz() {
        // A stock server left channels 16 and 5 driving before we started.
        let mut start = SimWorld::new();
        start.drive_as_stock_server(16, 1500.);
        start.drive_as_stock_server(5, 2100.);
        let (mut hal, world) = mock_robot_with(start, BoardConfig::from_map(map()));
        assert!((world.lock().unwrap().pulse_us(16).unwrap() - 1500.).abs() < 5.);
        assert!(world.lock().unwrap().pulse_us(5).is_some());
        hal.init().unwrap();
        let w = world.lock().unwrap();
        for ch in 0..32 {
            assert_eq!(w.pulse_us(ch), None, "channel {ch} relaxed after init");
        }
        assert!((w.pwm_hz(0x40).unwrap() - 50.03).abs() < 0.01);
        assert!((w.pwm_hz(0x41).unwrap() - 50.03).abs() < 0.01);
        drop(w);
        hal.write_servos(&[
            (16, ServoOut::PulseUs(1500.)),
            (31, ServoOut::PulseUs(2000.)),
        ])
        .unwrap();
        let w = world.lock().unwrap();
        assert!((w.pulse_us(16).unwrap() - 1500.).abs() < 5.);
        assert!((w.pulse_us(31).unwrap() - 2000.).abs() < 5.);
        assert_eq!(w.pulse_us(15), None);
        drop(w);
        hal.relax_all().unwrap();
        assert_eq!(world.lock().unwrap().pulse_us(16), None);
    }
    #[test]
    fn imu_and_battery_read_through_the_datasheet_drivers() {
        let (mut hal, world) = mock_robot();
        hal.init().unwrap();
        world.lock().unwrap().gyro_rps = [0.5, -0.25, 1.0];
        let s = hal.read_imu().unwrap();
        assert!((s.accel_mps2[2] - mpu6050::G).abs() < 0.01);
        assert!((s.gyro_rps[0] - 0.5).abs() < 1e-3);
        assert!((s.gyro_rps[1] + 0.25).abs() < 1e-3);
        let b = hal.read_battery().unwrap();
        assert!((b.load_v - 8.2).abs() < 0.06, "{b:?}");
        world.lock().unwrap().nack.insert(0x68);
        assert!(hal.read_imu().is_err());
    }
    #[test]
    fn a_write_cut_short_by_a_nack_applies_only_its_acknowledged_bytes() {
        let (mut hal, world) = mock_robot();
        hal.init().unwrap();
        hal.write_servos(&[(16, ServoOut::PulseUs(1500.))]).unwrap();
        let before = world.lock().unwrap().pulse_us(16).unwrap();
        // Pointer, ON_L, ON_H and OFF_L land; OFF_H does not.
        world.lock().unwrap().partial_nack.insert(0x40, 4);
        assert!(hal.write_servos(&[(16, ServoOut::PulseUs(2400.))]).is_err());
        let after = world.lock().unwrap().pulse_us(16).unwrap();
        assert!(
            (after - before).abs() > 50.,
            "a half-written channel: {after}"
        );
        // One-shot: the next write goes through.
        hal.write_servos(&[(16, ServoOut::PulseUs(2400.))]).unwrap();
        assert!((world.lock().unwrap().pulse_us(16).unwrap() - 2400.).abs() < 5.);
        // A relax cut short is reported, and the retry confirms the chip.
        world.lock().unwrap().partial_nack.insert(0x40, 1);
        assert!(hal.relax_chip(0x40).is_err());
        hal.relax_chip(0x40).unwrap();
        assert_eq!(world.lock().unwrap().pulse_us(16), None);
    }
    #[test]
    fn the_imu_is_noisy_unless_frozen_and_reports_sleep() {
        let (mut hal, world) = mock_robot();
        hal.init().unwrap();
        let samples: Vec<_> = (0..20).map(|_| hal.read_imu().unwrap().raw).collect();
        assert!(samples.windows(2).all(|w| w[0] != w[1]), "live noise");
        assert!(hal.imu_awake().unwrap());
        world.lock().unwrap().imu_frozen = true;
        let a = hal.read_imu().unwrap().raw;
        assert_eq!(hal.read_imu().unwrap().raw, a);
        world.lock().unwrap().imu_frozen = false;
        world.lock().unwrap().imu_regs[mpu6050::PWR_MGMT_1 as usize] = 0x40;
        assert!(!hal.imu_awake().unwrap());
    }
    #[test]
    fn the_drivers_use_the_calibrated_oscillator() {
        // A chip whose oscillator runs 6 % fast: with the nominal 25 MHz the
        // pulses come out 6 % long; with the measured value they are right.
        let mut fast = SimWorld::new();
        fast.oscillator_hz = 26.5e6;
        let (mut nominal, w1) = mock_robot_with(fast, BoardConfig::from_map(map()));
        nominal.init().unwrap();
        nominal
            .write_servos(&[(16, ServoOut::PulseUs(1500.))])
            .unwrap();
        let long = w1.lock().unwrap().pulse_us(16).unwrap();
        assert!(!(1450.0..=1550.).contains(&long), "{long}");
        let mut fast = SimWorld::new();
        fast.oscillator_hz = 26.5e6;
        let cfg = BoardConfig {
            oscillator_hz: 26.5e6,
            ..BoardConfig::from_map(map())
        };
        let (mut measured, w2) = mock_robot_with(fast, cfg);
        measured.init().unwrap();
        measured
            .write_servos(&[(16, ServoOut::PulseUs(1500.))])
            .unwrap();
        assert!((w2.lock().unwrap().pulse_us(16).unwrap() - 1500.).abs() < 8.);
        assert!((w2.lock().unwrap().pwm_hz(0x40).unwrap() - 50.).abs() < 0.3);
    }
    #[test]
    fn dropping_the_board_relaxes_it() {
        let (mut hal, world) = mock_robot();
        hal.init().unwrap();
        hal.write_servos(&[(16, ServoOut::PulseUs(1500.)), (3, ServoOut::PulseUs(900.))])
            .unwrap();
        drop(hal);
        let w = world.lock().unwrap();
        assert_eq!((w.pulse_us(16), w.pulse_us(3)), (None, None));
    }
    #[test]
    fn two_robots_on_one_board_file_drive_the_same_servos() {
        let path = std::env::temp_dir().join(format!("freenove-board-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let cfg = BoardConfig::from_map(map());
        let (mut a, _) = mock_robot_with(SimWorld::on_board_file(&path).unwrap(), cfg.clone());
        a.init().unwrap();
        a.write_servos(&[(16, ServoOut::PulseUs(1500.))]).unwrap();
        let seen = SimWorld::read_board_file(&path).unwrap();
        assert!((seen.pulse_us(16).unwrap() - 1500.).abs() < 8.);
        // A second process (the guard) relaxes what the first left driven.
        let (mut b, _) = mock_robot_with(SimWorld::on_board_file(&path).unwrap(), cfg);
        b.relax_all().unwrap();
        assert_eq!(SimWorld::read_board_file(&path).unwrap().pulse_us(16), None);
        std::mem::forget(a); // no relax-on-drop: the first process "died"
        std::fs::remove_file(&path).unwrap();
    }
}
