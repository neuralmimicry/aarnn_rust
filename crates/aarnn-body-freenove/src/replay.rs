// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Replay brain: serves recorded brain outputs over the strict AER1
//! reference protocol (the protocol of `examples/nn_tcp_server.rs` with
//! `NM_AER_REFERENCE_CONTRACT`), so any engine adapter that binds a brain,
//! or this bridge, receives exactly the outputs of a recorded run.
//!
//! Sources: a real-run recording (`aarnn-freenove-run-v1`, its `replies`) or
//! a compact outputs file (`aarnn-freenove-outputs-v1`). The k-th capture of
//! a session is answered with the outputs recorded for source step
//! `first + k` (an engine run in lock step submits every frame); a step the
//! recording has no reply for is answered with an empty frame.
use crate::record::{ReplyRecord, read_jsonl};
use aarnn_aer_legacy::{AerEvent, encode_events};
use aarnn_embodiment::aer::{Model, OutputCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

pub const OUTPUTS_SCHEMA: &str = "aarnn-freenove-outputs-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecordedOutputs {
    pub schema: String,
    pub model_digest: String,
    pub io_digest: String,
    pub output_code: OutputCodeName,
    pub outputs: usize,
    /// Source step of the first frame.
    pub first_step: u64,
    /// `(step - first_step, sparse counts)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<(u64, Vec<(usize, u32)>)>,
    /// Compact form for at most 32 outputs and at most one event per output
    /// and frame (a pulse-density brain): frame k's bit i = one event on
    /// output i. Read into `frames` on load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<u32>,
    #[serde(default)]
    pub note: String,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputCodeName {
    Spikes,
    PulseDensity,
}
impl From<OutputCode> for OutputCodeName {
    fn from(c: OutputCode) -> Self {
        match c {
            OutputCode::Spikes => Self::Spikes,
            OutputCode::PulseDensity => Self::PulseDensity,
        }
    }
}
impl OutputCodeName {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Spikes => "spikes",
            Self::PulseDensity => "pulse_density",
        }
    }
}

impl RecordedOutputs {
    /// From a run recording's header and rows.
    pub fn from_run(header: &Value, rows: &[Value]) -> Result<Self, String> {
        if header["schema"] != crate::record::SCHEMA {
            return Err("not an aarnn-freenove run recording".into());
        }
        let mut replies: Vec<ReplyRecord> = Vec::new();
        let mut code = None;
        for row in rows {
            if let Some(list) = row.get("replies") {
                let mut r: Vec<ReplyRecord> =
                    serde_json::from_value(list.clone()).map_err(|e| e.to_string())?;
                replies.append(&mut r);
            }
            if code.is_none() {
                code = row["output_code"].as_str().map(str::to_string);
            }
        }
        replies.sort_by_key(|r| r.source_step);
        replies.dedup_by_key(|r| r.source_step);
        let first_step = replies.first().map(|r| r.source_step).unwrap_or(0);
        Ok(Self {
            schema: OUTPUTS_SCHEMA.into(),
            model_digest: header["model_digest"].as_str().unwrap_or_default().into(),
            io_digest: header["io_digest"].as_str().unwrap_or_default().into(),
            output_code: if code.as_deref() == Some("pulse_density") {
                OutputCodeName::PulseDensity
            } else {
                OutputCodeName::Spikes
            },
            outputs: header["output_names"].as_array().map(Vec::len).unwrap_or(0),
            first_step,
            frames: replies
                .into_iter()
                .map(|r| (r.source_step - first_step, r.spikes))
                .collect(),
            masks: Vec::new(),
            note: format!(
                "extracted from {}",
                header["started"].as_str().unwrap_or("a run")
            ),
        })
    }
    /// A recording (`.jsonl`) or an outputs file (`.json`).
    pub fn load(path: &Path) -> Result<Self, String> {
        if path.extension().is_some_and(|e| e == "jsonl") {
            let (header, rows) = read_jsonl(path)?;
            return Self::from_run(&header, &rows);
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut out: Self =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if out.schema != OUTPUTS_SCHEMA {
            return Err(format!("{}: schema {}", path.display(), out.schema));
        }
        if !out.masks.is_empty() {
            if !out.frames.is_empty() || out.outputs > 32 {
                return Err(format!(
                    "{}: masks need at most 32 outputs and no frames",
                    path.display()
                ));
            }
            out.frames = out
                .masks
                .iter()
                .enumerate()
                .map(|(k, m)| {
                    (
                        k as u64,
                        (0..out.outputs)
                            .filter(|i| m >> i & 1 == 1)
                            .map(|i| (i, 1))
                            .collect(),
                    )
                })
                .collect();
            out.masks.clear();
        }
        Ok(out)
    }
    /// The compact form when it is lossless (see `masks`).
    pub fn compacted(&self) -> Self {
        let mut out = self.clone();
        let fits = self.outputs <= 32
            && self
                .frames
                .iter()
                .all(|(_, s)| s.iter().all(|(i, n)| *i < 32 && *n <= 1));
        if fits && !self.frames.is_empty() {
            let mut masks = vec![0u32; self.duration_steps() as usize];
            for (k, spikes) in &self.frames {
                for (i, n) in spikes {
                    if *n == 1 {
                        masks[*k as usize] |= 1 << i;
                    }
                }
            }
            out.masks = masks;
            out.frames.clear();
        }
        out
    }
    pub fn duration_steps(&self) -> u64 {
        self.frames.last().map(|f| f.0 + 1).unwrap_or(0)
    }
}

/// A running replay brain.
pub struct ReplayBrain {
    pub port: u16,
    stop: Arc<AtomicBool>,
    pub served: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<()>>,
}
impl ReplayBrain {
    /// Serve on `127.0.0.1:port` (0 = any free port), one peer at a time.
    pub fn start(outputs: RecordedOutputs, model: &Model, port: u16) -> Result<Self, String> {
        // The IO contract must match; the body record may differ (a twin
        // whose geometry changed since the recording keeps the same IO).
        if outputs.io_digest != model.io.digest {
            return Err("recorded outputs belong to a different IO contract".into());
        }
        if outputs.model_digest != model.digest {
            eprintln!(
                "{{\"replay_brain\":\"recorded on body record {} (now {}); same IO contract\"}}",
                outputs.model_digest, model.digest
            );
        }
        if outputs.outputs != model.io.output_names.len() {
            return Err("recorded output width differs from the record".into());
        }
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let served = Arc::new(AtomicU64::new(0));
        let frames: BTreeMap<u64, Vec<(usize, u32)>> = outputs.frames.iter().cloned().collect();
        let (s, n) = (stop.clone(), served.clone());
        let base = model.io.output_base;
        let sensors = model.io.sensors.len();
        let handle = thread::Builder::new()
            .name("freenove-replay-brain".into())
            .spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if let Err(e) = serve(stream, &outputs, &frames, base, sensors, &s, &n)
                            {
                                eprintln!(
                                    "{{\"replay_brain\":\"peer closed\",\"reason\":{:?}}}",
                                    e
                                );
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            port,
            stop,
            served,
            handle: Some(handle),
        })
    }
    pub fn stop(mut self) {
        self.shutdown();
    }
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
impl Drop for ReplayBrain {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn read_frame(stream: &mut TcpStream, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        if stop.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        match stream.read(&mut len[got..]) {
            Ok(0) => return Err("peer closed".into()),
            Ok(n) => got += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let n = u32::from_le_bytes(len) as usize;
    if !(1..=4 * 1024 * 1024).contains(&n) {
        return Err("frame budget".into());
    }
    let mut buf = vec![0u8; n];
    let mut got = 0;
    while got < n {
        match stream.read(&mut buf[got..]) {
            Ok(0) => return Err("peer closed".into()),
            Ok(k) => got += k,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stop.load(Ordering::Relaxed) {
                    return Err("stopped".into());
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(buf)
}
fn write_frame(stream: &mut TcpStream, payload: &[u8]) -> Result<(), String> {
    stream
        .write_all(&(payload.len() as u32).to_le_bytes())
        .and_then(|_| stream.write_all(payload))
        .map_err(|e| e.to_string())
}

fn serve(
    mut stream: TcpStream,
    outputs: &RecordedOutputs,
    frames: &BTreeMap<u64, Vec<(usize, u32)>>,
    base: u32,
    sensors: usize,
    stop: &AtomicBool,
    served: &AtomicU64,
) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(|e| e.to_string())?;
    stream.set_nodelay(true).map_err(|e| e.to_string())?;
    let hello: Value =
        serde_json::from_slice(&read_frame(&mut stream, stop)?).map_err(|e| e.to_string())?;
    if hello["io_digest"] != outputs.io_digest.as_str() {
        return Err("handshake names a different IO contract".into());
    }
    let expected_s = hello["sensory"].as_u64().unwrap_or(sensors as u64);
    let reply = serde_json::json!({
        "brain_id": hello["brain_id"],
        "brain_generation": hello["brain_generation"],
        "model_digest": hello["model_digest"],
        "io_digest": outputs.io_digest,
        "recorded_model_digest": outputs.model_digest,
        "expected_s": expected_s,
        "expected_o": outputs.outputs,
        "output_code": outputs.output_code.wire(),
        "replay": true,
    });
    write_frame(&mut stream, reply.to_string().as_bytes())?;
    let mut first: Option<u64> = None;
    loop {
        let packet = match read_frame(&mut stream, stop) {
            Ok(p) => p,
            Err(e) if e == "peer closed" || e == "stopped" => return Ok(()),
            Err(e) => return Err(e),
        };
        if packet.len() < 12 || &packet[..4] != b"AER1" {
            return Err("expected AER1 packets after the handshake".into());
        }
        let ts = u64::from_le_bytes(packet[4..12].try_into().unwrap());
        let step = ts / 2000;
        let k = step.saturating_sub(*first.get_or_insert(step));
        let events: Vec<AerEvent> = frames
            .get(&k)
            .map(|spikes| {
                spikes
                    .iter()
                    .filter(|(ch, n)| *ch < outputs.outputs && *n > 0)
                    .map(|&(ch, n)| AerEvent {
                        ts_us: ts,
                        addr: base + ch as u32,
                        value: n.min(255) as u8,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut out = encode_events(&events);
        if out.is_empty() {
            out.extend_from_slice(b"AER1");
            out.extend_from_slice(&ts.to_le_bytes());
        }
        write_frame(&mut stream, &out)?;
        served.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_outputs_round_trip_and_spike_counts_stay_sparse() {
        let o = RecordedOutputs {
            schema: OUTPUTS_SCHEMA.into(),
            model_digest: "m".into(),
            io_digest: "i".into(),
            output_code: OutputCodeName::PulseDensity,
            outputs: 18,
            first_step: 7,
            frames: vec![(0, vec![(0, 1), (17, 1)]), (2, vec![(3, 1)])],
            masks: Vec::new(),
            note: String::new(),
        };
        let c = o.compacted();
        assert_eq!(c.masks, vec![1 | 1 << 17, 0, 1 << 3]);
        let path = std::env::temp_dir().join(format!(
            "aarnn-freenove-outputs-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, serde_json::to_vec(&c).unwrap()).unwrap();
        let back = RecordedOutputs::load(&path).unwrap();
        std::fs::remove_file(&path).ok();
        let nonempty: Vec<_> = back
            .frames
            .iter()
            .filter(|f| !f.1.is_empty())
            .cloned()
            .collect();
        assert_eq!(nonempty, o.frames);
        // Counts above one (a spiking brain) keep the sparse form.
        let mut spiking = o.clone();
        spiking.frames[0].1[0].1 = 3;
        assert!(spiking.compacted().masks.is_empty());
    }
}
