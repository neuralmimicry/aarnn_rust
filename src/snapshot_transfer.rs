// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Bounded-frame transport for complete distributed network snapshots.
//!
//! The biological snapshot remains one logical, versioned document. This
//! adapter only changes its wire framing: every gRPC message stays small while
//! the total transfer can grow with the network and available storage.

use crate::distributed::proto::{
    NetworkSnapshotChunk, NetworkSnapshotResponse, NetworkSnapshotTransferMetadata,
};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use tokio_stream::StreamExt;
use tonic::Status;

pub const SNAPSHOT_TRANSFER_CHUNK_BYTES: usize = 1024 * 1024;
pub const SNAPSHOT_PAYLOAD_JSON: u32 = 1;
pub const SNAPSHOT_PAYLOAD_CHANNEL_STATE: u32 = 2;
pub const SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE: u32 = 3;

pub(crate) fn digest(payload: &[u8]) -> Vec<u8> {
    Sha256::digest(payload).to_vec()
}

/// Lazily splits a response into bounded protobuf frames without retaining a
/// second copy of the complete serialized snapshot.
pub struct SnapshotChunkEncoder {
    metadata: Option<NetworkSnapshotTransferMetadata>,
    payloads: VecDeque<(u32, String)>,
    current: Option<(u32, String, usize)>,
    sequence: u64,
    emitted_empty_frame: bool,
}

impl SnapshotChunkEncoder {
    pub fn new(response: NetworkSnapshotResponse) -> Self {
        let metadata = NetworkSnapshotTransferMetadata {
            network_id: response.network_id,
            step: response.step,
            sim_time_ms_bits: response.sim_time_ms_bits,
            cut_epoch: response.cut_epoch,
            participant_json: response.participant_json,
            channel_marker_json: response.channel_marker_json,
            snapshot_bytes: response.snapshot_json.len() as u64,
            snapshot_sha256: digest(response.snapshot_json.as_bytes()),
            channel_state_bytes: response.channel_state_json.len() as u64,
            channel_state_sha256: digest(response.channel_state_json.as_bytes()),
            authoritative_state_bytes: response.authoritative_state_json.len() as u64,
            authoritative_state_sha256: digest(response.authoritative_state_json.as_bytes()),
        };
        let payloads = [
            (SNAPSHOT_PAYLOAD_JSON, response.snapshot_json),
            (SNAPSHOT_PAYLOAD_CHANNEL_STATE, response.channel_state_json),
            (
                SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE,
                response.authoritative_state_json,
            ),
        ]
        .into_iter()
        .filter(|(_, payload)| !payload.is_empty())
        .collect();

        Self {
            metadata: Some(metadata),
            payloads,
            current: None,
            sequence: 0,
            emitted_empty_frame: false,
        }
    }
}

impl Iterator for SnapshotChunkEncoder {
    type Item = NetworkSnapshotChunk;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current.is_none() {
            self.current = self
                .payloads
                .pop_front()
                .map(|(kind, payload)| (kind, payload, 0));
        }

        let Some((kind, payload, offset)) = self.current.as_mut() else {
            // An empty sentinel is needed only when every payload is empty.
            // Non-empty transfers already mark their final payload frame and
            // must not receive a second, out-of-sequence terminal frame.
            if self.sequence > 0 {
                return None;
            }
            if self.emitted_empty_frame {
                return None;
            }
            self.emitted_empty_frame = true;
            return Some(NetworkSnapshotChunk {
                sequence: 0,
                payload_kind: 0,
                offset: 0,
                total_bytes: 0,
                payload: Vec::new(),
                metadata: self.metadata.take(),
                final_chunk: true,
            });
        };

        let end = offset
            .saturating_add(SNAPSHOT_TRANSFER_CHUNK_BYTES)
            .min(payload.len());
        let data = payload.as_bytes()[*offset..end].to_vec();
        let is_payload_end = end == payload.len();
        let total_bytes = payload.len() as u64;
        let chunk = NetworkSnapshotChunk {
            sequence: self.sequence,
            payload_kind: *kind,
            offset: *offset as u64,
            total_bytes,
            payload: data,
            metadata: self.metadata.take(),
            final_chunk: is_payload_end && self.payloads.is_empty(),
        };
        self.sequence = self.sequence.saturating_add(1);
        if is_payload_end {
            self.current = None;
        } else {
            *offset = end;
        }
        Some(chunk)
    }
}

/// Size and SHA-256 of everything written to it; keeps no bytes. The
/// streamed export serialises a snapshot into one first, for the transfer
/// metadata, then again into a [`SnapshotFrameWriter`].
#[derive(Default)]
pub struct HashingCounter {
    hasher: Sha256,
    bytes: u64,
}

impl HashingCounter {
    pub fn finish(self) -> (u64, Vec<u8>) {
        (self.bytes, self.hasher.finalize().to_vec())
    }
}

impl std::io::Write for HashingCounter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(data);
        self.bytes += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Writes the payloads of one snapshot transfer as the frames
/// [`SnapshotChunkEncoder`] makes of the same bytes (same sequence, offsets,
/// sizes and final flag), handing each frame to `emit` as soon as it is
/// full, so a payload never exists as one buffer. The metadata declares
/// every payload's size and digest, so it must be known before the first
/// byte ([`HashingCounter`]). Write the payloads in order (snapshot JSON,
/// channel state, authoritative state) with [`Self::payload`]; one the
/// metadata declares empty is skipped. A payload whose bytes differ from
/// the declaration is an error (the receiver would reject the transfer).
pub struct SnapshotFrameWriter<F>
where
    F: FnMut(NetworkSnapshotChunk) -> std::io::Result<()>,
{
    emit: F,
    metadata: Option<NetworkSnapshotTransferMetadata>,
    /// Non-empty payloads still to write: (kind, size, digest).
    declared: VecDeque<(u32, u64, Vec<u8>)>,
    sequence: u64,
}

impl<F> SnapshotFrameWriter<F>
where
    F: FnMut(NetworkSnapshotChunk) -> std::io::Result<()>,
{
    pub fn new(metadata: NetworkSnapshotTransferMetadata, emit: F) -> Self {
        let declared = [
            (
                SNAPSHOT_PAYLOAD_JSON,
                metadata.snapshot_bytes,
                metadata.snapshot_sha256.clone(),
            ),
            (
                SNAPSHOT_PAYLOAD_CHANNEL_STATE,
                metadata.channel_state_bytes,
                metadata.channel_state_sha256.clone(),
            ),
            (
                SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE,
                metadata.authoritative_state_bytes,
                metadata.authoritative_state_sha256.clone(),
            ),
        ]
        .into_iter()
        .filter(|(_, bytes, _)| *bytes > 0)
        .collect();
        Self {
            emit,
            metadata: Some(metadata),
            declared,
            sequence: 0,
        }
    }

    /// Writes payload `kind` through `write` (for example a serialiser).
    pub fn payload(
        &mut self,
        kind: u32,
        write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let Some((declared_kind, total, sha)) = self.declared.front().cloned() else {
            return Ok(());
        };
        if declared_kind != kind {
            // Declared empty: nothing to send.
            return Ok(());
        }
        self.declared.pop_front();
        let last = self.declared.is_empty();
        let mut frames = PayloadFrames {
            writer: self,
            kind,
            total,
            offset: 0,
            buffer: Vec::with_capacity(SNAPSHOT_TRANSFER_CHUNK_BYTES * 2),
            hasher: Sha256::new(),
            last,
        };
        write(&mut frames)?;
        frames.finish(&sha)
    }

    /// The empty transfer's single sentinel frame, when nothing was declared.
    pub fn finish(mut self) -> std::io::Result<()> {
        if !self.declared.is_empty() {
            return Err(std::io::Error::other(
                "snapshot payloads were not all written",
            ));
        }
        if self.sequence == 0 {
            (self.emit)(NetworkSnapshotChunk {
                sequence: 0,
                payload_kind: 0,
                offset: 0,
                total_bytes: 0,
                payload: Vec::new(),
                metadata: self.metadata.take(),
                final_chunk: true,
            })?;
        }
        Ok(())
    }

    fn frame(
        &mut self,
        kind: u32,
        offset: u64,
        total: u64,
        data: Vec<u8>,
        last: bool,
    ) -> std::io::Result<()> {
        let chunk = NetworkSnapshotChunk {
            sequence: self.sequence,
            payload_kind: kind,
            offset,
            total_bytes: total,
            final_chunk: last && offset + data.len() as u64 == total,
            payload: data,
            metadata: self.metadata.take(),
        };
        self.sequence += 1;
        (self.emit)(chunk)
    }
}

struct PayloadFrames<'a, F>
where
    F: FnMut(NetworkSnapshotChunk) -> std::io::Result<()>,
{
    writer: &'a mut SnapshotFrameWriter<F>,
    kind: u32,
    total: u64,
    offset: u64,
    buffer: Vec<u8>,
    hasher: Sha256,
    last: bool,
}

impl<F> PayloadFrames<'_, F>
where
    F: FnMut(NetworkSnapshotChunk) -> std::io::Result<()>,
{
    /// Sends full frames while more bytes than one frame are buffered: the
    /// payload's last frame is only known at the end. Each byte is copied
    /// once into its frame and the remainder (at most one frame) once to the
    /// front, however much one write buffered.
    fn drain_full(&mut self) -> std::io::Result<()> {
        let mut start = 0;
        let mut result = Ok(());
        while self.buffer.len() - start > SNAPSHOT_TRANSFER_CHUNK_BYTES {
            let data = self.buffer[start..start + SNAPSHOT_TRANSFER_CHUNK_BYTES].to_vec();
            start += SNAPSHOT_TRANSFER_CHUNK_BYTES;
            if let Err(error) = self.send(data) {
                result = Err(error);
                break;
            }
        }
        self.buffer.drain(..start);
        result
    }

    fn send(&mut self, data: Vec<u8>) -> std::io::Result<()> {
        let length = data.len() as u64;
        if self.offset + length > self.total {
            return Err(std::io::Error::other(format!(
                "snapshot payload {} is longer than the declared {} bytes",
                self.kind, self.total
            )));
        }
        self.writer
            .frame(self.kind, self.offset, self.total, data, self.last)?;
        self.offset += length;
        Ok(())
    }

    fn finish(mut self, declared_sha: &[u8]) -> std::io::Result<()> {
        let data = std::mem::take(&mut self.buffer);
        if !data.is_empty() {
            self.send(data)?;
        }
        let sha = std::mem::take(&mut self.hasher).finalize();
        if self.offset != self.total || sha[..] != *declared_sha {
            return Err(std::io::Error::other(format!(
                "snapshot payload {} differs from its declaration ({} of {} bytes)",
                self.kind, self.offset, self.total
            )));
        }
        Ok(())
    }
}

impl<F> std::io::Write for PayloadFrames<'_, F>
where
    F: FnMut(NetworkSnapshotChunk) -> std::io::Result<()>,
{
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(data);
        self.buffer.extend_from_slice(data);
        self.drain_full()?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct SnapshotChunkAssembler {
    metadata: Option<NetworkSnapshotTransferMetadata>,
    snapshot: Vec<u8>,
    channel_state: Vec<u8>,
    authoritative_state: Vec<u8>,
    next_sequence: u64,
    finished: bool,
}

impl SnapshotChunkAssembler {
    pub fn push(&mut self, chunk: NetworkSnapshotChunk) -> Result<(), String> {
        if self.finished || chunk.sequence != self.next_sequence {
            return Err("snapshot chunk sequence is invalid".to_owned());
        }
        self.next_sequence = self.next_sequence.saturating_add(1);

        if self.next_sequence == 1 {
            let metadata = chunk
                .metadata
                .ok_or_else(|| "snapshot stream omitted transfer metadata".to_owned())?;
            if metadata.network_id.trim().is_empty() {
                return Err("snapshot transfer has an empty network ID".to_owned());
            }
            self.metadata = Some(metadata);
        } else if chunk.metadata.is_some() {
            return Err("snapshot metadata appeared after the first chunk".to_owned());
        }

        let Some(metadata) = self.metadata.as_ref() else {
            return Err("snapshot transfer metadata is unavailable".to_owned());
        };
        let expected_total = match chunk.payload_kind {
            0 if self.next_sequence == 1 && chunk.final_chunk => {
                self.finished = true;
                return Ok(());
            }
            SNAPSHOT_PAYLOAD_JSON => metadata.snapshot_bytes,
            SNAPSHOT_PAYLOAD_CHANNEL_STATE => metadata.channel_state_bytes,
            SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE => metadata.authoritative_state_bytes,
            _ => return Err("snapshot chunk payload kind is invalid".to_owned()),
        };
        let target = match chunk.payload_kind {
            SNAPSHOT_PAYLOAD_JSON => &mut self.snapshot,
            SNAPSHOT_PAYLOAD_CHANNEL_STATE => &mut self.channel_state,
            SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE => &mut self.authoritative_state,
            _ => return Err("snapshot chunk payload kind is invalid".to_owned()),
        };
        if chunk.total_bytes != expected_total
            || chunk.offset != target.len() as u64
            || chunk.payload.is_empty()
            || chunk.payload.len() > SNAPSHOT_TRANSFER_CHUNK_BYTES
        {
            return Err("snapshot chunk bounds are invalid".to_owned());
        }
        let end = target
            .len()
            .checked_add(chunk.payload.len())
            .ok_or_else(|| "snapshot payload size overflow".to_owned())?;
        if end as u64 > expected_total {
            return Err("snapshot chunk exceeds declared payload length".to_owned());
        }
        target
            .try_reserve(chunk.payload.len())
            .map_err(|error| format!("snapshot payload allocation failed: {error}"))?;
        target.extend_from_slice(&chunk.payload);
        if chunk.final_chunk {
            self.finished = true;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<NetworkSnapshotResponse, String> {
        let metadata = self
            .metadata
            .ok_or_else(|| "snapshot stream is empty".to_owned())?;
        if !self.finished
            || self.snapshot.len() as u64 != metadata.snapshot_bytes
            || self.channel_state.len() as u64 != metadata.channel_state_bytes
            || self.authoritative_state.len() as u64 != metadata.authoritative_state_bytes
            || digest(&self.snapshot) != metadata.snapshot_sha256
            || digest(&self.channel_state) != metadata.channel_state_sha256
            || digest(&self.authoritative_state) != metadata.authoritative_state_sha256
        {
            return Err("snapshot stream is incomplete or failed digest verification".to_owned());
        }
        Ok(NetworkSnapshotResponse {
            network_id: metadata.network_id,
            snapshot_json: String::from_utf8(self.snapshot)
                .map_err(|error| format!("snapshot JSON is not UTF-8: {error}"))?,
            step: metadata.step,
            sim_time_ms_bits: metadata.sim_time_ms_bits,
            channel_state_json: String::from_utf8(self.channel_state)
                .map_err(|error| format!("channel state is not UTF-8: {error}"))?,
            cut_epoch: metadata.cut_epoch,
            participant_json: metadata.participant_json,
            channel_marker_json: metadata.channel_marker_json,
            authoritative_state_json: String::from_utf8(self.authoritative_state)
                .map_err(|error| format!("authoritative state is not UTF-8: {error}"))?,
        })
    }
}

pub async fn collect_snapshot_stream(
    mut stream: tonic::Streaming<NetworkSnapshotChunk>,
) -> Result<NetworkSnapshotResponse, String> {
    let mut assembler = SnapshotChunkAssembler::default();
    while let Some(chunk) = stream
        .next()
        .await
        .transpose()
        .map_err(|error: Status| error.to_string())?
    {
        assembler.push(chunk)?;
    }
    assembler.finish()
}

/// Stream a snapshot transfer's biological payload (kind
/// [`SNAPSHOT_PAYLOAD_JSON`]) into a new file at `path` without holding it in
/// memory: frames go to a temporary file next to `path`, the size and
/// SHA-256 are checked against the transfer metadata, the file is flushed and
/// renamed into place, and the directory is flushed. Memory stays at one
/// frame whatever the network's size. `skip` sees the metadata from the first
/// frame; returning `true` stops before anything is written (`Ok(None)`). An
/// existing `path` is replaced only by the final rename, never partially.
pub async fn write_snapshot_stream_to_file<S>(
    stream: S,
    path: &std::path::Path,
    skip: impl FnOnce(&NetworkSnapshotTransferMetadata) -> bool,
) -> Result<Option<NetworkSnapshotTransferMetadata>, String>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    Ok(write_snapshot_stream_to_file_seeded(stream, path, skip)
        .await?
        .map(|(metadata, _)| metadata))
}

/// [`write_snapshot_stream_to_file`], also returning the load-command
/// fingerprint seed of the written bytes
/// ([`crate::central_backup::LoadSeed`]), computed on the way so a central
/// backup never rereads its file to describe it.
pub async fn write_snapshot_stream_to_file_seeded<S>(
    stream: S,
    path: &std::path::Path,
    skip: impl FnOnce(&NetworkSnapshotTransferMetadata) -> bool,
) -> Result<Option<(NetworkSnapshotTransferMetadata, u64)>, String>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    Ok(write_snapshot_stream(stream, path, None, skip, true)
        .await?
        .map(|(metadata, seed, _)| (metadata, seed)))
}

/// [`write_snapshot_stream_to_file_seeded`] into a file that must not exist
/// yet: an existing `path` is never replaced (the transfer fails instead).
/// Central owner backups are written this way (through
/// [`write_snapshot_stream_to_new_file_or_delta`]), so no backup file is
/// ever overwritten.
#[allow(dead_code)]
pub async fn write_snapshot_stream_to_new_file_seeded<S>(
    stream: S,
    path: &std::path::Path,
    skip: impl FnOnce(&NetworkSnapshotTransferMetadata) -> bool,
) -> Result<Option<(NetworkSnapshotTransferMetadata, u64)>, String>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    Ok(write_snapshot_stream(stream, path, None, skip, false)
        .await?
        .map(|(metadata, seed, _)| (metadata, seed)))
}

/// The full backup an incremental one is written against, and the name the
/// delta file takes ([`write_snapshot_stream_to_new_file_or_delta`]).
#[derive(Clone, Debug)]
pub struct DeltaTarget {
    pub base_path: std::path::PathBuf,
    pub base_bytes: u64,
    pub base_sha256: String,
    pub delta_path: std::path::PathBuf,
}

/// [`write_snapshot_stream_to_new_file_seeded`], as an incremental backup
/// when `delta` names a base: the snapshot is then not written out, but a
/// delta of it against the base ([`crate::backup_delta`]), encoded on a
/// blocking thread as the frames arrive (a bounded channel between them:
/// memory stays at a few frames) and placed create-new at
/// [`DeltaTarget::delta_path`]. Size and SHA-256 are checked against the
/// transfer metadata as for a full file, and the load seed is of the
/// snapshot. A base that cannot be opened, or is not of its recorded size,
/// writes the full file at `path` instead. The third value is the delta's
/// statistics when one was written.
pub async fn write_snapshot_stream_to_new_file_or_delta<S>(
    stream: S,
    path: &std::path::Path,
    delta: Option<DeltaTarget>,
    skip: impl FnOnce(&NetworkSnapshotTransferMetadata) -> bool,
) -> Result<
    Option<(
        NetworkSnapshotTransferMetadata,
        u64,
        Option<crate::backup_delta::DeltaStats>,
    )>,
    String,
>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    write_snapshot_stream(stream, path, delta, skip, false).await
}

/// Frames to channel ahead of a delta encoder.
const DELTA_ENCODER_QUEUE_FRAMES: usize = 16;

/// Where a snapshot stream's frames go.
enum FrameSink {
    File(tokio::fs::File),
    Delta {
        frames: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        encoder: tokio::task::JoinHandle<std::io::Result<crate::backup_delta::DeltaStats>>,
    },
}

impl FrameSink {
    async fn write(&mut self, payload: Vec<u8>, temp: &std::path::Path) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        match self {
            FrameSink::File(file) => file
                .write_all(&payload)
                .await
                .map_err(|error| format!("cannot write {}: {error}", temp.display())),
            FrameSink::Delta { frames, encoder } => {
                let sent = match frames.as_ref() {
                    Some(frames) => frames.send(payload).await.is_ok(),
                    None => false,
                };
                if sent {
                    return Ok(());
                }
                // The encoder stopped early: its error says why.
                frames.take();
                Err(match encoder.await {
                    Ok(Err(error)) => format!("cannot encode {}: {error}", temp.display()),
                    Ok(Ok(_)) => format!("the delta encoder of {} stopped early", temp.display()),
                    Err(error) => {
                        format!("the delta encoder of {} failed: {error}", temp.display())
                    }
                })
            }
        }
    }

    /// Flush the file (the encoder flushes its own): the delta's
    /// statistics, for a delta.
    async fn finish(
        self,
        temp: &std::path::Path,
    ) -> Result<Option<crate::backup_delta::DeltaStats>, String> {
        match self {
            FrameSink::File(file) => {
                file.sync_all()
                    .await
                    .map_err(|error| format!("cannot flush {}: {error}", temp.display()))?;
                Ok(None)
            }
            FrameSink::Delta { frames, encoder } => {
                drop(frames);
                match encoder.await {
                    Ok(Ok(stats)) => Ok(Some(stats)),
                    Ok(Err(error)) => Err(format!("cannot encode {}: {error}", temp.display())),
                    Err(error) => Err(format!(
                        "the delta encoder of {} failed: {error}",
                        temp.display()
                    )),
                }
            }
        }
    }
}

/// Open `target`'s base for a delta (blocking): `None`, with the reason,
/// when it is missing or not of its recorded size.
fn open_delta_base(target: &DeltaTarget) -> Result<std::fs::File, String> {
    let base = std::fs::File::open(&target.base_path)
        .map_err(|error| format!("cannot open {}: {error}", target.base_path.display()))?;
    let len = base
        .metadata()
        .map_err(|error| format!("cannot stat {}: {error}", target.base_path.display()))?
        .len();
    if len != target.base_bytes {
        return Err(format!(
            "{} has {len} bytes, not the {} recorded",
            target.base_path.display(),
            target.base_bytes
        ));
    }
    Ok(base)
}

async fn write_snapshot_stream<S>(
    mut stream: S,
    path: &std::path::Path,
    delta: Option<DeltaTarget>,
    skip: impl FnOnce(&NetworkSnapshotTransferMetadata) -> bool,
    replace: bool,
) -> Result<
    Option<(
        NetworkSnapshotTransferMetadata,
        u64,
        Option<crate::backup_delta::DeltaStats>,
    )>,
    String,
>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    let first = next_frame(&mut stream).await?;
    if first.sequence != 0 {
        return Err("snapshot chunk sequence is invalid".to_owned());
    }
    let metadata = first
        .metadata
        .clone()
        .ok_or_else(|| "snapshot stream omitted transfer metadata".to_owned())?;
    if metadata.network_id.trim().is_empty() {
        return Err("snapshot transfer has an empty network ID".to_owned());
    }
    if skip(&metadata) {
        return Ok(None);
    }
    if metadata.snapshot_bytes == 0 {
        return Err("the node returned an empty snapshot".to_owned());
    }
    // An incremental backup only over a base that is there as recorded;
    // otherwise the full file.
    let base = match delta {
        Some(target) => {
            let opened = {
                let target = target.clone();
                tokio::task::spawn_blocking(move || open_delta_base(&target))
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|opened| opened)
            };
            match opened {
                Ok(base) => Some((target, base)),
                Err(error) => {
                    nm_err!(
                        "[warn] {}: its base is not usable ({}); the full snapshot is written",
                        target.delta_path.display(),
                        error
                    );
                    None
                }
            }
        }
        None => None,
    };
    let path = base.as_ref().map_or_else(
        || path.to_path_buf(),
        |(target, _)| target.delta_path.clone(),
    );
    let path = path.as_path();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("{} is not a file path", path.display()))?
        .to_string_lossy()
        .into_owned();
    let temp = parent.join(format!(
        ".{file_name}.partial-{}-{}",
        std::process::id(),
        fastrand::u32(..)
    ));
    // A write that never finishes (a timeout or a cancel drops it) removes
    // its partial file all the same: it can be as large as the snapshot.
    let mut partial = PartialFile(Some(temp.clone()));
    let result = async {
        let file = tokio::fs::File::create(&temp)
            .await
            .map_err(|error| format!("cannot create {}: {error}", temp.display()))?;
        let mut sink = match base {
            None => FrameSink::File(file),
            Some((target, base)) => {
                let out = file.into_std().await;
                let (frames, received) = tokio::sync::mpsc::channel(DELTA_ENCODER_QUEUE_FRAMES);
                let header = crate::backup_delta::DeltaHeader {
                    version: crate::backup_delta::DELTA_VERSION,
                    base_file: target
                        .base_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    base_bytes: target.base_bytes,
                    base_sha256: target.base_sha256.clone(),
                    bytes: metadata.snapshot_bytes,
                    sha256: hex_digest(&metadata.snapshot_sha256),
                };
                let encoder = tokio::task::spawn_blocking(move || {
                    crate::backup_delta::encode_open_file(
                        base,
                        &header,
                        crate::backup_delta::ChannelReader::new(received),
                        out,
                    )
                });
                FrameSink::Delta {
                    frames: Some(frames),
                    encoder,
                }
            }
        };
        let mut hasher = Sha256::new();
        let mut seed = crate::central_backup::LoadSeed::new(metadata.snapshot_bytes);
        let mut written = 0u64;
        let mut expected_sequence = 0u64;
        let mut chunk = first;
        loop {
            if chunk.sequence != expected_sequence
                || (expected_sequence > 0 && chunk.metadata.is_some())
            {
                return Err("snapshot chunk sequence is invalid".to_owned());
            }
            expected_sequence = expected_sequence.saturating_add(1);
            if chunk.payload.len() > SNAPSHOT_TRANSFER_CHUNK_BYTES {
                return Err("snapshot chunk bounds are invalid".to_owned());
            }
            if chunk.payload_kind == SNAPSHOT_PAYLOAD_JSON {
                if chunk.offset != written
                    || chunk.total_bytes != metadata.snapshot_bytes
                    || written + chunk.payload.len() as u64 > metadata.snapshot_bytes
                {
                    return Err(format!(
                        "snapshot frame at offset {} does not follow {written} of {} bytes",
                        chunk.offset, metadata.snapshot_bytes
                    ));
                }
                hasher.update(&chunk.payload);
                seed.update(&chunk.payload);
                written += chunk.payload.len() as u64;
                sink.write(std::mem::take(&mut chunk.payload), &temp)
                    .await?;
            }
            if chunk.final_chunk {
                break;
            }
            chunk = next_frame(&mut stream).await?;
        }
        if written != metadata.snapshot_bytes
            || hasher.finalize()[..] != metadata.snapshot_sha256[..]
        {
            return Err(format!(
                "snapshot transfer failed verification ({written} of {} bytes, SHA-256 checked)",
                metadata.snapshot_bytes
            ));
        }
        let delta_stats = sink.finish(&temp).await?;
        // A new file placed under its name: a write dropped from then until
        // it returns leaves an orphan, logged (see `Placing`).
        let mut placed = None;
        if replace {
            tokio::fs::rename(&temp, path)
                .await
                .map_err(|error| format!("cannot rename to {}: {error}", path.display()))?;
        } else {
            // Never over a file already at `path` (a hard link, or a
            // no-replace rename where the filesystem has none).
            let (from, to) = (temp.clone(), path.to_path_buf());
            let (placed_tx, placed_rx) = tokio::sync::oneshot::channel();
            let placing = Placing {
                path: Some(path.to_path_buf()),
                placed: placed_rx,
            };
            tokio::task::spawn_blocking(move || {
                let placed = crate::central_backup::link_new(&from, &to);
                // The write was abandoned while the file was placed: it
                // stays, and nothing records it.
                if let Err(Ok(_)) = placed_tx.send(placed) {
                    log_orphan(&to);
                }
            });
            placing
                .wait()
                .await
                .map_err(|error| format!("cannot place {}: {error}", path.display()))?
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::AlreadyExists {
                        format!("{} already exists: it is never replaced", path.display())
                    } else {
                        format!("cannot place {}: {error}", path.display())
                    }
                })?;
            placed = Some(Placed(Some(path.to_path_buf())));
        }
        // Make the rename itself durable.
        if let Ok(directory) = tokio::fs::File::open(parent).await {
            let _ = directory.sync_all().await;
        }
        if let Some(mut placed) = placed {
            placed.0 = None;
        }
        Ok((seed.finish(), delta_stats))
    }
    .await;
    let result = match result {
        Ok((seed, delta_stats)) => Ok(Some((metadata, seed, delta_stats))),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp).await;
            Err(error)
        }
    };
    partial.disarm();
    result
}

/// A new file being placed under its name on a blocking thread. A write
/// dropped meanwhile (a timeout, a cancel) cannot stop that: a file placed
/// then is an orphan nothing records, logged with its path (by whichever
/// side sees it last) and never removed automatically.
struct Placing {
    path: Option<std::path::PathBuf>,
    placed: tokio::sync::oneshot::Receiver<std::io::Result<crate::central_backup::NewName>>,
}

impl Placing {
    async fn wait(
        mut self,
    ) -> Result<
        std::io::Result<crate::central_backup::NewName>,
        tokio::sync::oneshot::error::RecvError,
    > {
        let placed = (&mut self.placed).await;
        self.path = None;
        placed
    }
}

impl Drop for Placing {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && let Ok(Ok(_)) = self.placed.try_recv()
        {
            log_orphan(&path);
        }
    }
}

/// A new file in place whose write has not returned yet: dropping the write
/// now leaves an orphan, logged with its path.
struct Placed(Option<std::path::PathBuf>);

impl Drop for Placed {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            log_orphan(&path);
        }
    }
}

fn log_orphan(path: &std::path::Path) {
    nm_err!(
        "[warn] snapshot transfer: {} was placed after its write was abandoned (a timeout or a cancel); it is kept and nothing records it",
        path.display()
    );
}

/// A partial transfer file, removed when its write is dropped before it
/// ends (see [`write_snapshot_stream`]).
struct PartialFile(Option<std::path::PathBuf>);

impl PartialFile {
    /// The write ended (placed or removed): nothing left to remove.
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else {
            return;
        };
        let remove = move || {
            let _ = std::fs::remove_file(&path);
        };
        // Off the async workers where there are some: unlinking a large
        // file takes a while.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(remove);
            }
            Err(_) => remove(),
        }
    }
}

async fn next_frame<S>(stream: &mut S) -> Result<NetworkSnapshotChunk, String>
where
    S: tokio_stream::Stream<Item = Result<NetworkSnapshotChunk, Status>> + Unpin,
{
    stream
        .next()
        .await
        .ok_or_else(|| "snapshot stream ended before its final frame".to_owned())?
        .map_err(|status| format!("snapshot stream failed: {status}"))
}

/// Lower-case hexadecimal form of a digest.
pub fn hex_digest(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(snapshot_json: String) -> NetworkSnapshotResponse {
        NetworkSnapshotResponse {
            network_id: "shared-network".to_owned(),
            snapshot_json,
            step: 42,
            sim_time_ms_bits: 1.5_f64.to_bits(),
            channel_state_json: "{\"channel\":true}".to_owned(),
            cut_epoch: 7,
            participant_json: "{\"participant\":true}".to_owned(),
            channel_marker_json: "{\"marker\":true}".to_owned(),
            authoritative_state_json: "{\"authoritative\":true}".to_owned(),
        }
    }

    #[test]
    fn snapshot_transfer_round_trips_multiple_payloads_and_frames() {
        let expected = response("x".repeat(SNAPSHOT_TRANSFER_CHUNK_BYTES + 17));
        let chunks = SnapshotChunkEncoder::new(expected.clone()).collect::<Vec<_>>();
        assert_eq!(chunks.len(), 4);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.payload.len() <= SNAPSHOT_TRANSFER_CHUNK_BYTES)
        );

        let mut assembler = SnapshotChunkAssembler::default();
        for chunk in chunks {
            assembler.push(chunk).expect("valid snapshot chunk");
        }
        assert_eq!(assembler.finish().expect("complete snapshot"), expected);
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aarnn-snapshot-file-{tag}-{}-{}",
            std::process::id(),
            fastrand::u32(..)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[tokio::test]
    async fn a_snapshot_stream_is_written_to_disk_and_verified() {
        let expected = response("y".repeat(2 * SNAPSHOT_TRANSFER_CHUNK_BYTES + 5));
        let dir = temp_dir("ok");
        let path = dir.join("fetched.snapshot.json");
        let chunks = SnapshotChunkEncoder::new(expected.clone()).map(Ok::<_, Status>);
        let metadata = write_snapshot_stream_to_file(tokio_stream::iter(chunks), &path, |_| false)
            .await
            .expect("stream written")
            .expect("not skipped");
        assert_eq!(metadata.step, 42);
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            expected.snapshot_json
        );
        assert_eq!(
            hex_digest(&metadata.snapshot_sha256),
            hex_digest(&Sha256::digest(expected.snapshot_json.as_bytes()))
        );
        // Only the snapshot is left in the directory.
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_corrupt_or_truncated_stream_leaves_no_file() {
        let expected = response("z".repeat(SNAPSHOT_TRANSFER_CHUNK_BYTES + 9));
        let dir = temp_dir("bad");
        let path = dir.join("fetched.snapshot.json");
        let mut corrupt = SnapshotChunkEncoder::new(expected.clone()).collect::<Vec<_>>();
        corrupt[1].payload[0] ^= 1;
        let error = write_snapshot_stream_to_file(
            tokio_stream::iter(corrupt.into_iter().map(Ok::<_, Status>)),
            &path,
            |_| false,
        )
        .await
        .expect_err("digest mismatch");
        assert!(error.contains("verification"), "{error}");
        let truncated = SnapshotChunkEncoder::new(expected)
            .take(1)
            .map(Ok::<_, Status>);
        let error = write_snapshot_stream_to_file(tokio_stream::iter(truncated), &path, |_| false)
            .await
            .expect_err("truncated");
        assert!(error.contains("ended"), "{error}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Owner backups are written create-new: a file already at the path is
    /// never replaced, and no temporary file is left behind.
    #[tokio::test]
    async fn a_new_file_write_never_replaces_an_existing_file() {
        let expected = response("w".repeat(SNAPSHOT_TRANSFER_CHUNK_BYTES + 3));
        let dir = temp_dir("new");
        let path = dir.join("b00000001-l0.snapshot.json");
        let chunks = || {
            tokio_stream::iter(
                SnapshotChunkEncoder::new(expected.clone())
                    .map(Ok::<_, Status>)
                    .collect::<Vec<_>>(),
            )
        };
        write_snapshot_stream_to_new_file_seeded(chunks(), &path, |_| false)
            .await
            .expect("written")
            .expect("not skipped");
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            expected.snapshot_json
        );
        std::fs::write(&path, b"an existing backup").expect("existing");
        let error = write_snapshot_stream_to_new_file_seeded(chunks(), &path, |_| false)
            .await
            .expect_err("never replaced");
        assert!(error.contains("never replaced"), "{error}");
        assert_eq!(std::fs::read(&path).expect("file"), b"an existing backup");
        assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A transfer dropped part way (a timeout, a cancel) leaves no partial
    /// file behind.
    #[tokio::test]
    async fn a_dropped_transfer_removes_its_partial_file() {
        let expected = response("p".repeat(SNAPSHOT_TRANSFER_CHUNK_BYTES * 2 + 3));
        let dir = temp_dir("dropped");
        let path = dir.join("b00000002-l0.snapshot.json");
        let first = SnapshotChunkEncoder::new(expected)
            .map(Ok::<_, Status>)
            .take(2)
            .collect::<Vec<_>>();
        // Two frames, then the owner never sends another.
        let stream =
            tokio_stream::StreamExt::chain(tokio_stream::iter(first), tokio_stream::pending());
        let mut write = Box::pin(write_snapshot_stream_to_new_file_seeded(
            stream,
            &path,
            |_| false,
        ));
        // Run it until its partial file is there, then drop it.
        let partial_files = || {
            std::fs::read_dir(&dir)
                .expect("dir")
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().contains(".partial-"))
                .count()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while partial_files() == 0 {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(20), write.as_mut())
                    .await
                    .is_err(),
                "the owner never finished"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "the partial file is written"
            );
        }
        assert_eq!(
            partial_files(),
            1,
            "the partial file existed before the drop"
        );
        drop(write);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::read_dir(&dir).expect("dir").count() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the partial file is removed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_snapshot_transfer_uses_one_metadata_sentinel_frame() {
        let expected = NetworkSnapshotResponse {
            network_id: "empty-network".to_owned(),
            snapshot_json: String::new(),
            step: 0,
            sim_time_ms_bits: 0.0_f64.to_bits(),
            channel_state_json: String::new(),
            cut_epoch: 0,
            participant_json: String::new(),
            channel_marker_json: String::new(),
            authoritative_state_json: String::new(),
        };
        let chunks = SnapshotChunkEncoder::new(expected.clone()).collect::<Vec<_>>();
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].metadata.is_some());
        assert!(chunks[0].final_chunk);

        let mut assembler = SnapshotChunkAssembler::default();
        assembler
            .push(chunks.into_iter().next().expect("sentinel frame"))
            .expect("valid empty transfer");
        assert_eq!(assembler.finish().expect("complete snapshot"), expected);
    }

    #[test]
    fn snapshot_transfer_chunks_a_payload_larger_than_sixty_four_mib() {
        let bytes = 64 * 1024 * 1024 + 1;
        let expected = response("x".repeat(bytes));
        let total_bytes = expected.snapshot_json.len()
            + expected.channel_state_json.len()
            + expected.authoritative_state_json.len();
        let encoder = SnapshotChunkEncoder::new(expected);
        let mut count = 0;
        let mut total = 0usize;
        for chunk in encoder {
            assert!(chunk.payload.len() <= SNAPSHOT_TRANSFER_CHUNK_BYTES);
            total += chunk.payload.len();
            count += 1;
        }
        assert_eq!(total, total_bytes);
        assert_eq!(count, bytes.div_ceil(SNAPSHOT_TRANSFER_CHUNK_BYTES) + 2);
    }

    #[test]
    fn the_frame_writer_matches_the_encoder_frame_for_frame() {
        for (snapshot_len, channel_len, authoritative_len) in [
            (3 * SNAPSHOT_TRANSFER_CHUNK_BYTES + 17, 9, 0),
            (2 * SNAPSHOT_TRANSFER_CHUNK_BYTES, 0, 5),
            (11, 0, 0),
            (0, 0, 0),
        ] {
            let text = |len: usize, seed: u8| {
                (0..len)
                    .map(|i| (b'a' + ((i as u8).wrapping_mul(seed) % 26)) as char)
                    .collect::<String>()
            };
            let response = NetworkSnapshotResponse {
                network_id: "net".to_owned(),
                snapshot_json: text(snapshot_len, 7),
                step: 42,
                sim_time_ms_bits: 1.5f64.to_bits(),
                channel_state_json: text(channel_len, 3),
                authoritative_state_json: text(authoritative_len, 5),
                ..Default::default()
            };
            let expected = SnapshotChunkEncoder::new(response.clone()).collect::<Vec<_>>();
            // Uneven writes, as a serialiser makes them, and one write of a
            // whole multi-frame payload.
            for piece_len in [4093, usize::MAX] {
                let metadata = expected[0].metadata.clone().expect("metadata");
                let mut frames = Vec::new();
                let mut writer = SnapshotFrameWriter::new(metadata, |chunk| {
                    frames.push(chunk);
                    Ok(())
                });
                for (kind, payload) in [
                    (SNAPSHOT_PAYLOAD_JSON, &response.snapshot_json),
                    (SNAPSHOT_PAYLOAD_CHANNEL_STATE, &response.channel_state_json),
                    (
                        SNAPSHOT_PAYLOAD_AUTHORITATIVE_STATE,
                        &response.authoritative_state_json,
                    ),
                ] {
                    writer
                        .payload(kind, |out| {
                            for piece in payload.as_bytes().chunks(piece_len) {
                                out.write_all(piece)?;
                            }
                            Ok(())
                        })
                        .expect("payload");
                }
                writer.finish().expect("finish");
                assert_eq!(
                    frames, expected,
                    "{snapshot_len}/{channel_len}/{authoritative_len} in pieces of {piece_len}"
                );
            }
        }
    }

    #[test]
    fn the_frame_writer_refuses_bytes_that_differ_from_the_declaration() {
        let response = NetworkSnapshotResponse {
            network_id: "net".to_owned(),
            snapshot_json: "{\"t\":1}".to_owned(),
            ..Default::default()
        };
        let metadata = SnapshotChunkEncoder::new(response)
            .next()
            .and_then(|chunk| chunk.metadata)
            .expect("metadata");
        let mut writer = SnapshotFrameWriter::new(metadata, |_| Ok(()));
        assert!(
            writer
                .payload(SNAPSHOT_PAYLOAD_JSON, |out| out.write_all(b"{\"t\":2}"))
                .is_err()
        );
    }

    #[test]
    fn snapshot_transfer_rejects_a_modified_payload() {
        let mut chunks = SnapshotChunkEncoder::new(response("{}".to_owned()));
        let mut chunk = chunks.next().expect("snapshot chunk");
        chunk.payload[0] ^= 1;
        let mut assembler = SnapshotChunkAssembler::default();
        assembler.push(chunk).expect("framing remains valid");
        for chunk in chunks {
            assembler.push(chunk).expect("framing remains valid");
        }
        assert!(assembler.finish().is_err());
    }
}
