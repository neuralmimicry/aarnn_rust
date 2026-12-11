// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-knowledge-serve <mesh.json> <listen-addr> [shards]`
//! `aarnn-knowledge-serve --bank <bank.json> <listen-addr> [shards] [budget-mib] [--preload]`
//!
//! Hosts Evelyn knowledge regions as a network service, so regions can be
//! placed on any estate node. Each connection is served on its own thread.
//!
//! **One region** (a dense feed-forward layer). Wire protocol
//! (little-endian), repeated per request on one connection:
//! - request:  `u32 n` then `n` f32 input values (`n` = region input width)
//! - response: `u32 status` (0 = ok), `u32 m`, then `m` f32 output values
//!
//! **A bank** (`--bank`): many regions keyed by block, such as the experts
//! of mixture-of-experts layers (`0:17`, `0:shared`). Each request names the
//! regions to run on one input; see [`aarnn_rust::knowledge_bank`] for the
//! protocol. Regions are read on first use (all at start with `--preload`)
//! and at most `budget-mib` MiB of synapse weights are kept in memory
//! (0 = no limit).
//!
//! Malformed requests get a non-zero status and the connection is closed;
//! the server keeps running.

use aarnn_rust::knowledge_bank::{
    self, RegionBank, STATUS_BAD_REQUEST, STATUS_OK, STATUS_RUN_FAILED, STATUS_UNKNOWN_REGION,
};
use aarnn_rust::knowledge_region::FfnRegion;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: aarnn-knowledge-serve <mesh.json> <listen-addr> [shards]\n       aarnn-knowledge-serve --bank <bank.json> <listen-addr> [shards] [budget-mib] [--preload]";

fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn serve(region: Arc<FfnRegion>, stream: TcpStream, shards: usize) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    // A request may queue behind others on a busy node, but an idle client
    // should not hold a thread for ever.
    stream.set_read_timeout(Some(Duration::from_secs(3600)))?;
    let peer = stream.peer_addr().ok();
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = BufWriter::new(stream);
    loop {
        let n = match read_u32(&mut r) {
            Ok(n) => n as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        if n != region.inputs() {
            w.write_all(&1u32.to_le_bytes())?;
            w.write_all(&0u32.to_le_bytes())?;
            w.flush()?;
            return Ok(());
        }
        let mut buf = vec![0u8; n * 4];
        r.read_exact(&mut buf)?;
        let x: Vec<f32> = buf
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let t = Instant::now();
        match region.run(&x, shards) {
            Ok((y, stats)) => {
                w.write_all(&0u32.to_le_bytes())?;
                w.write_all(&(y.len() as u32).to_le_bytes())?;
                for v in &y {
                    w.write_all(&v.to_le_bytes())?;
                }
                w.flush()?;
                eprintln!(
                    "{peer:?}: {} neurons in {:.2}s",
                    stats.neurons,
                    t.elapsed().as_secs_f32()
                );
            }
            Err(e) => {
                eprintln!("{peer:?}: run failed: {e}");
                w.write_all(&2u32.to_le_bytes())?;
                w.write_all(&0u32.to_le_bytes())?;
                w.flush()?;
                return Ok(());
            }
        }
    }
}

fn serve_bank(bank: Arc<RegionBank>, stream: TcpStream, shards: usize) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(3600)))?;
    let peer = stream.peer_addr().ok();
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = BufWriter::new(stream);
    let refuse = |w: &mut BufWriter<TcpStream>, status: u32| -> std::io::Result<()> {
        knowledge_bank::write_response(w, status, &[])?;
        w.flush()
    };
    loop {
        let request = match knowledge_bank::read_request(&mut r) {
            Ok(Some(q)) => q,
            Ok(None) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                eprintln!("{peer:?}: bad request: {e}");
                return refuse(&mut w, STATUS_BAD_REQUEST);
            }
            Err(e) => return Err(e),
        };
        if request.x.len() != bank.inputs() {
            eprintln!(
                "{peer:?}: input width {} (bank takes {})",
                request.x.len(),
                bank.inputs()
            );
            return refuse(&mut w, STATUS_BAD_REQUEST);
        }
        let t = Instant::now();
        match bank.run(&request.keys, &request.x, shards) {
            Ok((ys, stats)) => {
                knowledge_bank::write_response(&mut w, STATUS_OK, &ys)?;
                w.flush()?;
                eprintln!(
                    "{peer:?}: {} regions ({}), {} neurons, {} loaded, in {:.2}s",
                    stats.regions,
                    request.keys.join(","),
                    stats.neurons,
                    stats.loads,
                    t.elapsed().as_secs_f32()
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("{peer:?}: {e}");
                return refuse(&mut w, STATUS_UNKNOWN_REGION);
            }
            Err(e) => {
                eprintln!("{peer:?}: run failed: {e}");
                return refuse(&mut w, STATUS_RUN_FAILED);
            }
        }
    }
}

fn listen(addr: &str) -> Result<TcpListener, ExitCode> {
    TcpListener::bind(addr).map_err(|e| {
        eprintln!("bind {addr}: {e}");
        ExitCode::from(2)
    })
}

fn run_bank(a: &[String]) -> ExitCode {
    let preload = a.iter().any(|s| s == "--preload");
    let a: Vec<&String> = a.iter().filter(|s| *s != "--preload").collect();
    if a.len() < 4 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let shards: usize = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let budget = match a.get(5).map(|s| s.parse::<u64>()) {
        None | Some(Ok(0)) => None,
        Some(Ok(mib)) => Some(mib << 20),
        Some(Err(_)) => {
            eprintln!("invalid budget-mib\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let bank = match RegionBank::open(Path::new(a[2]), budget) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            eprintln!("open bank: {e}");
            return ExitCode::from(2);
        }
    };
    if preload {
        let t = Instant::now();
        match bank.preload() {
            Ok(n) => eprintln!(
                "preloaded {n} regions ({} MiB) in {:.1}s",
                bank.resident_bytes() >> 20,
                t.elapsed().as_secs_f32()
            ),
            Err(e) => {
                eprintln!("preload: {e}");
                return ExitCode::from(2);
            }
        }
    }
    let listener = match listen(a[3]) {
        Ok(l) => l,
        Err(code) => return code,
    };
    eprintln!(
        "serving knowledge bank {} on {} ({} regions, {} -> {}, budget {})",
        bank.name(),
        a[3],
        bank.len(),
        bank.inputs(),
        bank.outputs(),
        budget.map_or("none".to_string(), |b| format!("{} MiB", b >> 20))
    );
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let bank = Arc::clone(&bank);
                std::thread::spawn(move || {
                    if let Err(e) = serve_bank(bank, s, shards) {
                        eprintln!("connection error: {e}");
                    }
                });
            }
            Err(e) => eprintln!("accept: {e}"),
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().collect();
    if a.len() == 2 && matches!(a[1].as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if a.get(1).map(String::as_str) == Some("--bank") {
        return run_bank(&a);
    }
    if a.len() < 3 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let shards: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let region = match FfnRegion::load(Path::new(&a[1])) {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("load mesh: {e}");
            return ExitCode::from(2);
        }
    };
    let listener = match listen(&a[2]) {
        Ok(l) => l,
        Err(code) => return code,
    };
    eprintln!(
        "serving knowledge region on {} ({} -> {})",
        a[2],
        region.inputs(),
        region.outputs()
    );
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let region = Arc::clone(&region);
                std::thread::spawn(move || {
                    if let Err(e) = serve(region, s, shards) {
                        eprintln!("connection error: {e}");
                    }
                });
            }
            Err(e) => eprintln!("accept: {e}"),
        }
    }
    ExitCode::SUCCESS
}
