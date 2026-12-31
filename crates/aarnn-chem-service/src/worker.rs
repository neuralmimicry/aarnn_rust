// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The chemistry worker: owns tiles, advances them in rounds, returns bands.

use crate::pb::chem_worker_server::{ChemWorker, ChemWorkerServer};
use crate::pb::*;
use crate::placement::host_pressure;
use crate::{MAX_MESSAGE, box_from_pb, box_to_pb, bytes_to_f64s, f64s_to_bytes};
use aarnn_chem::scenery::{Scenery, WorldSpec};
use aarnn_chem::transport::{FramePlan, Model, Tile, band_cells_of, halo_cells_of};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tonic::{Request, Response, Status};

struct WorkerTile {
    scenery: Arc<Scenery>,
    model: Arc<Model>,
    tile: Tile,
    epoch: u64,
    frame: u64,
    plan: Option<FramePlan>,
    halo_cells: Vec<[usize; 3]>,
    band_cells: Vec<[usize; 3]>,
    compute_s: f64,
    rounds: u64,
}

#[derive(Default)]
struct State {
    /// By world and tile id: worlds that share the worker never meet.
    tiles: HashMap<(u64, u64), Arc<Mutex<WorkerTile>>>,
    /// Scenery shared by tiles of the same world (keyed by its JSON).
    sceneries: Vec<(String, Arc<Scenery>, Arc<Model>)>,
}

impl State {
    /// Forgets scenery no tile uses any more.
    fn release_unused_scenery(&mut self) {
        self.sceneries.retain(|x| Arc::strong_count(&x.1) > 1);
    }
}

#[derive(Clone, Default)]
pub struct Worker {
    state: Arc<Mutex<State>>,
}

fn bad(e: impl std::fmt::Display) -> Status {
    Status::invalid_argument(e.to_string())
}

impl Worker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn server(self) -> ChemWorkerServer<Worker> {
        ChemWorkerServer::new(self)
            .max_decoding_message_size(MAX_MESSAGE)
            .max_encoding_message_size(MAX_MESSAGE)
    }

    fn tile(&self, world: u64, id: u64) -> Result<Arc<Mutex<WorkerTile>>, Status> {
        self.state
            .lock()
            .map_err(|_| Status::internal("state poisoned"))?
            .tiles
            .get(&(world, id))
            .cloned()
            .ok_or_else(|| Status::not_found(format!("no tile {id}")))
    }
}

#[tonic::async_trait]
impl ChemWorker for Worker {
    async fn load_tile(
        &self,
        req: Request<LoadTileRequest>,
    ) -> Result<Response<LoadTileReply>, Status> {
        let r = req.into_inner();
        let interior =
            box_from_pb(r.interior.as_ref().ok_or_else(|| bad("no interior"))?).map_err(bad)?;
        let cached = {
            let st = self
                .state
                .lock()
                .map_err(|_| Status::internal("poisoned"))?;
            st.sceneries
                .iter()
                .find(|x| x.0 == r.world_json)
                .map(|x| (x.1.clone(), x.2.clone()))
        };
        let (scenery, model) = match cached {
            Some(v) => v,
            None => {
                let spec: WorldSpec = serde_json::from_str(&r.world_json).map_err(bad)?;
                let sc = Arc::new(Scenery::build(spec).map_err(bad)?);
                let m = Arc::new(Model::new(&sc));
                let mut st = self
                    .state
                    .lock()
                    .map_err(|_| Status::internal("poisoned"))?;
                st.sceneries
                    .push((r.world_json.clone(), sc.clone(), m.clone()));
                (sc, m)
            }
        };
        let halo = r.halo as usize;
        let mut tile = Tile::new(&scenery, interior, halo);
        let g = scenery.grid().clone();
        if !r.state.is_empty() {
            let v = bytes_to_f64s(&r.state).map_err(bad)?;
            let cells: Vec<[usize; 3]> = interior.iter().collect();
            tile.write(&cells, &v).map_err(bad)?;
        }
        let storage = tile.field.storage;
        let wt = WorkerTile {
            halo_cells: halo_cells_of(interior, halo, &g),
            band_cells: band_cells_of(interior, halo, &g),
            scenery,
            model,
            tile,
            epoch: r.epoch,
            frame: 0,
            plan: None,
            compute_s: 0.0,
            rounds: 0,
        };
        let mut st = self
            .state
            .lock()
            .map_err(|_| Status::internal("poisoned"))?;
        if let Some(old) = st.tiles.get(&(r.world_id, r.tile_id)) {
            let old = old.lock().map_err(|_| Status::internal("poisoned"))?;
            if old.epoch > r.epoch {
                return Err(Status::failed_precondition("stale epoch"));
            }
        }
        st.tiles
            .insert((r.world_id, r.tile_id), Arc::new(Mutex::new(wt)));
        Ok(Response::new(LoadTileReply {
            storage: Some(box_to_pb(storage)),
            cells: storage.cells() as u64,
        }))
    }

    async fn advance(
        &self,
        req: Request<AdvanceRequest>,
    ) -> Result<Response<AdvanceReply>, Status> {
        let r = req.into_inner();
        let t = self.tile(r.world_id, r.tile_id)?;
        let reply = tokio::task::spawn_blocking(move || -> Result<AdvanceReply, Status> {
            let mut wt = t.lock().map_err(|_| Status::internal("poisoned"))?;
            if r.epoch != wt.epoch {
                return Err(Status::failed_precondition(format!(
                    "epoch {} but the tile is at {}",
                    r.epoch, wt.epoch
                )));
            }
            if r.frame < wt.frame {
                return Err(Status::failed_precondition("frame went backwards"));
            }
            if let Some(p) = r.plan {
                wt.plan = Some(serde_json::from_str(&p.plan_json).map_err(bad)?);
            }
            wt.frame = r.frame;
            if !r.halo_values.is_empty() {
                let v = bytes_to_f64s(&r.halo_values).map_err(bad)?;
                let cells = std::mem::take(&mut wt.halo_cells);
                let res = wt.tile.write(&cells, &v);
                wt.halo_cells = cells;
                res.map_err(bad)?;
            }
            let k = r.substeps as usize;
            if k > wt.tile.halo.max(1) {
                return Err(bad("more substeps than the halo allows"));
            }
            let plan = wt
                .plan
                .clone()
                .ok_or_else(|| bad("no plan for this frame"))?;
            let t0 = Instant::now();
            let (sc, model) = (wt.scenery.clone(), wt.model.clone());
            wt.tile.advance(&sc, &model, &plan, k);
            let dt = t0.elapsed().as_secs_f64();
            wt.compute_s += dt;
            wt.rounds += 1;
            let full = sc.grid().full_box();
            let cells: u64 = (1..=k)
                .map(|s| wt.tile.interior.grow(k - s, &full).cells() as u64)
                .sum();
            let band = wt.tile.read(&wt.band_cells);
            Ok(AdvanceReply {
                band_values: f64s_to_bytes(&band),
                compute_seconds: dt,
                cells_updated: cells,
            })
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))??;
        Ok(Response::new(reply))
    }

    async fn sample(&self, req: Request<SampleRequest>) -> Result<Response<SampleReply>, Status> {
        let r = req.into_inner();
        let t = self.tile(r.world_id, r.tile_id)?;
        let wt = t.lock().map_err(|_| Status::internal("poisoned"))?;
        let g = wt.scenery.grid();
        let mut cells = Vec::with_capacity(r.cells.len());
        for c in &r.cells {
            let c = *c as usize;
            if c >= g.cells() {
                return Err(bad("cell index outside the grid"));
            }
            let cc = g.coords(c);
            if !wt.tile.interior.contains(cc) {
                return Err(bad("cell not owned by this tile"));
            }
            cells.push(cc);
        }
        Ok(Response::new(SampleReply {
            values: f64s_to_bytes(&wt.tile.read(&cells)),
        }))
    }

    async fn snapshot(&self, req: Request<SnapshotRequest>) -> Result<Response<TileState>, Status> {
        let r = req.into_inner();
        let t = self.tile(r.world_id, r.tile_id)?;
        let wt = t.lock().map_err(|_| Status::internal("poisoned"))?;
        let cells: Vec<[usize; 3]> = wt.tile.interior.iter().collect();
        Ok(Response::new(TileState {
            interior: Some(box_to_pb(wt.tile.interior)),
            interior_values: f64s_to_bytes(&wt.tile.read(&cells)),
            epoch: wt.epoch,
        }))
    }

    async fn drop_tile(
        &self,
        req: Request<DropTileRequest>,
    ) -> Result<Response<DropTileReply>, Status> {
        let r = req.into_inner();
        let mut st = self
            .state
            .lock()
            .map_err(|_| Status::internal("poisoned"))?;
        st.tiles.remove(&(r.world_id, r.tile_id));
        st.release_unused_scenery();
        Ok(Response::new(DropTileReply {}))
    }

    async fn drop_world(
        &self,
        req: Request<DropWorldRequest>,
    ) -> Result<Response<DropWorldReply>, Status> {
        let world = req.into_inner().world_id;
        let mut st = self
            .state
            .lock()
            .map_err(|_| Status::internal("poisoned"))?;
        st.tiles.retain(|key, _| key.0 != world);
        st.release_unused_scenery();
        Ok(Response::new(DropWorldReply {}))
    }

    async fn health(&self, _req: Request<HealthRequest>) -> Result<Response<HealthReply>, Status> {
        let st = self
            .state
            .lock()
            .map_err(|_| Status::internal("poisoned"))?;
        let mut total = 0.0;
        let mut rounds = 0u64;
        for t in st.tiles.values() {
            if let Ok(t) = t.lock() {
                total += t.compute_s;
                rounds += t.rounds;
            }
        }
        let p = host_pressure();
        Ok(Response::new(HealthReply {
            tiles: st.tiles.len() as u32,
            mean_compute_seconds: if rounds > 0 {
                total / rounds as f64
            } else {
                0.0
            },
            load_per_core: p.load_per_core,
            mem_available_fraction: p.mem_available_fraction,
            cpu_psi_avg10: p.cpu_psi_avg10,
            host: std::env::var("HOSTNAME").unwrap_or_default(),
        }))
    }
}

/// Serves a worker on `listener` until the future is dropped.
pub async fn serve(listener: tokio::net::TcpListener) -> Result<(), tonic::transport::Error> {
    tonic::transport::Server::builder()
        .add_service(Worker::new().server())
        .serve_with_incoming(crate::incoming(listener))
        .await
}
