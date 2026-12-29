// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Out-of-band delivery of large `LoadNetwork` payloads.
//!
//! A heartbeat must stay small and fast: it carries liveness, placement and
//! peer maps for the whole cluster under a short deadline. A shared-brain
//! checkpoint can be larger than a gigabyte, which no heartbeat can carry
//! within its deadline or under the gRPC message limit. The orchestrator
//! therefore delivers such a command by reference (`payload_bytes` and
//! `load_fingerprint` set, `config_json` empty) and the worker streams the
//! payload with `FetchLoadPayload` in bounded frames.

use crate::distributed::proto::{LoadPayloadChunk, NetworkCommand};
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::{Stream, StreamExt};
use tonic::Status;

/// Payloads up to this size still travel inline in the heartbeat.
pub const LOAD_PAYLOAD_INLINE_MAX_BYTES: usize = 1024 * 1024;

/// Bytes per streamed frame.
pub const LOAD_PAYLOAD_CHUNK_BYTES: usize = 1024 * 1024;

/// A frame that does not arrive within this window aborts the fetch. The
/// whole transfer has no deadline: it may take as long as the link needs.
pub const LOAD_PAYLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest payload a worker accepts, as a guard against a corrupt length.
pub const LOAD_PAYLOAD_MAX_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// While a fetch waits for a serving slot, an empty frame goes out this
/// often, so the worker's [`LOAD_PAYLOAD_IDLE_TIMEOUT`] (the same on every
/// release) does not abort it.
pub const LOAD_PAYLOAD_KEEPALIVE: Duration = Duration::from_secs(10);

/// A worker that takes no frame for this long has given up (its own idle
/// timeout is shorter): the stream ends and frees its serving slot.
pub const LOAD_PAYLOAD_SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether a `LoadNetwork` command arrived by reference and still needs its
/// payload fetched.
pub fn needs_fetch(command: &NetworkCommand) -> bool {
    command.payload_bytes > 0 && command.config_json.is_empty()
}

/// The command a heartbeat carries in place of `command`: everything but the
/// payload, plus its length and the fingerprint the payload must reproduce.
pub fn by_reference(command: &NetworkCommand, load_fingerprint: u64) -> NetworkCommand {
    NetworkCommand {
        r#type: command.r#type,
        network_id: command.network_id.clone(),
        config_json: Vec::new(),
        layers: command.layers.clone(),
        redundant_layers: command.redundant_layers.clone(),
        desired_aarnn_depth: command.desired_aarnn_depth,
        neuron_model: command.neuron_model.clone(),
        learning_rule: command.learning_rule.clone(),
        payload_bytes: command.config_json.len() as u64,
        load_fingerprint,
        // The worker admits the load against this peak; without it the
        // worker assumes 6x the payload.
        load_memory_bytes: command.load_memory_bytes,
        load_memory_model: command.load_memory_model,
        legacy_load_memory_bytes: command.legacy_load_memory_bytes,
        control_issued_at_ms: command.control_issued_at_ms,
        // The worker charges itself what its own budget routes beyond this.
        point_reconstruction: command.point_reconstruction.clone(),
        // Whether the worker rebuilds what it loads as the network's Reset.
        reset_issued_at_ms: command.reset_issued_at_ms,
        reset_hold: command.reset_hold,
    }
}

/// Splits the command's payload into bounded frames. The command is shared,
/// so streaming does not copy the payload or hold any lock.
pub fn chunks(command: Arc<NetworkCommand>) -> impl Iterator<Item = LoadPayloadChunk> {
    let total = command.config_json.len();
    frames_of(total, move |range| command.config_json[range].to_vec())
}

/// Splits a shared payload (a held network payload) into bounded frames
/// without copying it whole or holding any lock.
pub fn payload_chunks<P>(payload: Arc<P>) -> impl Iterator<Item = LoadPayloadChunk>
where
    P: AsRef<[u8]> + ?Sized,
{
    let total = (*payload).as_ref().len();
    frames_of(total, move |range| (*payload).as_ref()[range].to_vec())
}

fn frames_of(
    total: usize,
    bytes: impl Fn(std::ops::Range<usize>) -> Vec<u8>,
) -> impl Iterator<Item = LoadPayloadChunk> {
    let frames = total.div_ceil(LOAD_PAYLOAD_CHUNK_BYTES).max(1);
    (0..frames).map(move |frame| {
        let start = frame * LOAD_PAYLOAD_CHUNK_BYTES;
        let end = (start + LOAD_PAYLOAD_CHUNK_BYTES).min(total);
        LoadPayloadChunk {
            offset: start as u64,
            total_bytes: total as u64,
            payload: bytes(start..end),
            final_chunk: frame + 1 == frames,
        }
    })
}

/// Streams a payload file in bounded frames (blocking: run it on a blocking
/// thread). The file must still have `expected_bytes`; frames stop quietly
/// when the receiver goes away. An incremental owner backup streams the
/// snapshot it composes with its base
/// ([`crate::backup_delta::open_snapshot`]), never the delta itself.
pub fn stream_file_chunks(
    path: &std::path::Path,
    expected_bytes: u64,
    sender: &tokio::sync::mpsc::Sender<Result<LoadPayloadChunk, Status>>,
) -> Result<(), String> {
    use std::io::Read;
    let opened = crate::backup_delta::open_snapshot(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let len = opened.len;
    let mut file = opened.reader;
    if len != expected_bytes {
        return Err(format!(
            "{} has {len} bytes, not the {expected_bytes} recorded",
            path.display()
        ));
    }
    let frames = len.div_ceil(LOAD_PAYLOAD_CHUNK_BYTES as u64).max(1);
    let mut offset = 0u64;
    for frame in 0..frames {
        let size = (len - offset).min(LOAD_PAYLOAD_CHUNK_BYTES as u64) as usize;
        let mut payload = vec![0u8; size];
        file.read_exact(&mut payload)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let chunk = LoadPayloadChunk {
            offset,
            total_bytes: len,
            payload,
            final_chunk: frame + 1 == frames,
        };
        offset += size as u64;
        if sender.blocking_send(Ok(chunk)).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

/// An empty frame that only shows the stream is alive. Every release's
/// [`assemble`] accepts it: it follows the `offset` bytes received so far,
/// agrees on the total and is not final.
pub fn keepalive_chunk(offset: u64, total_bytes: u64) -> LoadPayloadChunk {
    LoadPayloadChunk {
        offset,
        total_bytes,
        payload: Vec::new(),
        final_chunk: false,
    }
}

/// How a forwarded payload stream ended.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamEnd {
    /// The final frame (or an error frame) went out.
    Complete,
    /// The worker went away, or took no frame within the send timeout.
    ReceiverGone,
    /// The payload is no longer wanted (its assignment was superseded)
    /// after `sent_bytes` went out.
    Superseded { sent_bytes: u64 },
    /// The source ended before its final frame (a file read failed).
    SourceEnded { sent_bytes: u64 },
}

/// Sends one frame; false if the worker is gone or takes none within
/// `timeout`.
pub async fn send_frame(
    sender: &tokio::sync::mpsc::Sender<Result<LoadPayloadChunk, Status>>,
    frame: Result<LoadPayloadChunk, Status>,
    timeout: Duration,
) -> bool {
    matches!(
        tokio::time::timeout(timeout, sender.send(frame)).await,
        Ok(Ok(()))
    )
}

/// Forwards `frames` to the worker, asking `wanted` before each one: a
/// superseded payload stops mid-flight instead of finishing a transfer the
/// worker would discard, and a worker that stops taking frames frees the
/// stream after `send_timeout`. `sent` is told the bytes of each frame the
/// worker took.
pub async fn forward_frames<S>(
    mut frames: S,
    sender: &tokio::sync::mpsc::Sender<Result<LoadPayloadChunk, Status>>,
    mut wanted: impl FnMut() -> bool,
    mut sent: impl FnMut(u64),
    send_timeout: Duration,
) -> StreamEnd
where
    S: Stream<Item = Result<LoadPayloadChunk, Status>> + Unpin,
{
    let mut sent_bytes = 0u64;
    while let Some(frame) = frames.next().await {
        if !wanted() {
            return StreamEnd::Superseded { sent_bytes };
        }
        let (bytes, last) = match &frame {
            Ok(chunk) => (chunk.payload.len() as u64, chunk.final_chunk),
            Err(_) => (0, true),
        };
        if !send_frame(sender, frame, send_timeout).await {
            return StreamEnd::ReceiverGone;
        }
        sent(bytes);
        sent_bytes += bytes;
        if last {
            return StreamEnd::Complete;
        }
    }
    StreamEnd::SourceEnded { sent_bytes }
}

/// Reassembles a streamed payload, checking that the frames are contiguous,
/// agree on the total, and end with a final frame of exactly
/// `expected_bytes`.
pub async fn assemble<S>(
    mut stream: S,
    expected_bytes: u64,
    idle_timeout: Duration,
) -> Result<Vec<u8>, String>
where
    S: Stream<Item = Result<LoadPayloadChunk, Status>> + Unpin,
{
    if expected_bytes > LOAD_PAYLOAD_MAX_BYTES {
        return Err(format!(
            "load payload of {expected_bytes} bytes exceeds the {LOAD_PAYLOAD_MAX_BYTES}-byte limit"
        ));
    }
    let expected = usize::try_from(expected_bytes)
        .map_err(|_| format!("load payload of {expected_bytes} bytes does not fit in memory"))?;
    let mut payload = Vec::with_capacity(expected);
    loop {
        let chunk = match tokio::time::timeout(idle_timeout, stream.next()).await {
            Err(_) => {
                return Err(format!(
                    "load payload stalled at {} of {expected} bytes for {idle_timeout:?}",
                    payload.len()
                ));
            }
            Ok(None) => {
                return Err(format!(
                    "load payload ended at {} of {expected} bytes without a final frame",
                    payload.len()
                ));
            }
            Ok(Some(Err(status))) => return Err(format!("load payload fetch failed: {status}")),
            Ok(Some(Ok(chunk))) => chunk,
        };
        if chunk.total_bytes != expected_bytes {
            return Err(format!(
                "load payload frame reports {} bytes, expected {expected}",
                chunk.total_bytes
            ));
        }
        if chunk.offset != payload.len() as u64 {
            return Err(format!(
                "load payload frame at offset {} does not follow byte {}",
                chunk.offset,
                payload.len()
            ));
        }
        if payload.len() + chunk.payload.len() > expected {
            return Err(format!(
                "load payload frames exceed the expected {expected} bytes"
            ));
        }
        payload.extend_from_slice(&chunk.payload);
        if chunk.final_chunk {
            if payload.len() != expected {
                return Err(format!(
                    "load payload ended at {} of {expected} bytes",
                    payload.len()
                ));
            }
            return Ok(payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(payload: Vec<u8>) -> NetworkCommand {
        NetworkCommand {
            r#type: crate::distributed::proto::network_command::CommandType::LoadNetwork as i32,
            network_id: "shared".to_owned(),
            config_json: payload,
            layers: vec![0, 1],
            redundant_layers: vec![2],
            desired_aarnn_depth: 3,
            neuron_model: "lif".to_owned(),
            learning_rule: "stdp".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
            load_memory_bytes: 0,
            load_memory_model: 0,
            legacy_load_memory_bytes: 0,
            control_issued_at_ms: 0,
            point_reconstruction: None,
            reset_issued_at_ms: 0,
            reset_hold: 0,
        }
    }

    fn stream_of(
        frames: Vec<LoadPayloadChunk>,
    ) -> impl Stream<Item = Result<LoadPayloadChunk, Status>> + Unpin {
        tokio_stream::iter(frames.into_iter().map(Ok))
    }

    #[test]
    fn by_reference_keeps_the_assignment_and_drops_the_payload() {
        let full = command(vec![7; 3 * LOAD_PAYLOAD_CHUNK_BYTES]);
        let reference = by_reference(&full, 42);
        assert!(reference.config_json.is_empty());
        assert_eq!(reference.payload_bytes, full.config_json.len() as u64);
        assert_eq!(reference.load_fingerprint, 42);
        assert_eq!(reference.layers, full.layers);
        assert_eq!(reference.redundant_layers, full.redundant_layers);
        assert_eq!(reference.desired_aarnn_depth, full.desired_aarnn_depth);
        assert!(needs_fetch(&reference));
        assert!(!needs_fetch(&full));
    }

    #[tokio::test]
    async fn chunks_round_trip_through_assemble() {
        for size in [
            0,
            1,
            LOAD_PAYLOAD_CHUNK_BYTES,
            2 * LOAD_PAYLOAD_CHUNK_BYTES + 17,
        ] {
            let payload = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
            let frames = chunks(Arc::new(command(payload.clone()))).collect::<Vec<_>>();
            assert!(
                frames
                    .iter()
                    .all(|frame| frame.payload.len() <= LOAD_PAYLOAD_CHUNK_BYTES)
            );
            assert_eq!(frames.iter().filter(|frame| frame.final_chunk).count(), 1);
            let assembled = assemble(stream_of(frames), size as u64, LOAD_PAYLOAD_IDLE_TIMEOUT)
                .await
                .expect("payload assembles");
            assert_eq!(assembled, payload);
        }
    }

    #[tokio::test]
    async fn assemble_rejects_gaps_truncation_and_wrong_totals() {
        let payload = vec![1u8; 2 * LOAD_PAYLOAD_CHUNK_BYTES + 5];
        let frames = chunks(Arc::new(command(payload.clone()))).collect::<Vec<_>>();

        let mut gap = frames.clone();
        gap.remove(1);
        assert!(
            assemble(
                stream_of(gap),
                payload.len() as u64,
                LOAD_PAYLOAD_IDLE_TIMEOUT
            )
            .await
            .is_err()
        );

        let truncated = frames[..2].to_vec();
        assert!(
            assemble(
                stream_of(truncated),
                payload.len() as u64,
                LOAD_PAYLOAD_IDLE_TIMEOUT
            )
            .await
            .is_err()
        );

        assert!(
            assemble(
                stream_of(frames.clone()),
                payload.len() as u64 + 1,
                LOAD_PAYLOAD_IDLE_TIMEOUT
            )
            .await
            .is_err()
        );

        let failed = tokio_stream::iter(vec![
            Ok(frames[0].clone()),
            Err(Status::not_found("superseded")),
        ]);
        assert!(
            assemble(failed, payload.len() as u64, LOAD_PAYLOAD_IDLE_TIMEOUT)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn keepalive_frames_never_disturb_assembly() {
        // A queued fetch first gets empty frames at offset 0; a stream may
        // also carry them between data frames.
        let payload = vec![3u8; 2 * LOAD_PAYLOAD_CHUNK_BYTES + 9];
        let total = payload.len() as u64;
        let mut frames = vec![keepalive_chunk(0, total), keepalive_chunk(0, total)];
        for frame in chunks(Arc::new(command(payload.clone()))) {
            let next = frame.offset + frame.payload.len() as u64;
            let last = frame.final_chunk;
            frames.push(frame);
            if !last {
                frames.push(keepalive_chunk(next, total));
            }
        }
        let assembled = assemble(stream_of(frames), total, LOAD_PAYLOAD_IDLE_TIMEOUT)
            .await
            .expect("keepalives are accepted");
        assert_eq!(assembled, payload);
    }

    #[tokio::test]
    async fn a_superseded_payload_stops_mid_flight() {
        let payload = vec![5u8; 4 * LOAD_PAYLOAD_CHUNK_BYTES];
        let frames = || tokio_stream::iter(chunks(Arc::new(command(payload.clone()))).map(Ok));

        // Wanted for two frames, then superseded.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        let mut asked = 0;
        let end = forward_frames(
            frames(),
            &sender,
            || {
                asked += 1;
                asked <= 2
            },
            |_| {},
            LOAD_PAYLOAD_SEND_TIMEOUT,
        )
        .await;
        assert_eq!(
            end,
            StreamEnd::Superseded {
                sent_bytes: 2 * LOAD_PAYLOAD_CHUNK_BYTES as u64
            }
        );
        drop(sender);
        let mut received = 0;
        while receiver.recv().await.is_some() {
            received += 1;
        }
        assert_eq!(received, 2);

        // Wanted throughout: every frame goes out.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        let mut taken = Vec::new();
        let end = forward_frames(
            frames(),
            &sender,
            || true,
            |bytes| taken.push(bytes),
            LOAD_PAYLOAD_SEND_TIMEOUT,
        )
        .await;
        assert_eq!(end, StreamEnd::Complete);
        assert_eq!(taken, vec![LOAD_PAYLOAD_CHUNK_BYTES as u64; 4]);
        drop(sender);
        let mut received = 0;
        while receiver.recv().await.is_some() {
            received += 1;
        }
        assert_eq!(received, 4);

        // A worker that takes no frame frees the stream.
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let end = forward_frames(
            frames(),
            &sender,
            || true,
            |_| {},
            Duration::from_millis(20),
        )
        .await;
        assert_eq!(end, StreamEnd::ReceiverGone);
        drop(receiver);

        // A source that ends early is reported, not taken as complete.
        let (sender, _receiver) = tokio::sync::mpsc::channel(8);
        let mut partial = chunks(Arc::new(command(payload.clone()))).collect::<Vec<_>>();
        partial.truncate(1);
        let end = forward_frames(
            stream_of(partial),
            &sender,
            || true,
            |_| {},
            LOAD_PAYLOAD_SEND_TIMEOUT,
        )
        .await;
        assert_eq!(
            end,
            StreamEnd::SourceEnded {
                sent_bytes: LOAD_PAYLOAD_CHUNK_BYTES as u64
            }
        );
    }

    #[tokio::test]
    async fn assemble_gives_up_on_a_stalled_stream() {
        let stalled = tokio_stream::pending::<Result<LoadPayloadChunk, Status>>();
        let error = assemble(stalled, 10, Duration::from_millis(20))
            .await
            .expect_err("stalled stream fails");
        assert!(error.contains("stalled"), "{error}");
    }
}
