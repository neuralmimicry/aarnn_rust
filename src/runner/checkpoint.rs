// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Runner checkpoints on disk: a directory with the compressed snapshot and
//! the [`Continuation`] beside it, so a long run can go on after a crash.
//!
//! The snapshot is streamed both ways ([`Runner::write_network_json`],
//! [`Runner::import_network_reader`]): neither side holds its text, which for
//! a complete fly connectome with its morphology is tens of GiB.

use super::snapshot_write::SNAPSHOT_WRITE_BUFFER;
use super::*;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The snapshot in a checkpoint directory (compact JSON, zstd).
pub const CHECKPOINT_SNAPSHOT_FILE: &str = "snapshot.json.zst";
/// The continuation in a checkpoint directory.
pub const CHECKPOINT_CONTINUATION_FILE: &str = "continuation.json";

/// Fastest level: the time goes into serialising, and the text is so
/// repetitive that higher levels gain little.
const ZSTD_LEVEL: i32 = 1;

/// Size of a written checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointSize {
    /// Snapshot JSON before compression, bytes.
    pub json: u64,
    /// The compressed snapshot on disk, bytes.
    pub stored: u64,
}

/// zstd-compressed snapshot as the seekable reader the import wants: it only
/// goes back to the start (its metadata pass), which restarts the decoder.
struct ZstdSnapshot {
    path: PathBuf,
    decoder: zstd::Decoder<'static, std::io::BufReader<std::fs::File>>,
    at: u64,
}

impl ZstdSnapshot {
    fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            decoder: zstd::Decoder::new(std::fs::File::open(path)?)?,
            at: 0,
        })
    }
}

impl Read for ZstdSnapshot {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.decoder.read(buf)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for ZstdSnapshot {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        match to {
            SeekFrom::Current(0) => {}
            SeekFrom::Start(0) => *self = Self::open(&self.path)?,
            _ => return Err(std::io::ErrorKind::Unsupported.into()),
        }
        Ok(self.at)
    }
}

/// Counts the bytes that pass through.
struct CountingWriter<W: Write>(W, u64);

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1 += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Write `bytes` to `path` and sync them. Not atomic by itself: for a file in
/// a directory that is renamed into place when complete.
pub fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Sync `dir`, then rename it to `to` (replacing an older `to`) and sync the
/// parent: after a crash `to` is absent or complete.
pub fn publish_dir(dir: &Path, to: &Path) -> std::io::Result<()> {
    let sync = |p: &Path| std::fs::File::open(p).and_then(|d| d.sync_all());
    sync(dir)?;
    if to.exists() {
        std::fs::remove_dir_all(to)?;
    }
    std::fs::rename(dir, to)?;
    to.parent().map_or(Ok(()), sync)
}

impl Runner {
    /// Write the complete state into the directory `dir` (created if needed),
    /// every file synced. The caller makes the directory appear atomically
    /// ([`publish_dir`]).
    pub fn write_checkpoint(&self, dir: &Path) -> anyhow::Result<CheckpointSize> {
        std::fs::create_dir_all(dir)?;
        let file = std::fs::File::create(dir.join(CHECKPOINT_SNAPSHOT_FILE))?;
        let mut out = CountingWriter(zstd::Encoder::new(file, ZSTD_LEVEL)?, 0);
        self.write_network_json(&mut out, SnapshotJsonStyle::Compact)?;
        let file = out.0.finish()?;
        file.sync_all()?;
        write_synced(
            &dir.join(CHECKPOINT_CONTINUATION_FILE),
            &self.continuation().to_json()?,
        )?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(CheckpointSize {
            json: out.1,
            stored: file.metadata()?.len(),
        })
    }

    /// Become the runner that wrote the checkpoint in `dir`, at step length
    /// `dt_ms` (a snapshot does not carry it): the next step is the one the
    /// writer would have taken.
    pub fn read_checkpoint(&mut self, dir: &Path, dt_ms: f64) -> anyhow::Result<()> {
        let path = dir.join(CHECKPOINT_SNAPSHOT_FILE);
        let snapshot = ZstdSnapshot::open(&path)
            .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", path.display()))?;
        self.import_network_reader(&mut std::io::BufReader::with_capacity(
            SNAPSHOT_WRITE_BUFFER,
            snapshot,
        ))?;
        self.set_dt(dt_ms);
        let state = std::fs::read(dir.join(CHECKPOINT_CONTINUATION_FILE))?;
        self.restore_continuation(&Continuation::from_json(&state)?)
    }
}
