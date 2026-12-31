// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # aarnn-chem-service: chemistry as a distributed service
//!
//! Chemistry is served like physics: the scenery is replicated, authority is
//! partitioned. A coordinator splits the world's grid into tiles and gives
//! each tile to one worker. Every frame the physics side gates chemistry with
//! its clock (`Gate`), the coordinator plans the frame, and the workers run
//! it in rounds of `halo` substeps, sending the coordinator the band of
//! their interior other tiles need and receiving their fresh halo. The
//! result is bit-identical to the whole grid in one process (T0).
//!
//! The halo width trades redundant computation for fewer round trips; the
//! coordinator chooses it from measured round-trip time and measured compute
//! per cell ([`placement::choose_halo`]). It gives faster workers more cells
//! by the speed it measured ([`placement::assign`]), when a worker joins or
//! is lost.
//!
//! Several worlds may share workers: each coordinator draws a world id, and
//! a worker keeps the tiles of different worlds apart.

pub mod coordinator;
pub mod metrics;
pub mod placement;
pub mod worker;

pub mod pb {
    tonic::include_proto!("aarnn.chem.v1");
}

use aarnn_chem::geometry::Box3;
use tonic::transport::server::TcpIncoming;

/// Default coordinator port (configurable with --listen).
pub const DEFAULT_COORDINATOR_PORT: u16 = 47393;
/// Largest gRPC message either side accepts (world JSON, tile states).
pub const MAX_MESSAGE: usize = 512 << 20;

/// Connections of a server whose replies are sent at once. A round is a
/// small exchange that the next one waits for: with Nagle's algorithm on,
/// each waits for the peer's delayed acknowledgement (some 40 ms on Linux).
pub fn incoming(listener: tokio::net::TcpListener) -> TcpIncoming {
    TcpIncoming::from(listener).with_nodelay(Some(true))
}

pub fn f64s_to_bytes(v: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 8);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub fn bytes_to_f64s(b: &[u8]) -> Result<Vec<f64>, String> {
    if b.len() % 8 != 0 {
        return Err(format!("{} bytes is not a whole number of f64", b.len()));
    }
    Ok(b.chunks_exact(8)
        .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
        .collect())
}

pub fn box_to_pb(b: Box3) -> pb::Box3 {
    pb::Box3 {
        lo: b.lo.iter().map(|&x| x as u32).collect(),
        hi: b.hi.iter().map(|&x| x as u32).collect(),
    }
}

pub fn box_from_pb(b: &pb::Box3) -> Result<Box3, String> {
    if b.lo.len() != 3 || b.hi.len() != 3 {
        return Err("box needs 3 lo and 3 hi".into());
    }
    Ok(Box3 {
        lo: [b.lo[0] as usize, b.lo[1] as usize, b.lo[2] as usize],
        hi: [b.hi[0] as usize, b.hi[1] as usize, b.hi[2] as usize],
    })
}
