// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Okika Pi.Ka HAT control from a Raspberry Pi 4 (BCM2711), Linux only.
//!
//! GPIO goes straight to the GPIO block through `/dev/gpiomem` (no kernel
//! line ownership, nanosecond reads for sampling). SPI uses spidev with
//! `SPI_NO_CS`: the chip select (GPIO8, jumpered to every FPAA's CS2_B) is
//! driven as a GPIO and held low across the whole stream, as in Okika's
//! `pikapy` flow. Pins keep their state when the process exits, so a
//! configured board stays out of reset and clocked.
//!
//! Board facts (Okika Pi.Ka Python Quick Start, checked on crowpi2 on 5 Dec
//! 2026): RESET_B active low (this board has no pull-up on it, so the Pi must
//! drive it high); ACLK_SEL[1:0] 00 = on-board 16 MHz oscillator (enabled by
//! LCL_ACLK_EN), 11 = Pi GPCLK0 on GPIO4; ERR_B rises once ACLK reaches the
//! chips; ACTIVATE rises once a configuration is loaded and activated.

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod pins {
    pub const RESET_B: u8 = 26;
    pub const CFGFLG_B: u8 = 23;
    pub const ACTIVATE: u8 = 24;
    pub const ERR_B: u8 = 25;
    pub const ACLK_REF: u8 = 4;
    pub const LCL_ACLK_EN: u8 = 14;
    pub const ACLK_SEL0: u8 = 5;
    pub const ACLK_SEL1: u8 = 6;
    pub const CE0: u8 = 8;
    /// (IO5P, IO5N) per FPAA 0..3.
    pub const IO5: [(u8, u8); 4] = [(16, 17), (18, 19), (20, 21), (12, 13)];
}

#[derive(Debug, Error)]
pub enum PikaError {
    #[error("{what}: {source}")]
    Io {
        what: &'static str,
        source: std::io::Error,
    },
    #[error(
        "the Pi.Ka is in use by another process (pika serve?); use its JSON API on 127.0.0.1:7979"
    )]
    Busy,
    #[error("ERR_B stayed low after the dummy byte: ACLK is not reaching the FPAAs")]
    NoClock,
    #[error("configuration rejected: {0:?}")]
    Rejected(Status),
}

fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> PikaError {
    move |source| PikaError::Io { what, source }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    None,
    Up,
    Down,
}

/// BCM2711 GPIO block mapped from /dev/gpiomem.
pub struct Gpio {
    base: *mut u32,
    _file: std::fs::File,
}

// The mapping is a fixed MMIO window; every access is a volatile word.
unsafe impl Send for Gpio {}

const GPFSEL0: usize = 0;
const GPSET0: usize = 7;
const GPCLR0: usize = 10;
const GPLEV0: usize = 13;
const GPIO_PUP_PDN_CNTRL0: usize = 57;
const MAP_LEN: usize = 4096;

impl Gpio {
    pub fn open() -> Result<Self, PikaError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/gpiomem")
            .map_err(io("open /dev/gpiomem"))?;
        // SAFETY: mapping the GPIO register page that /dev/gpiomem exposes.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                MAP_LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(PikaError::Io {
                what: "mmap /dev/gpiomem",
                source: std::io::Error::last_os_error(),
            });
        }
        Ok(Self {
            base: ptr as *mut u32,
            _file: file,
        })
    }

    fn read_reg(&self, word: usize) -> u32 {
        // SAFETY: word < MAP_LEN / 4 for every register used here.
        unsafe { std::ptr::read_volatile(self.base.add(word)) }
    }

    fn write_reg(&self, word: usize, value: u32) {
        // SAFETY: as above.
        unsafe { std::ptr::write_volatile(self.base.add(word), value) }
    }

    fn set_function(&self, pin: u8, bits: u32) {
        let reg = GPFSEL0 + usize::from(pin / 10);
        let shift = u32::from(pin % 10) * 3;
        let value = (self.read_reg(reg) & !(0b111 << shift)) | (bits << shift);
        self.write_reg(reg, value);
    }

    pub fn set_input(&self, pin: u8) {
        self.set_function(pin, 0b000);
    }

    /// Make `pin` an output already at `level` (the level is latched first,
    /// so the pin never glitches the other way).
    pub fn set_output(&self, pin: u8, level: bool) {
        self.write(pin, level);
        self.set_function(pin, 0b001);
    }

    pub fn set_pull(&self, pin: u8, pull: Pull) {
        let reg = GPIO_PUP_PDN_CNTRL0 + usize::from(pin / 16);
        let shift = u32::from(pin % 16) * 2;
        let bits = match pull {
            Pull::None => 0b00,
            Pull::Up => 0b01,
            Pull::Down => 0b10,
        };
        let value = (self.read_reg(reg) & !(0b11 << shift)) | (bits << shift);
        self.write_reg(reg, value);
    }

    pub fn write(&self, pin: u8, level: bool) {
        self.write_reg(if level { GPSET0 } else { GPCLR0 }, 1 << pin);
    }

    pub fn read(&self, pin: u8) -> bool {
        self.levels() & (1 << pin) != 0
    }

    /// GPLEV0: levels of GPIO 0..31.
    pub fn levels(&self) -> u32 {
        self.read_reg(GPLEV0)
    }

    /// Read GPLEV0 `n` times back to back; returns the words and elapsed time.
    pub fn sample(&self, n: usize) -> (Vec<u32>, Duration) {
        let mut out = vec![0u32; n];
        let start = Instant::now();
        for slot in out.iter_mut() {
            *slot = self.read_reg(GPLEV0);
        }
        (out, start.elapsed())
    }

    /// `n` words taken `interval` apart, for signals too slow for
    /// back-to-back sampling. A wait longer than [`SPACED_SPIN`] plus 0.1 ms
    /// sleeps until [`SPACED_SPIN`] before the read is due and spins only
    /// for the rest, so a burst of seconds (a signal of a few Hz) does not
    /// hold a core busy and warm the SoC (on 7 Dec a run of spinning bursts
    /// warmed crowpi2 by 4 C). Shorter intervals spin as before.
    pub fn sample_spaced(&self, n: usize, interval: Duration) -> (Vec<u32>, Duration) {
        self.sample_spaced_with(n, interval, true)
    }

    /// [`Self::sample_spaced`] with every wait spun (the sampler before
    /// 7 Dec 2026): the same read times, kept to check the sleeping sampler
    /// against. It holds a core for the whole burst.
    pub fn sample_spaced_busy(&self, n: usize, interval: Duration) -> (Vec<u32>, Duration) {
        self.sample_spaced_with(n, interval, false)
    }

    fn sample_spaced_with(
        &self,
        n: usize,
        interval: Duration,
        sleep: bool,
    ) -> (Vec<u32>, Duration) {
        let mut out = vec![0u32; n];
        let start = Instant::now();
        for (i, slot) in out.iter_mut().enumerate() {
            let due = start + interval * i as u32;
            if sleep
                && let Some(wait) = due.checked_duration_since(Instant::now())
                && wait > SPACED_SPIN + Duration::from_micros(100)
            {
                std::thread::sleep(wait - SPACED_SPIN);
            }
            while Instant::now() < due {
                std::hint::spin_loop();
            }
            *slot = self.read_reg(GPLEV0);
        }
        (out, start.elapsed())
    }

    /// `chunks` separately timed bursts of `chunk_len` reads (seconds each).
    pub fn sample_chunks(&self, chunks: usize, chunk_len: usize) -> Vec<(Vec<u32>, f64)> {
        (0..chunks)
            .map(|_| {
                let (words, elapsed) = self.sample(chunk_len);
                (words, elapsed.as_secs_f64())
            })
            .collect()
    }
}

impl Drop for Gpio {
    fn drop(&mut self) {
        // SAFETY: unmapping the mapping created in `open`.
        unsafe {
            libc::munmap(self.base as *mut libc::c_void, MAP_LEN);
        }
    }
}

/// spidev in mode 0, MSB first, 8-bit words, with the kernel chip select off.
pub struct Spi {
    file: std::fs::File,
    max_chunk: usize,
}

// _IOW('k', nr, size) on Linux asm-generic (arm64, x86_64).
const fn iow(nr: u64, size: u64) -> u64 {
    (1 << 30) | (size << 16) | ((b'k' as u64) << 8) | nr
}
const SPI_IOC_WR_MODE: u64 = iow(1, 1);
const SPI_IOC_WR_BITS_PER_WORD: u64 = iow(3, 1);
const SPI_IOC_WR_MAX_SPEED_HZ: u64 = iow(4, 4);
const SPI_MODE_0: u8 = 0x00;
const SPI_NO_CS: u8 = 0x40;

impl Spi {
    pub fn open(path: &str, hz: u32) -> Result<Self, PikaError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(io("open spidev"))?;
        let fd = file.as_raw_fd();
        let mode: u8 = SPI_MODE_0 | SPI_NO_CS;
        let bits: u8 = 8;
        // SAFETY: spidev ioctls with pointers to correctly sized locals.
        unsafe {
            if libc::ioctl(fd, SPI_IOC_WR_MODE as _, &mode) < 0 {
                return Err(PikaError::Io {
                    what: "SPI_IOC_WR_MODE",
                    source: std::io::Error::last_os_error(),
                });
            }
            if libc::ioctl(fd, SPI_IOC_WR_BITS_PER_WORD as _, &bits) < 0 {
                return Err(PikaError::Io {
                    what: "SPI_IOC_WR_BITS_PER_WORD",
                    source: std::io::Error::last_os_error(),
                });
            }
            if libc::ioctl(fd, SPI_IOC_WR_MAX_SPEED_HZ as _, &hz) < 0 {
                return Err(PikaError::Io {
                    what: "SPI_IOC_WR_MAX_SPEED_HZ",
                    source: std::io::Error::last_os_error(),
                });
            }
        }
        let max_chunk = std::fs::read_to_string("/sys/module/spidev/parameters/bufsiz")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(4096);
        Ok(Self { file, max_chunk })
    }

    /// Clock `data` out. Chip select is the caller's (GPIO) business, so
    /// splitting into spidev-sized writes does not break a stream.
    pub fn write_all(&self, data: &[u8]) -> Result<(), PikaError> {
        for chunk in data.chunks(self.max_chunk) {
            // SAFETY: writing an initialised buffer to the spidev fd.
            let n = unsafe {
                libc::write(
                    self.file.as_raw_fd(),
                    chunk.as_ptr() as *const _,
                    chunk.len(),
                )
            };
            if n < 0 || n as usize != chunk.len() {
                return Err(PikaError::Io {
                    what: "spidev write",
                    source: std::io::Error::last_os_error(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClockSource {
    Local16MHz,
    StackedJ11,
    ExternalTp1,
    PiGpclk0,
}

impl ClockSource {
    fn sel(self) -> (bool, bool) {
        match self {
            Self::Local16MHz => (false, false),
            Self::StackedJ11 => (true, false),
            Self::ExternalTp1 => (false, true),
            Self::PiGpclk0 => (true, true),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub cfgflg_b: bool,
    pub activate: bool,
    pub err_b: bool,
    pub reset_b: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramReport {
    pub bytes: usize,
    pub spi_hz: u32,
    pub before: Status,
    pub after_reset: Status,
    pub after_dummy: Status,
    pub after_config: Status,
    pub transfer_us: u128,
}

pub struct PikaBoard {
    pub gpio: Gpio,
    spi: Spi,
    spi_hz: u32,
    /// Held for the board's lifetime: one process drives the Pi.Ka at a time.
    _lock: std::fs::File,
}

/// Advisory lock shared by every process that opens the board.
/// How long before a spaced read is due [`Gpio::sample_spaced`] stops
/// sleeping and spins (covers the scheduler's wake-up latency).
pub const SPACED_SPIN: Duration = Duration::from_micros(200);

pub const LOCK_PATH: &str = "/run/lock/aarnn-an231-pika.lock";

fn lock_board() -> Result<std::fs::File, PikaError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(LOCK_PATH)
        .map_err(io("open the board lock"))?;
    // SAFETY: flock on an owned, open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(PikaError::Busy);
    }
    Ok(file)
}

impl PikaBoard {
    pub fn open(spi_hz: u32) -> Result<Self, PikaError> {
        let lock = lock_board()?;
        let gpio = Gpio::open()?;
        let spi = Spi::open("/dev/spidev0.0", spi_hz)?;
        for pin in [pins::CFGFLG_B, pins::ACTIVATE, pins::ERR_B] {
            gpio.set_input(pin);
            gpio.set_pull(pin, Pull::None);
        }
        for (p, n) in pins::IO5 {
            gpio.set_input(p);
            gpio.set_input(n);
        }
        Ok(Self {
            gpio,
            spi,
            spi_hz,
            _lock: lock,
        })
    }

    pub fn status(&self) -> Status {
        let l = self.gpio.levels();
        let bit = |p: u8| l & (1 << p) != 0;
        Status {
            cfgflg_b: bit(pins::CFGFLG_B),
            activate: bit(pins::ACTIVATE),
            err_b: bit(pins::ERR_B),
            reset_b: bit(pins::RESET_B),
        }
    }

    /// Select and enable the ACLK source.
    pub fn select_clock(&self, source: ClockSource) {
        let (s0, s1) = source.sel();
        self.gpio
            .set_output(pins::LCL_ACLK_EN, source == ClockSource::Local16MHz);
        self.gpio.set_output(pins::ACLK_SEL0, s0);
        self.gpio.set_output(pins::ACLK_SEL1, s1);
    }

    /// Hold every FPAA in reset (configuration is lost).
    pub fn hold_reset(&self) {
        self.gpio.set_output(pins::RESET_B, false);
    }

    /// Primary configuration: reset, check the clock, send the stream with
    /// CE0 held low, then check ACTIVATE and ERR_B.
    pub fn program_primary(
        &self,
        stream: &[u8],
        clock: ClockSource,
    ) -> Result<ProgramReport, PikaError> {
        let before = self.status();
        self.gpio.set_output(pins::CE0, true);
        self.select_clock(clock);
        self.gpio.set_output(pins::RESET_B, false);
        sleep(Duration::from_millis(20));
        self.gpio.write(pins::RESET_B, true);
        sleep(Duration::from_millis(100));
        let after_reset = self.status();
        self.gpio.write(pins::CE0, false);
        let result = (|| {
            self.spi.write_all(&[0])?;
            let after_dummy = self.status();
            if !after_dummy.err_b {
                return Err(PikaError::NoClock);
            }
            let start = Instant::now();
            self.spi.write_all(stream)?;
            let transfer_us = start.elapsed().as_micros();
            sleep(Duration::from_millis(10));
            Ok((after_dummy, transfer_us))
        })();
        self.gpio.write(pins::CE0, true);
        let (after_dummy, transfer_us) = result?;
        // ACTIVATE rises once the chips have auto-nulled (about 55 ms at
        // 16 MHz): poll for it rather than reading once, so a slow chip is
        // not reported as a rejected configuration. ERR_B low is final.
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut after_config = self.status();
        while after_config.err_b && !after_config.activate && Instant::now() < deadline {
            sleep(Duration::from_millis(5));
            after_config = self.status();
        }
        let report = ProgramReport {
            bytes: stream.len(),
            spi_hz: self.spi_hz,
            before,
            after_reset,
            after_dummy,
            after_config,
            transfer_us,
        };
        if !(after_config.activate && after_config.err_b) {
            return Err(PikaError::Rejected(after_config));
        }
        Ok(report)
    }

    /// Send a stream to already-configured chips without resetting them
    /// (dynamic reconfiguration). CE0 is held low for the whole stream.
    pub fn write_stream(&self, stream: &[u8]) -> Result<Status, PikaError> {
        self.write_stream_settle(stream, Duration::from_millis(1))
    }

    /// As `write_stream`, reading the status pins `settle` after the frame
    /// ends. Short settles are spun rather than slept (a sleep costs at least
    /// tens of microseconds of scheduler latency); the chips flag a bad frame
    /// on ERR_B as the offending byte arrives, and a capacitor change shows
    /// at the output within about 5 us of the frame end.
    pub fn write_stream_settle(
        &self,
        stream: &[u8],
        settle: Duration,
    ) -> Result<Status, PikaError> {
        self.gpio.set_output(pins::CE0, true);
        self.gpio.write(pins::CE0, false);
        let result = self.spi.write_all(stream);
        self.gpio.write(pins::CE0, true);
        result?;
        if settle >= Duration::from_millis(1) {
            sleep(settle);
        } else {
            let due = Instant::now() + settle;
            while Instant::now() < due {
                std::hint::spin_loop();
            }
        }
        Ok(self.status())
    }

    /// Clock a stream out with CE0 held low and return at once (no settle
    /// wait, no status read): for latency measurements.
    pub fn write_stream_raw(&self, stream: &[u8]) -> Result<(), PikaError> {
        self.gpio.set_output(pins::CE0, true);
        self.gpio.write(pins::CE0, false);
        let result = self.spi.write_all(stream);
        self.gpio.write(pins::CE0, true);
        result
    }

    /// Frequency and duty of every IO5 line (median over timed chunks).
    pub fn measure_io5(
        &self,
        chunks: usize,
        chunk_len: usize,
        debounce: usize,
    ) -> Vec<crate::measure::PinEstimate> {
        let data = self.gpio.sample_chunks(chunks, chunk_len);
        let pin_list: Vec<u8> = pins::IO5.iter().flat_map(|(p, n)| [*p, *n]).collect();
        crate::measure::estimate_chunks(&data, &pin_list, debounce)
    }
}
