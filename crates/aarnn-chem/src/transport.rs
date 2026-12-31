// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Finite-volume advection-diffusion on the scenery's grid.
//!
//! Explicit in time, centred diffusion and first-order upwind advection,
//! with no flux through closed faces. Each frame is split into equal
//! substeps no longer than the positivity limit dt <= 1 / max(sum of outflow
//! coefficients), so concentrations never go negative and mass is conserved
//! to rounding. Every cell's update reads only itself and its six
//! neighbours, in a fixed order, so any split of the grid into tiles gives
//! the same bits as the whole grid.

use crate::geometry::{Box3, GridSpec, Vec3};
use crate::scenery::{
    Boundary, FACE_AXIS, FACE_CLOSED, FACE_EDGE, FACE_OPEN, FACE_SIGN, FACE_SURFACE_BASE, Scenery,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// A point source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Emitter {
    pub species: usize,
    pub pos: Vec3,
    pub rate_mol_s: f64,
}

/// What the physics side supplies each frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameInput {
    /// Uniform air (or water) velocity, m/s.
    pub wind: Vec3,
    pub emitters: Vec<Emitter>,
}

/// A source term in one cell, mol m^-3 s^-1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deposit {
    pub cell: usize,
    pub species: usize,
    pub rate: f64,
}

/// A frame's substep schedule and sources; the same on every worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FramePlan {
    pub substeps: u32,
    pub dt: f64,
    pub wind: Vec3,
    /// Sorted by cell, then by emitter order.
    pub deposits: Vec<Deposit>,
    /// Emitters with no simulated fluid cell near them (their output is lost
    /// and reported).
    pub dropped_emitters: usize,
}

/// Static per-species coefficients derived from the scenery.
#[derive(Clone, Debug)]
pub struct Model {
    /// D / h^2 per species, s^-1.
    pub kd: Vec<f64>,
    /// The largest diffusive outflow weight of any active cell per species,
    /// in units of D/h^2 (an open face counts 1, a held face 2).
    pub max_weight: Vec<f64>,
    /// The largest small-surface rate per species, s^-1.
    pub max_small_rate: Vec<f64>,
    /// Small surfaces as (cell, species, rate s^-1 = G D / h^3, c_eq),
    /// sorted by cell then declaration order.
    pub small: Vec<(usize, usize, f64, f64)>,
    pub open_edge: bool,
    pub ambient: Vec<f64>,
}

impl Model {
    pub fn new(sc: &Scenery) -> Self {
        let g = sc.grid();
        let ns = sc.species_count();
        let h2 = g.h * g.h;
        let h3 = h2 * g.h;
        let kd: Vec<f64> = sc
            .spec
            .species
            .iter()
            .map(|s| s.diffusivity_m2_s / h2)
            .collect();
        let open_edge = sc.spec.boundary == Boundary::Open;
        let mut max_weight = vec![0.0f64; ns];
        for (i, f) in sc.faces.iter().enumerate() {
            if !sc.active[i] {
                continue;
            }
            for (s, mw) in max_weight.iter_mut().enumerate() {
                let mut w = 0.0;
                for &code in f {
                    w += face_weight(sc, code, s, open_edge);
                }
                *mw = mw.max(w);
            }
        }
        let mut small: Vec<(usize, usize, f64, f64)> = sc
            .small
            .iter()
            .map(|x| {
                let d = sc.spec.species[x.species].diffusivity_m2_s;
                (x.cell, x.species, x.conductance_m * d / h3, x.c_eq)
            })
            .collect();
        small.sort_by_key(|x| x.0);
        let mut max_small_rate = vec![0.0f64; ns];
        for x in &small {
            max_small_rate[x.1] = max_small_rate[x.1].max(x.2);
        }
        Model {
            kd,
            max_weight,
            max_small_rate,
            small,
            open_edge,
            ambient: sc.spec.species.iter().map(|s| s.ambient_mol_m3).collect(),
        }
    }

    /// The longest stable substep for this wind, s.
    pub fn dt_limit(&self, h: f64, wind: Vec3) -> f64 {
        let adv = (wind[0].abs() + wind[1].abs() + wind[2].abs()) / h;
        let mut worst = 0.0f64;
        for s in 0..self.kd.len() {
            worst = worst.max(self.kd[s] * self.max_weight[s] + self.max_small_rate[s] + adv);
        }
        if worst > 0.0 {
            1.0 / worst
        } else {
            f64::INFINITY
        }
    }
}

fn face_weight(sc: &Scenery, code: u16, s: usize, open_edge: bool) -> f64 {
    match code {
        FACE_OPEN => 1.0,
        FACE_EDGE => {
            if open_edge {
                2.0
            } else {
                0.0
            }
        }
        FACE_CLOSED => 0.0,
        c => {
            let gi = (c - FACE_SURFACE_BASE) as usize;
            sc.surface_groups[gi]
                .iter()
                .filter(|(sp, _)| *sp == s)
                .count() as f64
                * 2.0
        }
    }
}

/// Builds the frame plan: substep count, dt and the emitters' deposits
/// (trilinear over the simulated cells of the emitter's own domain).
pub fn plan_frame(sc: &Scenery, model: &Model, dt_frame: f64, input: &FrameInput) -> FramePlan {
    let g = sc.grid();
    let limit = model.dt_limit(g.h, input.wind);
    let substeps = if dt_frame <= 0.0 {
        0
    } else if limit.is_finite() {
        (dt_frame / limit).ceil().max(1.0) as u32
    } else {
        1
    };
    let dt = if substeps > 0 {
        dt_frame / substeps as f64
    } else {
        0.0
    };
    let vol = g.h * g.h * g.h;
    let mut deposits = Vec::new();
    let mut dropped = 0;
    for e in &input.emitters {
        match deposit_weights(sc, e.pos) {
            Some(ws) => {
                for (cell, w) in ws {
                    deposits.push(Deposit {
                        cell,
                        species: e.species,
                        rate: e.rate_mol_s * w / vol,
                    });
                }
            }
            None => dropped += 1,
        }
    }
    deposits.sort_by_key(|d| d.cell);
    FramePlan {
        substeps,
        dt,
        wind: input.wind,
        deposits,
        dropped_emitters: dropped,
    }
}

/// Trilinear weights of a point over the simulated cells of its own domain.
/// None if the point is not in a simulated fluid cell.
pub fn deposit_weights(sc: &Scenery, p: Vec3) -> Option<Vec<(usize, f64)>> {
    let g = sc.grid();
    let home = g.cell_of(p)?;
    let hi = g.index(home);
    if !sc.active[hi] {
        return None;
    }
    let comp = sc.component[hi];
    let mut out = Vec::with_capacity(8);
    let mut base = [0i64; 3];
    let mut frac = [0f64; 3];
    for a in 0..3 {
        let x = (p[a] - g.origin[a]) / g.h - 0.5;
        let f = x.floor();
        base[a] = f as i64;
        frac[a] = x - f;
    }
    let mut total = 0.0;
    for corner in 0..8 {
        let mut c = [0usize; 3];
        let mut w = 1.0;
        let mut inside = true;
        for a in 0..3 {
            let bit = (corner >> a) & 1;
            let ci = base[a] + bit as i64;
            if ci < 0 || ci >= g.dims[a] as i64 {
                inside = false;
                break;
            }
            c[a] = ci as usize;
            w *= if bit == 1 { frac[a] } else { 1.0 - frac[a] };
        }
        if !inside || w == 0.0 {
            continue;
        }
        let i = g.index(c);
        if sc.active[i] && sc.component[i] == comp {
            out.push((i, w));
            total += w;
        }
    }
    if total <= 0.0 {
        return Some(vec![(hi, 1.0)]);
    }
    for x in &mut out {
        x.1 /= total;
    }
    out.sort_by_key(|x| x.0);
    Some(out)
}

/// Concentrations of all species over a box of cells, species-major.
#[derive(Clone, Debug)]
pub struct Field {
    pub storage: Box3,
    pub ns: usize,
    pub c: Vec<f64>,
    scratch: Vec<f64>,
}

impl Field {
    pub fn new(sc: &Scenery, storage: Box3) -> Self {
        let ns = sc.species_count();
        let n = storage.cells();
        let g = sc.grid();
        let mut c = vec![0.0; ns * n];
        for cell in storage.iter() {
            let gi = g.index(cell);
            if sc.active[gi] {
                let li = storage.local(cell);
                for s in 0..ns {
                    c[s * n + li] = sc.spec.species[s].initial_mol_m3;
                }
            }
        }
        Field {
            storage,
            ns,
            scratch: c.clone(),
            c,
        }
    }

    #[inline]
    pub fn get(&self, s: usize, cell: [usize; 3]) -> f64 {
        self.c[s * self.storage.cells() + self.storage.local(cell)]
    }

    #[inline]
    pub fn set(&mut self, s: usize, cell: [usize; 3], v: f64) {
        let n = self.storage.cells();
        let li = self.storage.local(cell);
        self.c[s * n + li] = v;
    }

    /// Advances the cells of `update` (inside `storage`, at least one cell
    /// from its edges except at the grid's) by one substep.
    pub fn substep(&mut self, sc: &Scenery, model: &Model, plan: &FramePlan, update: Box3) {
        let g: &GridSpec = sc.grid();
        let st = self.storage;
        let d = st.dims();
        let n = st.cells();
        let stride = [1usize, d[0], d[0] * d[1]];
        let dt = plan.dt;
        let inv_h = 1.0 / g.h;
        self.scratch.copy_from_slice(&self.c);
        let c = &self.c;
        let out = &mut self.scratch;
        for cell in update.iter() {
            let gi = g.index(cell);
            if !sc.active[gi] {
                continue;
            }
            let li = st.local(cell);
            let faces = &sc.faces[gi];
            for s in 0..self.ns {
                let base = s * n;
                let ci = c[base + li];
                let kd = model.kd[s];
                let mut acc = 0.0;
                for f in 0..6 {
                    let code = faces[f];
                    let a = FACE_AXIS[f];
                    let v = plan.wind[a];
                    let cn = match code {
                        FACE_OPEN => {
                            let off = stride[a];
                            let lj = if FACE_SIGN[f] < 0 { li - off } else { li + off };
                            let cn = c[base + lj];
                            acc += kd * (cn - ci);
                            cn
                        }
                        FACE_EDGE => {
                            if !model.open_edge {
                                continue;
                            }
                            let cn = model.ambient[s];
                            acc += 2.0 * kd * (cn - ci);
                            cn
                        }
                        FACE_CLOSED => continue,
                        code => {
                            let gi2 = (code - FACE_SURFACE_BASE) as usize;
                            for &(sp, ceq) in &sc.surface_groups[gi2] {
                                if sp == s {
                                    acc += 2.0 * kd * (ceq - ci);
                                }
                            }
                            continue;
                        }
                    };
                    if v != 0.0 {
                        if FACE_SIGN[f] < 0 {
                            let inflow = if v > 0.0 { v * cn } else { v * ci };
                            acc += inflow * inv_h;
                        } else {
                            let outflow = if v > 0.0 { v * ci } else { v * cn };
                            acc -= outflow * inv_h;
                        }
                    }
                }
                out[base + li] = ci + dt * acc;
            }
        }
        // Point sources, then small surfaces, in global order.
        for dep in &plan.deposits {
            let cell = g.coords(dep.cell);
            if update.contains(cell) {
                let li = st.local(cell);
                out[dep.species * n + li] += dt * dep.rate;
            }
        }
        for &(cell_i, s, rate, ceq) in &model.small {
            let cell = g.coords(cell_i);
            if update.contains(cell) {
                let li = st.local(cell);
                let ci = c[s * n + li];
                out[s * n + li] += dt * rate * (ceq - ci);
            }
        }
        std::mem::swap(&mut self.c, &mut self.scratch);
    }
}

/// Trilinear sample of every species at `p` over the simulated cells of the
/// point's own domain; None if `p` is not in a simulated fluid cell. `get`
/// returns the value of species s in a global cell.
pub fn sample_with(
    sc: &Scenery,
    p: Vec3,
    mut get: impl FnMut(usize, [usize; 3]) -> f64,
) -> Option<Vec<f64>> {
    let ws = deposit_weights(sc, p)?;
    let g = sc.grid();
    let ns = sc.species_count();
    let mut out = vec![0.0; ns];
    for (cell, w) in ws {
        let c = g.coords(cell);
        for (s, o) in out.iter_mut().enumerate() {
            *o += w * get(s, c);
        }
    }
    Some(out)
}

/// FNV-1a over the bits of every active cell's values in global order.
pub fn hash_with(sc: &Scenery, mut get: impl FnMut(usize, [usize; 3]) -> f64) -> u64 {
    let g = sc.grid();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |x: u64| {
        for b in x.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (i, &a) in sc.active.iter().enumerate() {
        if a {
            let c = g.coords(i);
            eat(i as u64);
            for s in 0..sc.species_count() {
                eat(get(s, c).to_bits());
            }
        }
    }
    h
}

/// Total amount (mol) over the active cells in global order; `get` returns
/// the concentration of one global cell.
pub fn amount_with(sc: &Scenery, mut get: impl FnMut([usize; 3]) -> f64) -> f64 {
    let g = sc.grid();
    let vol = g.h * g.h * g.h;
    sc.active
        .iter()
        .enumerate()
        .filter(|(_, a)| **a)
        .map(|(i, _)| get(g.coords(i)) * vol)
        .sum()
}

/// The whole grid as one field.
pub struct World {
    pub scenery: Arc<Scenery>,
    pub model: Arc<Model>,
    pub field: Field,
    pub time_s: f64,
    pub substeps: u64,
    /// Emitted amount per species (mol) into simulated cells.
    pub emitted_mol: Vec<f64>,
}

/// What a frame did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepReport {
    pub substeps: u32,
    pub dt: f64,
    pub dropped_emitters: usize,
}

impl World {
    pub fn new(scenery: Arc<Scenery>) -> Self {
        let model = Arc::new(Model::new(&scenery));
        let field = Field::new(&scenery, scenery.grid().full_box());
        let ns = scenery.species_count();
        World {
            scenery,
            model,
            field,
            time_s: 0.0,
            substeps: 0,
            emitted_mol: vec![0.0; ns],
        }
    }

    pub fn step(&mut self, dt_frame: f64, input: &FrameInput) -> StepReport {
        let plan = plan_frame(&self.scenery, &self.model, dt_frame, input);
        let full = self.scenery.grid().full_box();
        let h = self.scenery.grid().h;
        let vol = h * h * h;
        for _ in 0..plan.substeps {
            self.field.substep(&self.scenery, &self.model, &plan, full);
            for d in &plan.deposits {
                self.emitted_mol[d.species] += d.rate * vol * plan.dt;
            }
        }
        self.time_s += dt_frame;
        self.substeps += plan.substeps as u64;
        StepReport {
            substeps: plan.substeps,
            dt: plan.dt,
            dropped_emitters: plan.dropped_emitters,
        }
    }

    pub fn sample(&self, p: Vec3) -> Option<Vec<f64>> {
        sample_with(&self.scenery, p, |s, c| self.field.get(s, c))
    }

    /// Total amount of a species in the simulated cells, mol.
    pub fn amount(&self, s: usize) -> f64 {
        amount_with(&self.scenery, |c| self.field.get(s, c))
    }

    pub fn hash(&self) -> u64 {
        hash_with(&self.scenery, |s, c| self.field.get(s, c))
    }
}

/// Splits `b` into `counts` tiles along each axis (as even as possible).
pub fn split_box(b: Box3, counts: [usize; 3]) -> Vec<Box3> {
    let mut cuts: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for a in 0..3 {
        let len = b.hi[a] - b.lo[a];
        let k = counts[a].clamp(1, len.max(1));
        for t in 0..=k {
            cuts[a].push(b.lo[a] + len * t / k);
        }
    }
    let mut out = Vec::new();
    for z in 0..cuts[2].len() - 1 {
        for y in 0..cuts[1].len() - 1 {
            for x in 0..cuts[0].len() - 1 {
                let t = Box3 {
                    lo: [cuts[0][x], cuts[1][y], cuts[2][z]],
                    hi: [cuts[0][x + 1], cuts[1][y + 1], cuts[2][z + 1]],
                };
                if !t.is_empty() {
                    out.push(t);
                }
            }
        }
    }
    out
}

/// One tile: it owns `interior` and keeps a halo of `halo` cells around it.
#[derive(Clone, Debug)]
pub struct Tile {
    pub interior: Box3,
    pub halo: usize,
    pub field: Field,
}

impl Tile {
    pub fn new(sc: &Scenery, interior: Box3, halo: usize) -> Self {
        let full = sc.grid().full_box();
        let storage = interior.grow(halo, &full);
        Tile {
            interior,
            halo,
            field: Field::new(sc, storage),
        }
    }

    /// Runs `k <= halo` substeps on fresh halos; afterwards the interior is
    /// current and the halo is stale.
    pub fn advance(&mut self, sc: &Scenery, model: &Model, plan: &FramePlan, k: usize) {
        assert!(k <= self.halo || self.interior == self.field.storage);
        let full = sc.grid().full_box();
        for s in 1..=k {
            let update = self.interior.grow(k - s, &full);
            self.field.substep(sc, model, plan, update);
        }
    }

    /// The cells of the storage outside the interior.
    pub fn halo_cells(&self) -> impl Iterator<Item = [usize; 3]> + '_ {
        let int = self.interior;
        self.field.storage.iter().filter(move |c| !int.contains(*c))
    }

    /// Values of `cells` (all inside the storage), species-major.
    pub fn read(&self, cells: &[[usize; 3]]) -> Vec<f64> {
        let mut out = Vec::with_capacity(cells.len() * self.field.ns);
        for s in 0..self.field.ns {
            for c in cells {
                out.push(self.field.get(s, *c));
            }
        }
        out
    }

    /// Writes species-major `values` at `cells`.
    pub fn write(&mut self, cells: &[[usize; 3]], values: &[f64]) -> Result<(), String> {
        let ns = self.field.ns;
        if values.len() != cells.len() * ns {
            return Err(format!(
                "{} values for {} cells x {ns} species",
                values.len(),
                cells.len()
            ));
        }
        for s in 0..ns {
            for (k, c) in cells.iter().enumerate() {
                if !self.field.storage.contains(*c) {
                    return Err(format!("cell {c:?} outside the tile's storage"));
                }
                self.field.set(s, *c, values[s * cells.len() + k]);
            }
        }
        Ok(())
    }
}

/// The storage box of a tile: its interior grown by the halo, clipped to the
/// grid.
pub fn storage_of(interior: Box3, halo: usize, grid: &GridSpec) -> Box3 {
    interior.grow(halo, &grid.full_box())
}

/// The halo cells of a tile, in the storage box's x-fastest order.
pub fn halo_cells_of(interior: Box3, halo: usize, grid: &GridSpec) -> Vec<[usize; 3]> {
    storage_of(interior, halo, grid)
        .iter()
        .filter(|c| !interior.contains(*c))
        .collect()
}

/// The interior cells other tiles' halos can reach: within `halo` of an
/// interior face that is not on the grid's edge, in x-fastest order.
pub fn band_cells_of(interior: Box3, halo: usize, grid: &GridSpec) -> Vec<[usize; 3]> {
    interior
        .iter()
        .filter(|c| {
            (0..3).any(|a| {
                (interior.lo[a] > 0 && c[a] < interior.lo[a] + halo)
                    || (interior.hi[a] < grid.dims[a] && c[a] + halo >= interior.hi[a])
            })
        })
        .collect()
}

/// The grid split into tiles, all in this process: the reference for the
/// distributed service (same tiles, same halos, same bits).
pub struct TiledWorld {
    pub scenery: Arc<Scenery>,
    pub model: Arc<Model>,
    pub tiles: Vec<Tile>,
    /// The merged view: every tile's interior after each exchange.
    pub mirror: Field,
    pub halo: usize,
    pub time_s: f64,
}

impl TiledWorld {
    /// Tiles cover the active box; `halo` substeps run between exchanges.
    pub fn new(scenery: Arc<Scenery>, counts: [usize; 3], halo: usize) -> Self {
        let halo = halo.max(1);
        let model = Arc::new(Model::new(&scenery));
        let active = scenery.active_box();
        let tiles = split_box(active, counts)
            .into_iter()
            .map(|b| Tile::new(&scenery, b, halo))
            .collect();
        let mirror = Field::new(&scenery, scenery.grid().full_box());
        TiledWorld {
            scenery,
            model,
            tiles,
            mirror,
            halo,
            time_s: 0.0,
        }
    }

    pub fn step(&mut self, dt_frame: f64, input: &FrameInput) -> StepReport {
        let plan = plan_frame(&self.scenery, &self.model, dt_frame, input);
        let mut left = plan.substeps as usize;
        while left > 0 {
            let k = left.min(self.halo);
            let sc = &self.scenery;
            let model = &self.model;
            #[cfg(feature = "parallel")]
            {
                use rayon::prelude::*;
                self.tiles
                    .par_iter_mut()
                    .for_each(|t| t.advance(sc, model, &plan, k));
            }
            #[cfg(not(feature = "parallel"))]
            for t in &mut self.tiles {
                t.advance(sc, model, &plan, k);
            }
            self.exchange();
            left -= k;
        }
        self.time_s += dt_frame;
        StepReport {
            substeps: plan.substeps,
            dt: plan.dt,
            dropped_emitters: plan.dropped_emitters,
        }
    }

    fn exchange(&mut self) {
        let ns = self.mirror.ns;
        for t in &self.tiles {
            for c in t.interior.iter() {
                for s in 0..ns {
                    self.mirror.set(s, c, t.field.get(s, c));
                }
            }
        }
        for t in &mut self.tiles {
            let cells: Vec<[usize; 3]> = t.halo_cells().collect();
            for c in cells {
                for s in 0..ns {
                    t.field.set(s, c, self.mirror.get(s, c));
                }
            }
        }
    }

    pub fn sample(&self, p: Vec3) -> Option<Vec<f64>> {
        sample_with(&self.scenery, p, |s, c| self.mirror.get(s, c))
    }

    /// Total amount of a species in the simulated cells, mol.
    pub fn amount(&self, s: usize) -> f64 {
        amount_with(&self.scenery, |c| self.mirror.get(s, c))
    }

    pub fn hash(&self) -> u64 {
        hash_with(&self.scenery, |s, c| self.mirror.get(s, c))
    }
}
