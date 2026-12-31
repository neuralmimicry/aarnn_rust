// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! T0/T1: the distributed chemistry service against the whole grid.
//!
//! ```text
//! chem-bench [--workers 1,2,3,4] [--frames 40] [--h-mm 0.25] [--dt 0.02]
//!            [--tiles-per-worker 2] [--remote ADDR ...]
//! ```
//! Spawns local `chem-worker` processes (or uses --remote workers), runs a
//! sealed fly chamber with two moving CO2 and water sources and an
//! evaporating drop, and checks that every configuration ends with the same
//! state hash as the whole grid in one process (T0). It reports pace, query
//! latency and exchanged bytes per configuration (T1). Then two worlds share
//! the workers: one has a tile moved mid-run, the other loses a worker and
//! recovers, and both must end with the same hash again. One JSON object per
//! line on stdout.

use aarnn_chem::geometry::{GridSpec, IDENTITY, Primitive, Shape, rot_z};
use aarnn_chem::scenery::{Boundary, Scenery, SpeciesSpec, SurfaceSpec, WorldSpec};
use aarnn_chem::species::{GAS_CONSTANT, SpeciesTable, water_saturation_pressure};
use aarnn_chem::transport::{Emitter, FrameInput, World};
use aarnn_chem_service::coordinator::Coordinator;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

const T: f64 = 298.15;
const P: f64 = 101_325.0;

/// A sealed cylindrical chamber like the fly pair arena (real units: 6 mm
/// radius, 4.5 mm high), with a drop of water on the floor.
fn chamber_spec(h: f64) -> WorldSpec {
    let table = SpeciesTable::bundled();
    let r = 6e-3;
    let height = 4.5e-3;
    let wall = 1e-3;
    let margin = 2.0 * h;
    let size = 2.0 * (r + wall) + 2.0 * margin;
    let n = (size / h).ceil() as usize;
    let nz = ((height + 2.0 * wall + 2.0 * margin) / h).ceil() as usize;
    let c = [size / 2.0, size / 2.0, margin + wall];
    let mut prims = vec![Primitive::new(
        "floor",
        [0.0, 0.0, c[2]],
        IDENTITY,
        Shape::Plane,
    )];
    for k in 0..40 {
        let a = 2.0 * std::f64::consts::PI * k as f64 / 40.0;
        prims.push(Primitive::new(
            &format!("wall{k}"),
            [
                c[0] + (r + wall / 2.0) * a.cos(),
                c[1] + (r + wall / 2.0) * a.sin(),
                c[2] + height / 2.0,
            ],
            rot_z(a),
            Shape::Box {
                half: [
                    wall / 2.0,
                    2.0 * std::f64::consts::PI * (r + wall) / 40.0 * 0.6,
                    height / 2.0,
                ],
            },
        ));
    }
    prims.push(Primitive::new(
        "lid",
        [c[0], c[1], c[2] + height + wall / 2.0],
        IDENTITY,
        Shape::Cylinder {
            radius: r + wall,
            half_height: wall / 2.0,
        },
    ));
    prims.push(Primitive::new(
        "drop",
        [c[0] + 2e-3, c[1] + 1e-3, c[2]],
        IDENTITY,
        Shape::Ellipsoid {
            radii: [0.9e-3, 0.9e-3, 0.6e-3],
        },
    ));
    let res = |id: &str| table.resolve(id, T, P).expect("species");
    let co2 = res("co2");
    let h2o = res("h2o");
    let cva = res("cva");
    // Scenario: 420 ppm CO2 and 50 % relative humidity at the start.
    let air = P / (GAS_CONSTANT * T);
    let c_sat = water_saturation_pressure(T) / (GAS_CONSTANT * T);
    WorldSpec {
        grid: GridSpec {
            origin: [0.0; 3],
            h,
            dims: [n, n, nz],
        },
        primitives: prims,
        species: vec![
            SpeciesSpec {
                id: "co2".into(),
                diffusivity_m2_s: co2.diffusivity_m2_s,
                ambient_mol_m3: 420e-6 * air,
                initial_mol_m3: 420e-6 * air,
                provenance: co2.diffusivity_provenance.label(),
            },
            SpeciesSpec {
                id: "h2o".into(),
                diffusivity_m2_s: h2o.diffusivity_m2_s,
                ambient_mol_m3: 0.5 * c_sat,
                initial_mol_m3: 0.5 * c_sat,
                provenance: h2o.diffusivity_provenance.label(),
            },
            SpeciesSpec {
                id: "cva".into(),
                diffusivity_m2_s: cva.diffusivity_m2_s,
                ambient_mol_m3: 0.0,
                initial_mol_m3: 0.0,
                provenance: cva.diffusivity_provenance.label(),
            },
        ],
        boundary: Boundary::Open,
        surfaces: vec![SurfaceSpec {
            primitive: "drop".into(),
            species: "h2o".into(),
            c_eq_mol_m3: c_sat,
            provenance: "saturation over pure water (Wagner & Pruss 1993)".into(),
        }],
        small_surfaces: vec![],
        domain_seeds: vec![[c[0], c[1], c[2] + height / 2.0]],
        temperature_k: T,
        pressure_pa: P,
    }
}

fn frame_input(spec: &WorldSpec, f: usize) -> FrameInput {
    let n = spec.grid.dims[0] as f64 * spec.grid.h;
    let c = [n / 2.0, n / 2.0];
    let z = spec.domain_seeds[0][2] - 1.5e-3;
    let a = f as f64 * 0.07;
    let fly = |phase: f64, rad: f64| {
        [
            c[0] + rad * (a + phase).cos(),
            c[1] + rad * (a + phase).sin(),
            z,
        ]
    };
    let m = fly(0.0, 3e-3);
    let fe = fly(2.5, 2.2e-3);
    // CO2 3.23 ul/h and water 61.7 ug/h per fly (Lighton & Schilman 2007,
    // doi:10.1371/journal.pone.0001267); cVA as a test source only.
    let co2 = 3.23e-9 / 0.022_414 / 3600.0;
    let water = 61.7e-9 / 18.015e-3 / 3600.0;
    FrameInput {
        wind: [0.0; 3],
        emitters: vec![
            Emitter {
                species: 0,
                pos: m,
                rate_mol_s: co2,
            },
            Emitter {
                species: 0,
                pos: fe,
                rate_mol_s: co2,
            },
            Emitter {
                species: 1,
                pos: m,
                rate_mol_s: water,
            },
            Emitter {
                species: 1,
                pos: fe,
                rate_mol_s: water,
            },
            Emitter {
                species: 2,
                pos: m,
                rate_mol_s: 1e-15,
            },
        ],
    }
}

fn worker_binary() -> std::path::PathBuf {
    let me = std::env::current_exe().expect("current exe");
    me.with_file_name(format!("chem-worker{}", std::env::consts::EXE_SUFFIX))
}

/// A local worker, stopped when dropped, also when the bench fails.
struct LocalWorker(Child);

impl Drop for LocalWorker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_worker() -> (LocalWorker, String) {
    let mut child = Command::new(worker_binary())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn chem-worker");
    let out = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(out)
        .read_line(&mut line)
        .expect("worker line");
    let addr = line
        .trim()
        .strip_prefix("listening ")
        .expect("listening line")
        .to_string();
    (LocalWorker(child), addr)
}

struct Args {
    workers: Vec<usize>,
    frames: usize,
    h: f64,
    dt: f64,
    tiles_per_worker: usize,
    remote: Vec<String>,
}

fn parse() -> Args {
    let mut a = Args {
        workers: vec![1, 2, 3, 4],
        frames: 40,
        h: 0.25e-3,
        dt: 0.02,
        tiles_per_worker: 2,
        remote: vec![],
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let v = it.next();
        match x.as_str() {
            "--workers" => {
                a.workers = v
                    .unwrap()
                    .split(',')
                    .filter_map(|s| s.parse().ok())
                    .collect()
            }
            "--frames" => a.frames = v.unwrap().parse().unwrap(),
            "--h-mm" => a.h = v.unwrap().parse::<f64>().unwrap() * 1e-3,
            "--dt" => a.dt = v.unwrap().parse().unwrap(),
            "--tiles-per-worker" => a.tiles_per_worker = v.unwrap().parse().unwrap(),
            "--remote" => a.remote.push(v.unwrap()),
            o => panic!("unknown argument {o}"),
        }
    }
    a
}

#[tokio::main]
async fn main() {
    let args = parse();
    let spec = chamber_spec(args.h);
    let sc = Arc::new(Scenery::build(spec.clone()).expect("scenery"));
    let mut whole = World::new(sc.clone());
    let t0 = Instant::now();
    let mut substeps = 0u64;
    for f in 0..args.frames {
        substeps += whole.step(args.dt, &frame_input(&spec, f)).substeps as u64;
    }
    let ref_wall = t0.elapsed().as_secs_f64();
    let reference = whole.hash();
    println!(
        "{}",
        serde_json::json!({
            "test": "reference", "cells": sc.grid().cells(), "active_cells": sc.active_cells(),
            "components": sc.components, "frames": args.frames, "dt": args.dt, "substeps": substeps,
            "wall_s": ref_wall, "pace": args.frames as f64 * args.dt / ref_wall,
            "hash": format!("{reference:016x}"),
        })
    );
    let mut failures = 0;
    for &n in &args.workers {
        let mut children = Vec::new();
        let mut addrs = args.remote.clone();
        while addrs.len() < n {
            let (c, a) = spawn_worker();
            children.push(c);
            addrs.push(a);
        }
        addrs.truncate(n);
        for adaptive in [false, true] {
            let mut c =
                Coordinator::new(spec.clone(), &addrs, [n * args.tiles_per_worker, 1, 1], 1)
                    .await
                    .expect("coordinator");
            c.adaptive_halo = adaptive;
            let t0 = Instant::now();
            let mut q = Vec::new();
            for f in 0..args.frames {
                c.gate(args.dt, &frame_input(&spec, f)).await.expect("gate");
                let p = frame_input(&spec, f).emitters[0].pos;
                let tq = Instant::now();
                c.query(&[[p[0] + 4e-4, p[1], p[2] + 2e-4]])
                    .await
                    .expect("query");
                q.push(tq.elapsed().as_secs_f64());
            }
            let wall = t0.elapsed().as_secs_f64();
            let h = c.hash().await.expect("hash");
            c.release().await;
            q.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let ok = h == reference;
            failures += (!ok) as usize;
            println!(
                "{}",
                serde_json::json!({
                    "test": "t1", "workers": n, "tiles": c.tiles.len(), "adaptive_halo": adaptive,
                    "halo": c.halo, "wall_s": wall, "pace": args.frames as f64 * args.dt / wall,
                    "speedup_vs_whole": ref_wall / wall,
                    "query_p50_s": q[q.len() / 2], "query_max_s": q[q.len() - 1],
                    "halo_bytes": c.metrics.halo_bytes, "hash": format!("{h:016x}"), "t0_identical": ok,
                })
            );
        }
        if n >= 2 {
            // Handoff: move a tile mid-run. A second world runs on the same
            // workers meanwhile; it then loses a worker and recovers.
            let mut c =
                Coordinator::new(spec.clone(), &addrs, [n * args.tiles_per_worker, 1, 1], 2)
                    .await
                    .expect("coordinator");
            let half = args.frames / 2;
            for f in 0..half {
                c.gate(args.dt, &frame_input(&spec, f)).await.expect("gate");
            }
            let mut c2 =
                Coordinator::new(spec.clone(), &addrs, [n * args.tiles_per_worker, 1, 1], 2)
                    .await
                    .expect("coordinator");
            // No checkpoint after the first one, so that recovery has frames
            // to replay.
            c2.checkpoint.cost_s = f64::INFINITY;
            for f in 0..half {
                c2.gate(args.dt, &frame_input(&spec, f))
                    .await
                    .expect("gate");
            }
            let to = (c.tiles[0].worker + 1) % n;
            c.move_tile(0, to).await.expect("move");
            for f in half..args.frames {
                c.gate(args.dt, &frame_input(&spec, f)).await.expect("gate");
            }
            let moved = c.hash().await.expect("hash");
            c.release().await;
            let mut killed = false;
            if !children.is_empty() {
                // The first spawned worker follows any --remote ones.
                let lost_addr = addrs[args.remote.len().min(n - 1)].clone();
                drop(children.remove(0));
                let lost = c2
                    .workers
                    .iter()
                    .position(|w| w.addr == lost_addr)
                    .unwrap_or(0);
                c2.lose_worker(lost);
                killed = true;
            }
            let t_rec = Instant::now();
            let replayed = c2.checkpoint.journal.len();
            c2.recover().await.expect("recover");
            let rec_s = t_rec.elapsed().as_secs_f64();
            for f in half..args.frames {
                c2.gate(args.dt, &frame_input(&spec, f))
                    .await
                    .expect("gate");
            }
            let recovered = c2.hash().await.expect("hash");
            c2.release().await;
            let ok = moved == reference && recovered == reference;
            failures += (!ok) as usize;
            println!(
                "{}",
                serde_json::json!({
                    "test": "handoff", "workers": n, "moved_identical": moved == reference,
                    "worker_killed": killed, "recover_s": rec_s, "replayed_frames": replayed,
                    "recovered_identical": recovered == reference,
                })
            );
        }
    }
    if failures > 0 {
        eprintln!("chem-bench: {failures} configuration(s) differ from the whole grid");
        std::process::exit(1);
    }
}
