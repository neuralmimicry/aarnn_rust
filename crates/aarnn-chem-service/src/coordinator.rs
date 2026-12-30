// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The chemistry coordinator: tiles, rounds, the merged view, checkpoints,
//! recovery and moves.

use crate::metrics::Metrics;
use crate::pb::chem_coordinator_server::{ChemCoordinator, ChemCoordinatorServer};
use crate::pb::chem_worker_client::ChemWorkerClient;
use crate::pb::*;
use crate::placement::{WorkerMeasure, assign, choose_halo};
use crate::{MAX_MESSAGE, box_to_pb, bytes_to_f64s, f64s_to_bytes};
use aarnn_chem::geometry::{Box3, Vec3};
use aarnn_chem::scenery::{Scenery, WorldSpec};
use aarnn_chem::transport::{
    Field, FrameInput, Model, StepReport, band_cells_of, deposit_weights, halo_cells_of, hash_with,
    plan_frame, split_box,
};
use futures_util::future::try_join_all;
use std::collections::BTreeMap;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::Instant;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

#[derive(Clone, Debug)]
pub struct TileAssign {
    pub id: u64,
    pub interior: Box3,
    pub worker: usize,
    pub epoch: u64,
    halo_cells: Vec<[usize; 3]>,
    band_cells: Vec<[usize; 3]>,
}

pub struct WorkerConn {
    pub addr: String,
    client: ChemWorkerClient<Channel>,
    pub measure: WorkerMeasure,
    pub alive: bool,
    frame_compute: f64,
    frame_cells: u64,
    frame_rtt: Vec<f64>,
}

/// A checkpoint: every tile's interior at a frame boundary, plus the frames
/// since, so a lost worker's tiles can be rebuilt exactly.
#[derive(Clone, Debug, Default)]
pub struct Checkpoint {
    pub frame: u64,
    pub time_s: f64,
    pub hash: u64,
    /// Interior values per tile id.
    pub states: BTreeMap<u64, Vec<f64>>,
    /// (dt, input) of every frame after the checkpoint.
    pub journal: Vec<(f64, FrameInput)>,
    /// Wall seconds the journal's frames took (the replay cost).
    pub journal_wall_s: f64,
    /// Wall seconds the checkpoint took to gather (its cost).
    pub cost_s: f64,
}

pub struct Coordinator {
    /// Drawn at random: names this world on workers that serve several.
    world_id: u64,
    pub spec_json: String,
    pub scenery: Arc<Scenery>,
    pub model: Arc<Model>,
    /// The merged view's store: tile bands after every round, whole
    /// interiors after a gather.
    pub mirror: Field,
    pub tiles: Vec<TileAssign>,
    pub workers: Vec<WorkerConn>,
    pub halo: usize,
    pub time_s: f64,
    pub frame: u64,
    pub metrics: Metrics,
    pub checkpoint: Checkpoint,
    /// Retune the halo from measurements after each frame.
    pub adaptive_halo: bool,
}

fn st(e: impl std::fmt::Display) -> Status {
    Status::internal(e.to_string())
}

pub async fn connect(addr: &str) -> Result<ChemWorkerClient<Channel>, String> {
    let url = if addr.starts_with("http") {
        addr.to_string()
    } else {
        format!("http://{addr}")
    };
    let ch = Channel::from_shared(url)
        .map_err(|e| e.to_string())?
        .connect()
        .await
        .map_err(|e| format!("{addr}: {e}"))?;
    Ok(ChemWorkerClient::new(ch)
        .max_decoding_message_size(MAX_MESSAGE)
        .max_encoding_message_size(MAX_MESSAGE))
}

impl Coordinator {
    /// Splits the active box into `counts` tiles and loads them on the
    /// workers (equal speeds until measured).
    pub async fn new(
        spec: WorldSpec,
        worker_addrs: &[String],
        counts: [usize; 3],
        halo: usize,
    ) -> Result<Self, String> {
        if worker_addrs.is_empty() {
            return Err("no workers".into());
        }
        let spec_json = serde_json::to_string(&spec).map_err(|e| e.to_string())?;
        let scenery = Arc::new(Scenery::build(spec).map_err(|e| e.to_string())?);
        let model = Arc::new(Model::new(&scenery));
        let mut workers = Vec::new();
        for a in worker_addrs {
            workers.push(WorkerConn {
                addr: a.clone(),
                client: connect(a).await?,
                measure: WorkerMeasure::default(),
                alive: true,
                frame_compute: 0.0,
                frame_cells: 0,
                frame_rtt: Vec::new(),
            });
        }
        let interiors = split_box(scenery.active_box(), counts);
        let cells: Vec<usize> = interiors.iter().map(|b| b.cells()).collect();
        let owner = assign(&cells, &vec![None; workers.len()]);
        let halo = halo.max(1);
        let g = scenery.grid().clone();
        let tiles = interiors
            .iter()
            .enumerate()
            .map(|(i, b)| TileAssign {
                id: i as u64 + 1,
                interior: *b,
                worker: owner[i],
                epoch: 1,
                halo_cells: halo_cells_of(*b, halo, &g),
                band_cells: band_cells_of(*b, halo, &g),
            })
            .collect();
        let mirror = Field::new(&scenery, g.full_box());
        let mut c = Coordinator {
            world_id: std::hash::RandomState::new().hash_one(std::process::id()),
            spec_json,
            scenery,
            model,
            mirror,
            tiles,
            workers,
            halo,
            time_s: 0.0,
            frame: 0,
            metrics: Metrics::default(),
            checkpoint: Checkpoint::default(),
            adaptive_halo: false,
        };
        for i in 0..c.tiles.len() {
            c.load_tile(i, None).await?;
        }
        c.take_checkpoint().await?;
        Ok(c)
    }

    async fn load_tile(&mut self, i: usize, state: Option<Vec<f64>>) -> Result<(), String> {
        let t = self.tiles[i].clone();
        let mut client = self.workers[t.worker].client.clone();
        client
            .load_tile(LoadTileRequest {
                world_id: self.world_id,
                tile_id: t.id,
                world_json: self.spec_json.clone(),
                interior: Some(box_to_pb(t.interior)),
                halo: self.halo as u32,
                state: state.map(|v| f64s_to_bytes(&v)).unwrap_or_default(),
                epoch: t.epoch,
            })
            .await
            .map_err(|e| format!("load tile {} on {}: {e}", t.id, self.workers[t.worker].addr))?;
        Ok(())
    }

    fn write_mirror(&mut self, cells: &[[usize; 3]], v: &[f64]) -> Result<(), String> {
        let ns = self.mirror.ns;
        if v.len() != cells.len() * ns {
            return Err("value count mismatch".into());
        }
        for s in 0..ns {
            for (k, c) in cells.iter().enumerate() {
                self.mirror.set(s, *c, v[s * cells.len() + k]);
            }
        }
        Ok(())
    }

    fn read_mirror(&self, cells: &[[usize; 3]]) -> Vec<f64> {
        let ns = self.mirror.ns;
        let mut out = Vec::with_capacity(cells.len() * ns);
        for s in 0..ns {
            for c in cells {
                out.push(self.mirror.get(s, *c));
            }
        }
        out
    }

    /// One frame: plan, rounds of up to `halo` substeps, bands into the
    /// merged view.
    pub async fn gate(&mut self, dt: f64, input: &FrameInput) -> Result<StepReport, String> {
        let wall = Instant::now();
        let plan = plan_frame(&self.scenery, &self.model, dt, input);
        let plan_json = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
        self.frame += 1;
        for w in &mut self.workers {
            w.frame_compute = 0.0;
            w.frame_cells = 0;
            w.frame_rtt.clear();
        }
        let mut left = plan.substeps as usize;
        let mut first = true;
        while left > 0 {
            let k = left.min(self.halo);
            self.round(k, if first { Some(&plan_json) } else { None })
                .await?;
            first = false;
            left -= k;
        }
        self.time_s += dt;
        for w in &mut self.workers {
            if w.frame_cells > 0 {
                w.measure.cell_seconds = Some(w.frame_compute / w.frame_cells as f64);
            }
            if !w.frame_rtt.is_empty() {
                w.measure.rtt_seconds =
                    Some(w.frame_rtt.iter().sum::<f64>() / w.frame_rtt.len() as f64);
            }
        }
        let wall_s = wall.elapsed().as_secs_f64();
        self.metrics.frame(dt, wall_s, plan.substeps);
        self.checkpoint.journal.push((dt, input.clone()));
        self.checkpoint.journal_wall_s += wall_s;
        // Checkpoint when replaying the journal would cost more than taking
        // a checkpoint did.
        if self.checkpoint.journal_wall_s > self.checkpoint.cost_s {
            self.take_checkpoint().await?;
        }
        if self.adaptive_halo {
            self.retune_halo().await?;
        }
        Ok(StepReport {
            substeps: plan.substeps,
            dt: plan.dt,
            dropped_emitters: plan.dropped_emitters,
        })
    }

    async fn round(&mut self, k: usize, plan_json: Option<&str>) -> Result<(), String> {
        let mut calls = Vec::with_capacity(self.tiles.len());
        let mut halo_bytes = 0u64;
        for t in &self.tiles {
            let halo_values = f64s_to_bytes(&self.read_mirror(&t.halo_cells));
            halo_bytes += halo_values.len() as u64;
            let req = AdvanceRequest {
                world_id: self.world_id,
                tile_id: t.id,
                epoch: t.epoch,
                plan: plan_json.map(|p| Plan {
                    plan_json: p.to_string(),
                }),
                substeps: k as u32,
                halo_values,
                frame: self.frame,
            };
            let mut client = self.workers[t.worker].client.clone();
            let w = t.worker;
            let id = t.id;
            calls.push(async move {
                let t0 = Instant::now();
                let r = client
                    .advance(req)
                    .await
                    .map_err(|e| format!("tile {id}: {e}"))?
                    .into_inner();
                Ok::<_, String>((w, t0.elapsed().as_secs_f64(), r))
            });
        }
        let replies = try_join_all(calls).await?;
        for (i, (w, wall, r)) in replies.into_iter().enumerate() {
            let v = bytes_to_f64s(&r.band_values)?;
            halo_bytes += r.band_values.len() as u64;
            let cells = self.tiles[i].band_cells.clone();
            self.write_mirror(&cells, &v)?;
            let wc = &mut self.workers[w];
            wc.frame_compute += r.compute_seconds;
            wc.frame_cells += r.cells_updated;
            wc.frame_rtt.push((wall - r.compute_seconds).max(0.0));
            self.metrics.tile_step(r.compute_seconds);
        }
        self.metrics.halo_bytes += halo_bytes;
        Ok(())
    }

    /// Copies every tile's interior into the merged view.
    pub async fn gather(&mut self) -> Result<BTreeMap<u64, Vec<f64>>, String> {
        let mut calls = Vec::new();
        for t in &self.tiles {
            let mut client = self.workers[t.worker].client.clone();
            let id = t.id;
            let world_id = self.world_id;
            calls.push(async move {
                client
                    .snapshot(SnapshotRequest {
                        world_id,
                        tile_id: id,
                    })
                    .await
                    .map(|r| (id, r.into_inner()))
                    .map_err(|e| format!("snapshot tile {id}: {e}"))
            });
        }
        let snaps = try_join_all(calls).await?;
        let mut states = BTreeMap::new();
        for (i, (id, s)) in snaps.into_iter().enumerate() {
            let v = bytes_to_f64s(&s.interior_values)?;
            let cells: Vec<[usize; 3]> = self.tiles[i].interior.iter().collect();
            self.write_mirror(&cells, &v)?;
            states.insert(id, v);
        }
        Ok(states)
    }

    /// Hash of the whole simulated state (gathers first).
    pub async fn hash(&mut self) -> Result<u64, String> {
        self.gather().await?;
        Ok(hash_with(&self.scenery, |s, c| self.mirror.get(s, c)))
    }

    pub async fn take_checkpoint(&mut self) -> Result<(), String> {
        let t0 = Instant::now();
        let states = self.gather().await?;
        let hash = hash_with(&self.scenery, |s, c| self.mirror.get(s, c));
        self.checkpoint = Checkpoint {
            frame: self.frame,
            time_s: self.time_s,
            hash,
            states,
            journal: Vec::new(),
            journal_wall_s: 0.0,
            cost_s: t0.elapsed().as_secs_f64(),
        };
        self.metrics.checkpoint_at = Some(Instant::now());
        Ok(())
    }

    /// Rebuilds every tile from the checkpoint on the live workers and
    /// replays the journal: the state after equals the state before the
    /// failure, bit for bit.
    pub async fn recover(&mut self) -> Result<(), String> {
        let live: Vec<usize> = (0..self.workers.len())
            .filter(|w| self.workers[*w].alive)
            .collect();
        if live.is_empty() {
            return Err("no live workers".into());
        }
        let cells: Vec<usize> = self.tiles.iter().map(|t| t.interior.cells()).collect();
        let speeds: Vec<Option<f64>> = live
            .iter()
            .map(|w| self.workers[*w].measure.cell_seconds.map(|c| 1.0 / c))
            .collect();
        let owner = assign(&cells, &speeds);
        let cp = self.checkpoint.clone();
        self.mirror = Field::new(&self.scenery, self.scenery.grid().full_box());
        for i in 0..self.tiles.len() {
            self.tiles[i].worker = live[owner[i]];
            self.tiles[i].epoch += 1;
            let state = cp
                .states
                .get(&self.tiles[i].id)
                .cloned()
                .ok_or("checkpoint misses a tile")?;
            let cells: Vec<[usize; 3]> = self.tiles[i].interior.iter().collect();
            self.write_mirror(&cells, &state)?;
            self.load_tile(i, Some(state)).await?;
        }
        self.frame = cp.frame;
        self.time_s = cp.time_s;
        self.checkpoint = Checkpoint {
            frame: cp.frame,
            time_s: cp.time_s,
            hash: cp.hash,
            states: cp.states.clone(),
            journal: Vec::new(),
            journal_wall_s: 0.0,
            cost_s: cp.cost_s,
        };
        let adaptive = self.adaptive_halo;
        self.adaptive_halo = false;
        for (dt, input) in cp.journal {
            self.gate(dt, &input).await?;
        }
        self.adaptive_halo = adaptive;
        self.metrics.recoveries += 1;
        Ok(())
    }

    /// Releases this world's tiles on every live worker. A coordinator that
    /// stops without this leaves them there until the worker restarts.
    pub async fn release(&self) {
        for w in self.workers.iter().filter(|w| w.alive) {
            let _ = w
                .client
                .clone()
                .drop_world(DropWorldRequest {
                    world_id: self.world_id,
                })
                .await;
        }
    }

    /// Marks a worker lost (its tiles are rebuilt by `recover`).
    pub fn lose_worker(&mut self, w: usize) {
        if let Some(x) = self.workers.get_mut(w) {
            x.alive = false;
        }
    }

    /// Adds a worker; it gets tiles at the next rebalance.
    pub async fn add_worker(&mut self, addr: &str) -> Result<usize, String> {
        self.workers.push(WorkerConn {
            addr: addr.to_string(),
            client: connect(addr).await?,
            measure: WorkerMeasure::default(),
            alive: true,
            frame_compute: 0.0,
            frame_cells: 0,
            frame_rtt: Vec::new(),
        });
        Ok(self.workers.len() - 1)
    }

    /// Moves a tile to another worker between frames (snapshot, load with a
    /// new epoch, drop the old copy).
    pub async fn move_tile(&mut self, i: usize, to: usize) -> Result<(), String> {
        let t = self.tiles[i].clone();
        if t.worker == to {
            return Ok(());
        }
        let mut from = self.workers[t.worker].client.clone();
        let s = from
            .snapshot(SnapshotRequest {
                world_id: self.world_id,
                tile_id: t.id,
            })
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        let v = bytes_to_f64s(&s.interior_values)?;
        let cells: Vec<[usize; 3]> = t.interior.iter().collect();
        self.write_mirror(&cells, &v)?;
        self.tiles[i].worker = to;
        self.tiles[i].epoch += 1;
        self.load_tile(i, Some(v)).await?;
        let _ = from
            .drop_tile(DropTileRequest {
                world_id: self.world_id,
                tile_id: t.id,
            })
            .await;
        self.metrics.moves += 1;
        Ok(())
    }

    /// Re-assigns tiles by measured speed and moves those whose owner
    /// changed. Returns the number of moves.
    pub async fn rebalance(&mut self) -> Result<usize, String> {
        let live: Vec<usize> = (0..self.workers.len())
            .filter(|w| self.workers[*w].alive)
            .collect();
        let cells: Vec<usize> = self.tiles.iter().map(|t| t.interior.cells()).collect();
        let speeds: Vec<Option<f64>> = live
            .iter()
            .map(|w| self.workers[*w].measure.cell_seconds.map(|c| 1.0 / c))
            .collect();
        let owner = assign(&cells, &speeds);
        let mut moves = 0;
        for i in 0..self.tiles.len() {
            let to = live[owner[i]];
            if self.tiles[i].worker != to {
                self.move_tile(i, to).await?;
                moves += 1;
            }
        }
        Ok(moves)
    }

    /// Picks the halo width from measured RTT and compute; reloads the
    /// tiles when it changes.
    pub async fn retune_halo(&mut self) -> Result<bool, String> {
        let g = self.scenery.grid().clone();
        let mut per_worker: Vec<Vec<Box3>> = vec![Vec::new(); self.workers.len()];
        for t in &self.tiles {
            per_worker[t.worker].push(t.interior);
        }
        let measures: Vec<WorkerMeasure> = self.workers.iter().map(|w| w.measure.clone()).collect();
        let k_max = self
            .tiles
            .iter()
            .flat_map(|t| t.interior.dims())
            .min()
            .unwrap_or(1);
        let k = choose_halo(&per_worker, &measures, &g, k_max);
        if k == self.halo {
            return Ok(false);
        }
        let states = self.gather().await?;
        self.halo = k;
        for i in 0..self.tiles.len() {
            let b = self.tiles[i].interior;
            self.tiles[i].halo_cells = halo_cells_of(b, k, &g);
            self.tiles[i].band_cells = band_cells_of(b, k, &g);
            self.tiles[i].epoch += 1;
            let s = states.get(&self.tiles[i].id).cloned();
            self.load_tile(i, s).await?;
        }
        Ok(true)
    }

    fn owner_of(&self, c: [usize; 3]) -> Option<usize> {
        self.tiles.iter().position(|t| t.interior.contains(c))
    }

    /// The merged query view: each point's trilinear sample, with the cells
    /// read from their owners. None for points outside the simulated fluid.
    pub async fn query(&mut self, points: &[Vec3]) -> Result<Vec<Option<Vec<f64>>>, String> {
        let t0 = Instant::now();
        let g = self.scenery.grid().clone();
        let ns = self.scenery.species_count();
        let weights: Vec<Option<Vec<(usize, f64)>>> = points
            .iter()
            .map(|p| deposit_weights(&self.scenery, *p))
            .collect();
        let mut by_tile: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for w in weights.iter().flatten() {
            for (cell, _) in w {
                if let Some(t) = self.owner_of(g.coords(*cell)) {
                    let v = by_tile.entry(t).or_default();
                    if !v.contains(cell) {
                        v.push(*cell);
                    }
                }
            }
        }
        let mut values: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
        let mut calls = Vec::new();
        for (t, cells) in &by_tile {
            let mut client = self.workers[self.tiles[*t].worker].client.clone();
            let id = self.tiles[*t].id;
            let world_id = self.world_id;
            let cells = cells.clone();
            calls.push(async move {
                let r = client
                    .sample(SampleRequest {
                        world_id,
                        tile_id: id,
                        cells: cells.iter().map(|c| *c as u64).collect(),
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .into_inner();
                Ok::<_, String>((cells, bytes_to_f64s(&r.values)?))
            });
        }
        for (cells, v) in try_join_all(calls).await? {
            let n = cells.len();
            for (k, c) in cells.iter().enumerate() {
                values.insert(*c, (0..ns).map(|s| v[s * n + k]).collect());
            }
        }
        let out = weights
            .into_iter()
            .map(|w| {
                w.map(|w| {
                    let mut acc = vec![0.0; ns];
                    for (cell, wt) in w {
                        let v = values.get(&cell).cloned().unwrap_or_else(|| {
                            (0..ns)
                                .map(|s| self.mirror.get(s, g.coords(cell)))
                                .collect()
                        });
                        for s in 0..ns {
                            acc[s] += wt * v[s];
                        }
                    }
                    acc
                })
            })
            .collect();
        self.metrics.query(t0.elapsed().as_secs_f64());
        Ok(out)
    }

    pub fn tile_map_json(&self) -> String {
        serde_json::json!({
            "halo": self.halo,
            "frame": self.frame,
            "time_s": self.time_s,
            "workers": self.workers.iter().map(|w| serde_json::json!({
                "addr": w.addr, "alive": w.alive,
                "cell_seconds": w.measure.cell_seconds, "rtt_seconds": w.measure.rtt_seconds,
            })).collect::<Vec<_>>(),
            "tiles": self.tiles.iter().map(|t| serde_json::json!({
                "id": t.id, "lo": t.interior.lo, "hi": t.interior.hi,
                "worker": t.worker, "epoch": t.epoch,
            })).collect::<Vec<_>>(),
        })
        .to_string()
    }

    pub fn metrics_text(&self) -> String {
        let loads: Vec<(String, f64)> = self
            .workers
            .iter()
            .map(|w| {
                (
                    w.addr.clone(),
                    w.measure.cell_seconds.unwrap_or(0.0)
                        * self
                            .tiles
                            .iter()
                            .filter(|t| self.workers[t.worker].addr == w.addr)
                            .map(|t| t.interior.cells() as f64)
                            .sum::<f64>(),
                )
            })
            .collect();
        self.metrics.render(&loads, self.tiles.len(), self.halo)
    }
}

/// The coordinator as a gRPC service.
pub struct CoordinatorService {
    pub inner: Arc<tokio::sync::Mutex<Coordinator>>,
}

impl CoordinatorService {
    pub fn server(self) -> ChemCoordinatorServer<CoordinatorService> {
        ChemCoordinatorServer::new(self)
            .max_decoding_message_size(MAX_MESSAGE)
            .max_encoding_message_size(MAX_MESSAGE)
    }
}

#[tonic::async_trait]
impl ChemCoordinator for CoordinatorService {
    async fn join(&self, req: Request<JoinRequest>) -> Result<Response<JoinReply>, Status> {
        let r = req.into_inner();
        let mut c = self.inner.lock().await;
        let w = c.add_worker(&r.worker_address).await.map_err(st)?;
        c.rebalance().await.map_err(st)?;
        Ok(Response::new(JoinReply {
            worker_id: w as u64,
        }))
    }

    async fn gate(&self, req: Request<GateRequest>) -> Result<Response<GateReply>, Status> {
        let r = req.into_inner();
        let input: FrameInput = if r.input_json.is_empty() {
            FrameInput::default()
        } else {
            serde_json::from_str(&r.input_json)
                .map_err(|e| Status::invalid_argument(e.to_string()))?
        };
        let mut c = self.inner.lock().await;
        // Time coherence: chemistry advances to the physics time it is
        // given, never past it.
        let target = r.physics_time_s;
        if (c.time_s + r.dt_s - target).abs() > 1e-9 * target.abs().max(1.0) {
            return Err(Status::failed_precondition(format!(
                "chemistry at {} s + dt {} s does not reach physics time {} s",
                c.time_s, r.dt_s, target
            )));
        }
        let rep = c.gate(r.dt_s, &input).await.map_err(st)?;
        Ok(Response::new(GateReply {
            chemistry_time_s: c.time_s,
            substeps: rep.substeps,
            state_hash: 0,
        }))
    }

    async fn query(&self, req: Request<QueryRequest>) -> Result<Response<QueryReply>, Status> {
        let r = req.into_inner();
        if r.points.len() % 3 != 0 {
            return Err(Status::invalid_argument("points must be x, y, z triples"));
        }
        let pts: Vec<Vec3> = r
            .points
            .chunks_exact(3)
            .map(|p| [p[0], p[1], p[2]])
            .collect();
        let mut c = self.inner.lock().await;
        let ns = c.scenery.species_count();
        let res = c.query(&pts).await.map_err(st)?;
        let mut values = Vec::with_capacity(pts.len() * ns);
        for v in res {
            match v {
                Some(v) => values.extend(v),
                None => values.extend(std::iter::repeat_n(f64::NAN, ns)),
            }
        }
        Ok(Response::new(QueryReply {
            values,
            chemistry_time_s: c.time_s,
        }))
    }

    async fn tile_map(
        &self,
        _req: Request<TileMapRequest>,
    ) -> Result<Response<TileMapReply>, Status> {
        let c = self.inner.lock().await;
        Ok(Response::new(TileMapReply {
            map_json: c.tile_map_json(),
        }))
    }
}
