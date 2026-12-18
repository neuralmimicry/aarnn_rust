// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Real-run recordings (`aarnn-freenove-run-v1`, JSON lines): a header, then
//! one row every `trace_every` 2 ms frames. Rows are written on their own
//! thread so the control loop never waits for the SD card.
//!
//! Two replays use them:
//! - kinematic: every row carries `time_s` and a full MuJoCo `qpos` (root
//!   pose from the IMU attitude and leg kinematics, joints from the
//!   efference copy), the fields `aarnn-mujoco --replay TRACE --video OUT`
//!   reads, so a real run renders in the twin's body;
//! - dynamic: every brain reply the robot applied is kept (`replies`, never
//!   subsampled). `aarnn-freenove replay-brain` serves them over the strict
//!   AER1 reference protocol, so the twin (MuJoCo or Webots, `--lockstep`)
//!   receives exactly the motor commands the real robot received, and
//!   `aarnn-freenove compare` sets the two runs side by side.
//!
//! The header carries the calibration, the servo model (latency, deadband,
//! backlash, speed) and the provenance of every channel, so the twin can be
//! calibrated to the real servos and analysis never mistakes an estimate for
//! a measurement.
use crate::safety::{Event, Mode};
use crate::sensors::BodyImu;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

pub const SCHEMA: &str = "aarnn-freenove-run-v1";
/// MuJoCo `qpos` layout of the hexapod twin.
pub const QPOS_LAYOUT: &str = "root free joint [x, y, z, qw, qx, qy, qz] then the 18 leg joints in output order. Estimated: x, y = 0 (no odometry); z from leg kinematics in floor mode, else the twin's spawn height; attitude from the IMU (yaw gyro-integrated); joints from the efference copy";

/// One applied brain reply (sparse output counts).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplyRecord {
    pub source_step: u64,
    pub step: u64,
    pub spikes: Vec<(usize, u32)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub step: u64,
    pub time_s: f64,
    pub state: &'static str,
    pub mode: Option<Mode>,
    pub sensors: Vec<f64>,
    /// Channels fed their neutral value this frame (source missing or stale).
    pub stale: Vec<usize>,
    /// Efference-copy joint estimates (rad).
    pub joint_q: Vec<f64>,
    /// Per joint: false while relaxed (the angle is unknown).
    pub estimate_valid: Vec<bool>,
    pub qpos: Vec<f64>,
    /// Commands after the safety supervisor (rad); `None` = relaxed.
    pub commanded_q: Vec<Option<f64>>,
    /// Shadow mode: what would have been commanded (rad).
    pub shadow_q: Option<Vec<f64>>,
    /// Decoded network targets before the supervisor (rad).
    pub network_q: Option<Vec<f64>>,
    pub pulses_us: Vec<Option<f64>>,
    pub motor_rates: Vec<f64>,
    pub replies: Vec<ReplyRecord>,
    pub applied: u64,
    pub expired: u64,
    pub exchanges: u64,
    pub pre_admission_gaps: u64,
    pub output_code: Option<String>,
    pub imu: Option<BodyImu>,
    pub attitude_rad: [f64; 3],
    pub battery_v: Option<[f64; 2]>,
    pub sonar_m: Option<Option<f64>>,
    pub luminance: Option<f64>,
    pub loop_gap_ms: f64,
    pub events: Vec<Event>,
}

pub struct Recorder {
    tx: Option<SyncSender<Row>>,
    dropped: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<Result<u64, String>>>,
    pub path: PathBuf,
}
impl Recorder {
    /// Create `dir/NAME.jsonl` (never overwrites) and write the header.
    pub fn create(dir: &Path, name: &str, header: &Value) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!("{name}.jsonl"));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut writer = std::io::BufWriter::new(file);
        writeln!(writer, "{header}").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let (tx, rx): (SyncSender<Row>, Receiver<Row>) = mpsc::sync_channel(4096);
        let shown = path.clone();
        let handle = thread::Builder::new()
            .name("freenove-recorder".into())
            .spawn(move || -> Result<u64, String> {
                let mut rows = 0;
                let mut flushed = Instant::now();
                loop {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(row) => {
                            let line = serde_json::to_string(&row).map_err(|e| e.to_string())?;
                            writeln!(writer, "{line}")
                                .map_err(|e| format!("{}: {e}", shown.display()))?;
                            rows += 1;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    if flushed.elapsed() > Duration::from_secs(1) {
                        writer.flush().map_err(|e| e.to_string())?;
                        flushed = Instant::now();
                    }
                }
                writer.flush().map_err(|e| e.to_string())?;
                Ok(rows)
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx: Some(tx),
            dropped: Arc::new(AtomicU64::new(0)),
            handle: Some(handle),
            path,
        })
    }
    /// Queue a row without blocking; a full queue drops it (counted).
    pub fn push(&self, row: Row) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(row)
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    /// Close and return (rows written, rows dropped).
    pub fn finish(mut self) -> Result<(u64, u64), String> {
        self.tx.take();
        let rows = match self.handle.take() {
            Some(h) => h
                .join()
                .map_err(|_| "recorder thread panicked".to_string())??,
            None => 0,
        };
        Ok((rows, self.dropped()))
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Read a JSON-lines file: the header and every row.
pub fn read_jsonl(path: &Path) -> Result<(Value, Vec<Value>), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut lines = std::io::BufReader::new(file).lines();
    let header: Value = serde_json::from_str(
        &lines
            .next()
            .ok_or_else(|| format!("{}: empty", path.display()))?
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{} header: {e}", path.display()))?;
    let mut rows = Vec::new();
    for (n, line) in lines.enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        rows.push(
            serde_json::from_str(&line)
                .map_err(|e| format!("{} line {}: {e}", path.display(), n + 2))?,
        );
    }
    Ok((header, rows))
}
