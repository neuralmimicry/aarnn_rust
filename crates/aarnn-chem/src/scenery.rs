// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The replicated scenery of a chemistry world: the grid, the solid mask, the
//! state of every cell face, the connected fluid domains and the surfaces
//! that exchange species with the air.
//!
//! Every worker builds the same scenery from the same [`WorldSpec`], so tiles
//! computed anywhere agree bit for bit.

use crate::geometry::{Box3, GridSpec, Primitive, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One transported species in a world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpeciesSpec {
    pub id: String,
    /// Diffusivity in the medium at the world's temperature and pressure.
    pub diffusivity_m2_s: f64,
    /// The concentration outside an open grid boundary (mol m^-3).
    #[serde(default)]
    pub ambient_mol_m3: f64,
    /// The concentration everywhere at t = 0 (mol m^-3).
    #[serde(default)]
    pub initial_mol_m3: f64,
    /// Where the diffusivity and the ambient/initial values come from.
    pub provenance: String,
}

/// What happens at the outer faces of the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    /// Nothing crosses the grid edge.
    NoFlux,
    /// The grid edge is held at each species' ambient concentration, and wind
    /// carries ambient air in and the cell's air out.
    Open,
}

/// A solid that holds the air next to it at an equilibrium concentration of
/// one species (an evaporating liquid surface): the face flux is
/// D (c_eq - c) / (h/2) per unit area.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    pub primitive: String,
    pub species: String,
    pub c_eq_mol_m3: f64,
    pub provenance: String,
}

/// The exchange geometry of a surface smaller than a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmallGeometry {
    /// A sphere in free air: quasi-steady diffusion-limited exchange
    /// 4 pi r D (c_eq - c_far).
    Sphere,
    /// A hemisphere resting on an impermeable plane: half the sphere's
    /// exchange, by the mirror image in the plane.
    HemisphereOnPlane,
}

/// An evaporating (or absorbing) surface smaller than a cell, coupled to the
/// cell that contains it with the quasi-steady exchange rate of its geometry.
/// The cell average stands in for the far-field value; that overestimates the
/// exchange by about r/h, so use it only for r well below h.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmallSurface {
    pub name: String,
    pub pos: Vec3,
    pub radius_m: f64,
    pub geometry: SmallGeometry,
    pub species: String,
    pub c_eq_mol_m3: f64,
    pub provenance: String,
}

/// Everything static about a world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldSpec {
    pub grid: GridSpec,
    #[serde(default)]
    pub primitives: Vec<Primitive>,
    pub species: Vec<SpeciesSpec>,
    pub boundary: Boundary,
    #[serde(default)]
    pub surfaces: Vec<SurfaceSpec>,
    #[serde(default)]
    pub small_surfaces: Vec<SmallSurface>,
    /// When not empty, only the fluid domains containing one of these points
    /// are simulated; the rest of the grid is left out.
    #[serde(default)]
    pub domain_seeds: Vec<Vec3>,
    pub temperature_k: f64,
    pub pressure_pa: f64,
}

/// The state of one cell face, seen from the cell.
pub const FACE_CLOSED: u16 = 0;
pub const FACE_OPEN: u16 = 1;
/// The grid edge.
pub const FACE_EDGE: u16 = 2;
/// A surface group: code - FACE_SURFACE_BASE indexes `surface_groups`.
pub const FACE_SURFACE_BASE: u16 = 3;

/// Face order everywhere: -x, +x, -y, +y, -z, +z.
pub const FACE_AXIS: [usize; 6] = [0, 0, 1, 1, 2, 2];
pub const FACE_SIGN: [i64; 6] = [-1, 1, -1, 1, -1, 1];

#[derive(Clone, Debug)]
pub struct SmallSurfaceCell {
    /// Global cell index.
    pub cell: usize,
    pub species: usize,
    /// Exchange conductance G = (4 pi or 2 pi) r, m (multiply by D).
    pub conductance_m: f64,
    pub c_eq: f64,
}

#[derive(Clone, Debug)]
pub struct Scenery {
    pub spec: WorldSpec,
    /// 0: fluid; n: solid inside primitive n - 1 (the first that contains the
    /// centre).
    pub owner: Vec<u32>,
    /// Fluid and inside a simulated domain.
    pub active: Vec<bool>,
    /// Connected fluid domain of each fluid cell (u32::MAX for solids).
    pub component: Vec<u32>,
    pub components: u32,
    /// Face codes per cell in FACE order (only meaningful for active cells).
    pub faces: Vec<[u16; 6]>,
    /// Per surface group: (species index, c_eq).
    pub surface_groups: Vec<Vec<(usize, f64)>>,
    pub small: Vec<SmallSurfaceCell>,
    /// Faces closed because a solid crosses the path between two fluid
    /// centres (thin walls).
    pub thin_wall_faces: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneryError(pub String);

impl std::fmt::Display for SceneryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "scenery: {}", self.0)
    }
}

impl std::error::Error for SceneryError {}

impl Scenery {
    pub fn build(spec: WorldSpec) -> Result<Self, SceneryError> {
        let g = spec.grid.clone();
        g.validate().map_err(SceneryError)?;
        if spec.species.is_empty() {
            return Err(SceneryError("no species".into()));
        }
        for s in &spec.species {
            if !(s.diffusivity_m2_s.is_finite() && s.diffusivity_m2_s >= 0.0) {
                return Err(SceneryError(format!("{}: bad diffusivity", s.id)));
            }
            if s.provenance.trim().is_empty() {
                return Err(SceneryError(format!("{}: no provenance", s.id)));
            }
        }
        let n = g.cells();
        let mut owner = vec![0u32; n];
        for (pi, p) in spec.primitives.iter().enumerate() {
            let b = p.cell_box(&g);
            for c in b.iter() {
                let i = g.index(c);
                if owner[i] == 0 && p.contains(g.center(c)) {
                    owner[i] = pi as u32 + 1;
                }
            }
        }
        // Faces: start open between fluid neighbours, edge at the grid.
        let mut faces = vec![[FACE_CLOSED; 6]; n];
        for i in 0..n {
            if owner[i] != 0 {
                continue;
            }
            let c = g.coords(i);
            for f in 0..6 {
                faces[i][f] = match neighbour(&g, c, f) {
                    None => FACE_EDGE,
                    Some(j) if owner[j] == 0 => FACE_OPEN,
                    Some(_) => FACE_CLOSED,
                };
            }
        }
        // Thin walls: close an open face when a solid crosses the path
        // between the two centres.
        let mut thin = 0usize;
        for p in &spec.primitives {
            let b = p.cell_box(&g);
            for c in b.iter() {
                let i = g.index(c);
                if owner[i] != 0 {
                    continue;
                }
                for f in [1usize, 3, 5] {
                    if faces[i][f] != FACE_OPEN {
                        continue;
                    }
                    let j = neighbour(&g, c, f).expect("open face has a neighbour");
                    let cj = g.coords(j);
                    if p.blocks_segment(g.center(c), g.center(cj)) {
                        faces[i][f] = FACE_CLOSED;
                        faces[j][f - 1] = FACE_CLOSED;
                        thin += 1;
                    }
                }
            }
        }
        // Connected components over open faces.
        let mut component = vec![u32::MAX; n];
        let mut comps = 0u32;
        let mut stack = Vec::new();
        for start in 0..n {
            if owner[start] != 0 || component[start] != u32::MAX {
                continue;
            }
            component[start] = comps;
            stack.push(start);
            while let Some(i) = stack.pop() {
                let c = g.coords(i);
                for f in 0..6 {
                    if faces[i][f] == FACE_OPEN {
                        let j = neighbour(&g, c, f).unwrap();
                        if component[j] == u32::MAX {
                            component[j] = comps;
                            stack.push(j);
                        }
                    }
                }
            }
            comps += 1;
        }
        let mut active: Vec<bool> = owner.iter().map(|&o| o == 0).collect();
        if !spec.domain_seeds.is_empty() {
            let mut keep = std::collections::BTreeSet::new();
            for s in &spec.domain_seeds {
                let c = g
                    .cell_of(*s)
                    .ok_or_else(|| SceneryError(format!("domain seed {s:?} outside the grid")))?;
                let i = g.index(c);
                if owner[i] != 0 {
                    return Err(SceneryError(format!("domain seed {s:?} is inside a solid")));
                }
                keep.insert(component[i]);
            }
            for i in 0..n {
                active[i] = active[i] && keep.contains(&component[i]);
            }
        }
        // Surface groups by primitive.
        let species_index: BTreeMap<&str, usize> = spec
            .species
            .iter()
            .enumerate()
            .map(|(k, s)| (s.id.as_str(), k))
            .collect();
        let mut by_prim: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
        for s in &spec.surfaces {
            let pi = spec
                .primitives
                .iter()
                .position(|p| p.name == s.primitive)
                .ok_or_else(|| {
                    SceneryError(format!("surface on unknown primitive {}", s.primitive))
                })?;
            let si = *species_index
                .get(s.species.as_str())
                .ok_or_else(|| SceneryError(format!("surface species {} unknown", s.species)))?;
            if s.provenance.trim().is_empty() {
                return Err(SceneryError(format!(
                    "surface {}: no provenance",
                    s.primitive
                )));
            }
            by_prim.entry(pi).or_default().push((si, s.c_eq_mol_m3));
        }
        let mut surface_groups = Vec::new();
        let mut group_of_prim = BTreeMap::new();
        for (pi, v) in by_prim {
            group_of_prim.insert(pi, surface_groups.len());
            surface_groups.push(v);
        }
        if surface_groups.len() + FACE_SURFACE_BASE as usize > u16::MAX as usize {
            return Err(SceneryError("too many surfaces".into()));
        }
        for i in 0..n {
            if owner[i] != 0 {
                continue;
            }
            let c = g.coords(i);
            for f in 0..6 {
                if faces[i][f] != FACE_CLOSED {
                    continue;
                }
                if let Some(j) = neighbour(&g, c, f) {
                    if owner[j] != 0 {
                        if let Some(gi) = group_of_prim.get(&(owner[j] as usize - 1)) {
                            faces[i][f] = FACE_SURFACE_BASE + *gi as u16;
                        }
                    }
                }
            }
        }
        let mut small = Vec::new();
        for s in &spec.small_surfaces {
            let si = *species_index.get(s.species.as_str()).ok_or_else(|| {
                SceneryError(format!("small surface species {} unknown", s.species))
            })?;
            if s.provenance.trim().is_empty() {
                return Err(SceneryError(format!(
                    "small surface {}: no provenance",
                    s.name
                )));
            }
            let c = g.cell_of(s.pos).ok_or_else(|| {
                SceneryError(format!("small surface {} outside the grid", s.name))
            })?;
            let cell = g.index(c);
            if !active[cell] {
                return Err(SceneryError(format!(
                    "small surface {} is not in a simulated fluid cell",
                    s.name
                )));
            }
            let k = match s.geometry {
                SmallGeometry::Sphere => 4.0,
                SmallGeometry::HemisphereOnPlane => 2.0,
            };
            small.push(SmallSurfaceCell {
                cell,
                species: si,
                conductance_m: k * std::f64::consts::PI * s.radius_m,
                c_eq: s.c_eq_mol_m3,
            });
        }
        Ok(Scenery {
            spec,
            owner,
            active,
            component,
            components: comps,
            faces,
            surface_groups,
            small,
            thin_wall_faces: thin,
        })
    }

    pub fn grid(&self) -> &GridSpec {
        &self.spec.grid
    }

    pub fn species_count(&self) -> usize {
        self.spec.species.len()
    }

    pub fn species_index(&self, id: &str) -> Option<usize> {
        self.spec.species.iter().position(|s| s.id == id)
    }

    /// Whether two points are in the same simulated fluid domain.
    pub fn connected(&self, a: Vec3, b: Vec3) -> bool {
        let g = self.grid();
        match (g.cell_of(a), g.cell_of(b)) {
            (Some(ca), Some(cb)) => {
                let (i, j) = (g.index(ca), g.index(cb));
                self.owner[i] == 0 && self.owner[j] == 0 && self.component[i] == self.component[j]
            }
            _ => false,
        }
    }

    pub fn active_cells(&self) -> usize {
        self.active.iter().filter(|&&a| a).count()
    }

    /// The box holding all active cells (empty if none).
    pub fn active_box(&self) -> Box3 {
        let g = self.grid();
        let mut lo = g.dims;
        let mut hi = [0usize; 3];
        for (i, &a) in self.active.iter().enumerate() {
            if a {
                let c = g.coords(i);
                for k in 0..3 {
                    lo[k] = lo[k].min(c[k]);
                    hi[k] = hi[k].max(c[k] + 1);
                }
            }
        }
        if hi == [0, 0, 0] {
            return Box3 {
                lo: [0; 3],
                hi: [0; 3],
            };
        }
        Box3 { lo, hi }
    }
}

/// The neighbour across face `f`, if inside the grid.
#[inline]
pub fn neighbour(g: &GridSpec, c: [usize; 3], f: usize) -> Option<usize> {
    let a = FACE_AXIS[f];
    let mut d = c;
    if FACE_SIGN[f] < 0 {
        if c[a] == 0 {
            return None;
        }
        d[a] -= 1;
    } else {
        if c[a] + 1 >= g.dims[a] {
            return None;
        }
        d[a] += 1;
    }
    Some(g.index(d))
}
