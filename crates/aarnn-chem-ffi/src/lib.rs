// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! C ABI for aarnn-chem (`include/nm_chem.h`).
//!
//! Handles are registry ids, never Rust pointers. Buffers are caller-owned
//! for the duration of a call. Every function returns a negative value on
//! error (-1: error, message from `nm_chem_error`; -2: internal panic) and no
//! panic crosses into C.

use aarnn_chem::door::{DeriveOptions, DoorData, derive_orn_classes};
use aarnn_chem::receptor::{ReceptorClass, ReceptorFile, ReceptorState, Stimulus};
use aarnn_chem::scenery::{Scenery, WorldSpec};
use aarnn_chem::sources::{SourcesFile, saturated_vapour};
use aarnn_chem::species::{SpeciesTable, water_saturation_pressure};
use aarnn_chem::transport::{Emitter, FrameInput, TiledWorld, World};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const NM_CHEM_ABI_VERSION: u32 = 1;
/// Doubles per emitter row: species index, x, y, z (m), rate (mol/s).
pub const NM_CHEM_EMITTER_WIDTH: u32 = 5;
const MAX_TEXT: u32 = 64 << 20;

thread_local! { static ERROR: RefCell<String> = const { RefCell::new(String::new()) }; }

enum WorldKind {
    Whole(World),
    Tiled(TiledWorld),
}

impl WorldKind {
    fn scenery(&self) -> &Arc<Scenery> {
        match self {
            WorldKind::Whole(w) => &w.scenery,
            WorldKind::Tiled(w) => &w.scenery,
        }
    }
}

struct Bank {
    classes: Vec<ReceptorClass>,
    /// Per class, per ligand: world species index (air classes, after bind).
    bound: Vec<Vec<Option<usize>>>,
    report: serde_json::Value,
}

static WORLDS: OnceLock<Mutex<HashMap<u64, Arc<Mutex<WorldKind>>>>> = OnceLock::new();
static BANKS: OnceLock<Mutex<HashMap<u64, Arc<Mutex<Bank>>>>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

fn worlds() -> &'static Mutex<HashMap<u64, Arc<Mutex<WorldKind>>>> {
    WORLDS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn banks() -> &'static Mutex<HashMap<u64, Arc<Mutex<Bank>>>> {
    BANKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn world(h: u64) -> Result<Arc<Mutex<WorldKind>>, String> {
    worlds()
        .lock()
        .map_err(|_| "registry unavailable")?
        .get(&h)
        .cloned()
        .ok_or_else(|| "unknown or closed world handle".to_string())
}

fn bank(h: u64) -> Result<Arc<Mutex<Bank>>, String> {
    banks()
        .lock()
        .map_err(|_| "registry unavailable")?
        .get(&h)
        .cloned()
        .ok_or_else(|| "unknown or closed bank handle".to_string())
}

fn guarded(f: impl FnOnce() -> Result<i32, String>) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            ERROR.with(|s| *s.borrow_mut() = e);
            -1
        }
        Err(_) => {
            ERROR.with(|s| {
                *s.borrow_mut() = "aarnn-chem panicked; close and recreate the handle".into()
            });
            -2
        }
    }
}

/// # Safety
/// `ptr` must point to `len` readable bytes (or be null with len 0).
unsafe fn text(ptr: *const u8, len: u32) -> Result<String, String> {
    if len == 0 {
        return Ok(String::new());
    }
    if ptr.is_null() || len > MAX_TEXT {
        return Err("bad text buffer".into());
    }
    let b = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    String::from_utf8(b.to_vec()).map_err(|e| e.to_string())
}

/// # Safety
/// `ptr` must point to `n` readable doubles.
unsafe fn doubles<'a>(ptr: *const f64, n: usize) -> Result<&'a [f64], String> {
    if n == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err("null input buffer".into());
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, n) })
}

/// # Safety
/// `ptr` must point to `n` writable doubles.
unsafe fn doubles_mut<'a>(ptr: *mut f64, n: usize) -> Result<&'a mut [f64], String> {
    if n == 0 {
        return Ok(&mut []);
    }
    if ptr.is_null() {
        return Err("null output buffer".into());
    }
    Ok(unsafe { std::slice::from_raw_parts_mut(ptr, n) })
}

fn write_out(s: &str, out: *mut u8, cap: u32) -> Result<i32, String> {
    let b = s.as_bytes();
    if b.len() > i32::MAX as usize {
        return Err("output too long".into());
    }
    if !out.is_null() && cap > 0 {
        let n = b.len().min(cap as usize - 1);
        // SAFETY: the caller provides `cap` writable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(b.as_ptr(), out, n);
            *out.add(n) = 0;
        }
    }
    Ok(b.len() as i32)
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_chem_version() -> u32 {
    NM_CHEM_ABI_VERSION
}

/// Copies the last error of this thread (NUL-terminated, truncated to
/// `capacity`); returns its full length.
///
/// # Safety
/// `output` must hold `capacity` writable bytes, or be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_error(output: *mut u8, capacity: u32) -> i32 {
    let e = ERROR.with(|s| s.borrow().clone());
    write_out(&e, output, capacity).unwrap_or(-1)
}

/// Opens a world from a WorldSpec (JSON). tiles = (1,1,1) and halo = 0 run
/// the whole grid as one field; otherwise the grid is split into tiles
/// exchanging halos every `halo` substeps (same bits either way).
///
/// # Safety
/// `spec_json` must hold `len` bytes; `output_handle` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_open(
    spec_json: *const u8,
    len: u32,
    tiles_x: u32,
    tiles_y: u32,
    tiles_z: u32,
    halo: u32,
    output_handle: *mut u64,
) -> i32 {
    guarded(|| {
        if output_handle.is_null() {
            return Err("null output handle".into());
        }
        let spec: WorldSpec =
            serde_json::from_str(&unsafe { text(spec_json, len) }?).map_err(|e| e.to_string())?;
        let sc = Arc::new(Scenery::build(spec).map_err(|e| e.to_string())?);
        let counts = [
            tiles_x.max(1) as usize,
            tiles_y.max(1) as usize,
            tiles_z.max(1) as usize,
        ];
        let w = if counts == [1, 1, 1] && halo == 0 {
            WorldKind::Whole(World::new(sc))
        } else {
            WorldKind::Tiled(TiledWorld::new(sc, counts, halo.max(1) as usize))
        };
        let h = NEXT.fetch_add(1, Ordering::Relaxed);
        worlds()
            .lock()
            .map_err(|_| "registry unavailable")?
            .insert(h, Arc::new(Mutex::new(w)));
        // SAFETY: checked non-null above.
        unsafe { *output_handle = h };
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_chem_world_close(handle: u64) -> i32 {
    guarded(|| {
        worlds()
            .lock()
            .map_err(|_| "registry unavailable")?
            .remove(&handle)
            .map(|_| 0)
            .ok_or_else(|| "unknown or closed world handle".into())
    })
}

/// Advances the world by `dt_s` seconds with a uniform `wind` (3 doubles,
/// m/s) and `emitter_count` rows of NM_CHEM_EMITTER_WIDTH doubles. Writes the
/// substep count; returns the number of emitters outside the simulated
/// fluid (their output is dropped).
///
/// # Safety
/// Buffers must hold the stated counts; `substeps` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_step(
    handle: u64,
    dt_s: f64,
    wind: *const f64,
    emitters: *const f64,
    emitter_count: u32,
    substeps: *mut u32,
) -> i32 {
    guarded(|| {
        if !(dt_s.is_finite() && dt_s >= 0.0) {
            return Err("dt must be finite and >= 0".into());
        }
        let w3 = unsafe { doubles(wind, 3) }?;
        let rows = unsafe {
            doubles(
                emitters,
                emitter_count as usize * NM_CHEM_EMITTER_WIDTH as usize,
            )
        }?;
        let wk = world(handle)?;
        let mut wk = wk.lock().map_err(|_| "world poisoned")?;
        let ns = wk.scenery().species_count();
        let mut input = FrameInput {
            wind: [w3[0], w3[1], w3[2]],
            emitters: Vec::with_capacity(emitter_count as usize),
        };
        for r in rows.chunks_exact(NM_CHEM_EMITTER_WIDTH as usize) {
            let s = r[0];
            if !(s >= 0.0 && (s as usize) < ns && s.fract() == 0.0) {
                return Err(format!("emitter species {s} out of range"));
            }
            if !r[1..].iter().all(|x| x.is_finite()) || r[4] < 0.0 {
                return Err("emitter position/rate must be finite, rate >= 0".into());
            }
            input.emitters.push(Emitter {
                species: s as usize,
                pos: [r[1], r[2], r[3]],
                rate_mol_s: r[4],
            });
        }
        if !input.wind.iter().all(|x| x.is_finite()) {
            return Err("wind must be finite".into());
        }
        let rep = match &mut *wk {
            WorldKind::Whole(w) => w.step(dt_s, &input),
            WorldKind::Tiled(w) => w.step(dt_s, &input),
        };
        if !substeps.is_null() {
            // SAFETY: checked non-null.
            unsafe { *substeps = rep.substeps };
        }
        Ok(rep.dropped_emitters as i32)
    })
}

/// Samples every species at `count` points (3 doubles each) into `output`
/// (count x species doubles, mol m^-3; NaN where a point is not in simulated
/// fluid). Returns the number of points inside.
///
/// # Safety
/// `points` must hold 3*count doubles and `output` `capacity` doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_sample(
    handle: u64,
    points: *const f64,
    count: u32,
    output: *mut f64,
    capacity: u32,
) -> i32 {
    guarded(|| {
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        let ns = wk.scenery().species_count();
        let need = count as usize * ns;
        if (capacity as usize) < need {
            return Err(format!("output needs {need} doubles"));
        }
        let pts = unsafe { doubles(points, count as usize * 3) }?;
        let out = unsafe { doubles_mut(output, need) }?;
        let mut inside = 0;
        for (k, p) in pts.chunks_exact(3).enumerate() {
            let s = match &*wk {
                WorldKind::Whole(w) => w.sample([p[0], p[1], p[2]]),
                WorldKind::Tiled(w) => w.sample([p[0], p[1], p[2]]),
            };
            match s {
                Some(v) => {
                    out[k * ns..(k + 1) * ns].copy_from_slice(&v);
                    inside += 1;
                }
                None => out[k * ns..(k + 1) * ns].fill(f64::NAN),
            }
        }
        Ok(inside)
    })
}

/// Index of a species id in the world, or -1 with an error.
///
/// # Safety
/// `id` must hold `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_species(handle: u64, id: *const u8, len: u32) -> i32 {
    guarded(|| {
        let id = unsafe { text(id, len) }?;
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        wk.scenery()
            .species_index(&id)
            .map(|i| i as i32)
            .ok_or_else(|| format!("no species {id:?} in this world"))
    })
}

/// 1 if the two points (3 doubles each) are in the same fluid domain, else 0.
///
/// # Safety
/// `a` and `b` must hold 3 doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_connected(handle: u64, a: *const f64, b: *const f64) -> i32 {
    guarded(|| {
        let a = unsafe { doubles(a, 3) }?;
        let b = unsafe { doubles(b, 3) }?;
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        Ok(wk
            .scenery()
            .connected([a[0], a[1], a[2]], [b[0], b[1], b[2]]) as i32)
    })
}

/// The state hash (FNV-1a over every simulated cell's bits).
///
/// # Safety
/// `output` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_hash(handle: u64, output: *mut u64) -> i32 {
    guarded(|| {
        if output.is_null() {
            return Err("null output".into());
        }
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        let h = match &*wk {
            WorldKind::Whole(w) => w.hash(),
            WorldKind::Tiled(w) => w.hash(),
        };
        // SAFETY: checked non-null.
        unsafe { *output = h };
        Ok(0)
    })
}

/// Total amount of each species in the simulated cells (mol).
///
/// # Safety
/// `output` must hold `capacity` doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_amount(handle: u64, output: *mut f64, capacity: u32) -> i32 {
    guarded(|| {
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        let ns = wk.scenery().species_count();
        if (capacity as usize) < ns {
            return Err(format!("output needs {ns} doubles"));
        }
        let out = unsafe { doubles_mut(output, ns) }?;
        for (s, o) in out.iter_mut().enumerate() {
            *o = match &*wk {
                WorldKind::Whole(w) => w.amount(s),
                WorldKind::Tiled(w) => w.amount(s),
            };
        }
        Ok(ns as i32)
    })
}

/// JSON summary of the scenery (cells, domains, sealed faces, species).
///
/// # Safety
/// `output` must hold `capacity` bytes, or be null to query the length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_world_info(handle: u64, output: *mut u8, capacity: u32) -> i32 {
    guarded(|| {
        let wk = world(handle)?;
        let wk = wk.lock().map_err(|_| "world poisoned")?;
        let sc = wk.scenery();
        let v = serde_json::json!({
            "dims": sc.grid().dims,
            "h_m": sc.grid().h,
            "active_cells": sc.active_cells(),
            "components": sc.components,
            "thin_wall_faces": sc.thin_wall_faces,
            "species": sc.spec.species.iter().map(|s| (&s.id, s.diffusivity_m2_s, &s.provenance)).collect::<Vec<_>>(),
            "tiled": matches!(&*wk, WorldKind::Tiled(_)),
        });
        write_out(&v.to_string(), output, capacity)
    })
}

/// Resolves a species from the bundled table: diffusivity in air (m^2/s) and
/// molar mass (kg/mol) at `t_k`, `p_pa`.
///
/// # Safety
/// `id` must hold `len` bytes; outputs must be writable or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_species_resolve(
    id: *const u8,
    len: u32,
    t_k: f64,
    p_pa: f64,
    diffusivity: *mut f64,
    molar_mass: *mut f64,
) -> i32 {
    guarded(|| {
        let id = unsafe { text(id, len) }?;
        let r = SpeciesTable::bundled()
            .resolve(&id, t_k, p_pa)
            .map_err(|e| e.to_string())?;
        // SAFETY: null-checked.
        unsafe {
            if !diffusivity.is_null() {
                *diffusivity = r.diffusivity_m2_s;
            }
            if !molar_mass.is_null() {
                *molar_mass = r.molar_mass_kg_mol;
            }
        }
        Ok(0)
    })
}

/// Saturation vapour pressure of water (Pa) at `t_k` (Wagner & Pruss 1993).
#[unsafe(no_mangle)]
pub extern "C" fn nm_chem_water_saturation_pa(t_k: f64) -> f64 {
    water_saturation_pressure(t_k)
}

/// The saturated vapour concentration (mol m^-3) of a species: water at
/// `t_k`, others at the temperature their vapour pressure was measured at.
/// Returns 0, or 1 when no vapour pressure is sourced.
///
/// # Safety
/// `id` must hold `len` bytes; `output` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_saturated_vapour(
    id: *const u8,
    len: u32,
    t_k: f64,
    output: *mut f64,
) -> i32 {
    guarded(|| {
        let id = unsafe { text(id, len) }?;
        let out = unsafe { doubles_mut(output, 1) }?;
        match saturated_vapour(&SpeciesTable::bundled(), &id, t_k)? {
            Some(c) => {
                out[0] = c;
                Ok(0)
            }
            None => {
                out[0] = 0.0;
                Ok(1)
            }
        }
    })
}

/// JSON of what flies and the open air release, in SI units, each with its
/// provenance (`data/chem/fly_sources.json`).
///
/// # Safety
/// `output` must hold `capacity` bytes, or be null to query the length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_fly_sources(
    t_k: f64,
    p_pa: f64,
    output: *mut u8,
    capacity: u32,
) -> i32 {
    guarded(|| {
        let s = SourcesFile::bundled_fly().resolve(&SpeciesTable::bundled(), t_k, p_pa)?;
        let text = serde_json::to_string(&s).map_err(|e| e.to_string())?;
        write_out(&text, output, capacity)
    })
}

/// Opens the fly receptor bank: the compiled classes plus, when `door_dir`
/// is given, the ORN classes derived from the DoOR tables in that directory.
///
/// # Safety
/// `door_dir` must hold `len` bytes (len 0: no DoOR classes).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_bank_open_fly(
    door_dir: *const u8,
    len: u32,
    t_k: f64,
    p_pa: f64,
    output_handle: *mut u64,
) -> i32 {
    guarded(|| {
        if output_handle.is_null() {
            return Err("null output handle".into());
        }
        let dir = unsafe { text(door_dir, len) }?;
        let mut classes = ReceptorFile::bundled_fly().classes(t_k, p_pa)?;
        let mut report = serde_json::json!({});
        if !dir.is_empty() {
            let door = DoorData::load(Path::new(&dir))?;
            let (orn, rep) =
                derive_orn_classes(&door, &SpeciesTable::bundled(), &DeriveOptions::default())?;
            report["door_used"] = serde_json::json!(rep.used);
            report["door_no_source"] = serde_json::json!(rep.no_source);
            report["door_skipped"] = serde_json::json!(rep.skipped.len());
            // A compiled class with the same id wins over the DoOR one.
            for c in orn {
                if !classes.iter().any(|x| x.id.eq_ignore_ascii_case(&c.id)) {
                    classes.push(c);
                }
            }
        }
        report["classes"] = serde_json::json!(
            classes
                .iter()
                .map(|c| serde_json::json!({
                    "id": c.id,
                    "stimulus": c.stimulus,
                    "ligands": c.ligands.iter().map(|l| &l.ligand).collect::<Vec<_>>(),
                    "speculative": c.speculative(),
                }))
                .collect::<Vec<_>>()
        );
        let n = classes.len();
        let b = Bank {
            classes,
            bound: vec![Vec::new(); n],
            report,
        };
        let h = NEXT.fetch_add(1, Ordering::Relaxed);
        banks()
            .lock()
            .map_err(|_| "registry unavailable")?
            .insert(h, Arc::new(Mutex::new(b)));
        // SAFETY: checked non-null.
        unsafe { *output_handle = h };
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_chem_bank_close(handle: u64) -> i32 {
    guarded(|| {
        banks()
            .lock()
            .map_err(|_| "registry unavailable")?
            .remove(&handle)
            .map(|_| 0)
            .ok_or_else(|| "unknown or closed bank handle".into())
    })
}

/// Index of a class id (case-insensitive), or -1 with an error.
///
/// # Safety
/// `id` must hold `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_bank_class(handle: u64, id: *const u8, len: u32) -> i32 {
    guarded(|| {
        let id = unsafe { text(id, len) }?;
        let b = bank(handle)?;
        let b = b.lock().map_err(|_| "bank poisoned")?;
        b.classes
            .iter()
            .position(|c| c.id.eq_ignore_ascii_case(&id))
            .map(|i| i as i32)
            .ok_or_else(|| format!("no receptor class {id:?}"))
    })
}

/// JSON report of the bank's classes and of what DoOR could not cover.
///
/// # Safety
/// `output` must hold `capacity` bytes, or be null to query the length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_bank_report(handle: u64, output: *mut u8, capacity: u32) -> i32 {
    guarded(|| {
        let b = bank(handle)?;
        let b = b.lock().map_err(|_| "bank poisoned")?;
        write_out(&b.report.to_string(), output, capacity)
    })
}

/// Binds the bank's air ligands to a world's species (call after opening
/// both; a ligand the world lacks reads as zero).
#[unsafe(no_mangle)]
pub extern "C" fn nm_chem_bank_bind(bank_handle: u64, world_handle: u64) -> i32 {
    guarded(|| {
        let w = world(world_handle)?;
        let w = w.lock().map_err(|_| "world poisoned")?;
        let sc = w.scenery().clone();
        drop(w);
        let b = bank(bank_handle)?;
        let mut b = b.lock().map_err(|_| "bank poisoned")?;
        let mut bound = 0;
        let maps: Vec<Vec<Option<usize>>> = b
            .classes
            .iter()
            .map(|c| {
                c.ligands
                    .iter()
                    .map(|l| {
                        let i = sc.species_index(&l.ligand);
                        if i.is_some() {
                            bound += 1;
                        }
                        i
                    })
                    .collect()
            })
            .collect();
        b.bound = maps;
        Ok(bound)
    })
}

fn state_from(st: &[f64]) -> ReceptorState {
    ReceptorState {
        m: st[0],
        started: st[1] != 0.0,
    }
}

fn state_to(s: &ReceptorState, st: &mut [f64]) {
    st[0] = s.m;
    st[1] = if s.started { 1.0 } else { 0.0 };
}

/// Evoked rate (Hz) of an air class from a world sample (`species_count`
/// doubles, mol m^-3, as `nm_chem_world_sample` writes them). `state` is two
/// doubles the caller keeps per neuron (zero-initialised). Returns 0 when
/// the rate is known, 1 when no source covers the stimulus (keep the neuron
/// at its spontaneous rate).
///
/// # Safety
/// `state` must hold 2 doubles, `sample` `species_count` doubles, `evoked`
/// 1 double.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_receptor_air(
    bank_handle: u64,
    class_index: i32,
    state: *mut f64,
    sample: *const f64,
    species_count: u32,
    dt_s: f64,
    evoked: *mut f64,
) -> i32 {
    guarded(|| {
        let b = bank(bank_handle)?;
        let b = b.lock().map_err(|_| "bank poisoned")?;
        let c = b
            .classes
            .get(class_index as usize)
            .ok_or("class index out of range")?;
        if c.stimulus != Stimulus::Air {
            return Err(format!("{} is not an air class", c.id));
        }
        let map = b
            .bound
            .get(class_index as usize)
            .ok_or("bank not bound to a world")?;
        if map.len() != c.ligands.len() {
            return Err("bank not bound to a world".into());
        }
        let s = unsafe { doubles(sample, species_count as usize) }?;
        let st = unsafe { doubles_mut(state, 2) }?;
        let out = unsafe { doubles_mut(evoked, 1) }?;
        let conc = |name: &str| -> f64 {
            c.ligands
                .iter()
                .zip(map)
                .find(|(l, _)| l.ligand == name)
                .and_then(|(_, i)| *i)
                .and_then(|i| s.get(i).copied())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let mut rs = state_from(st);
        let r = c.evoked(&conc, &[], &mut rs, dt_s);
        state_to(&rs, st);
        match r {
            Some(v) => {
                out[0] = v;
                Ok(0)
            }
            None => {
                out[0] = 0.0;
                Ok(1)
            }
        }
    })
}

/// Evoked rate (Hz) of a contact class touching a liquid with `count`
/// solutes: `names` is a comma-separated list, `conc_mol_l` their
/// concentrations in mol/L (water: its activity, 1 for an aqueous surface).
/// Returns 0 when known, 1 when no source covers this liquid.
///
/// # Safety
/// As for `nm_chem_receptor_air`; `names` must hold `len` bytes and
/// `conc_mol_l` `count` doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nm_chem_receptor_contact(
    bank_handle: u64,
    class_index: i32,
    state: *mut f64,
    names: *const u8,
    len: u32,
    conc_mol_l: *const f64,
    count: u32,
    dt_s: f64,
    evoked: *mut f64,
) -> i32 {
    guarded(|| {
        let b = bank(bank_handle)?;
        let b = b.lock().map_err(|_| "bank poisoned")?;
        let c = b
            .classes
            .get(class_index as usize)
            .ok_or("class index out of range")?;
        if c.stimulus != Stimulus::Contact {
            return Err(format!("{} is not a contact class", c.id));
        }
        let names = unsafe { text(names, len) }?;
        let list: Vec<&str> = if names.is_empty() {
            vec![]
        } else {
            names.split(',').map(str::trim).collect()
        };
        if list.len() != count as usize {
            return Err(format!("{} names for {count} concentrations", list.len()));
        }
        let cs = unsafe { doubles(conc_mol_l, count as usize) }?;
        let st = unsafe { doubles_mut(state, 2) }?;
        let out = unsafe { doubles_mut(evoked, 1) }?;
        // mol/L -> mol m^-3, except water activity.
        let conc = |name: &str| -> f64 {
            list.iter()
                .position(|n| *n == name)
                .map(|i| if name == "water" { cs[i] } else { cs[i] * 1e3 })
                .unwrap_or(0.0)
        };
        let present: Vec<&str> = list
            .iter()
            .zip(cs)
            .filter(|(n, v)| **v > 0.0 && **n != "water")
            .map(|(n, _)| *n)
            .collect();
        let mut rs = state_from(st);
        let r = c.evoked(&conc, &present, &mut rs, dt_s);
        state_to(&rs, st);
        match r {
            Some(v) => {
                out[0] = v;
                Ok(0)
            }
            None => {
                out[0] = 0.0;
                Ok(1)
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"{
      "grid": {"origin": [0,0,0], "h": 0.001, "dims": [10, 10, 10]},
      "species": [{"id": "co2", "diffusivity_m2_s": 1.6e-5, "ambient_mol_m3": 0.0165,
                   "initial_mol_m3": 0.0165, "provenance": "test"}],
      "boundary": "no_flux", "temperature_k": 298.15, "pressure_pa": 101325.0
    }"#;

    #[test]
    fn world_and_bank_round_trip() {
        let mut h = 0u64;
        let r = unsafe { nm_chem_world_open(SPEC.as_ptr(), SPEC.len() as u32, 1, 1, 1, 0, &mut h) };
        assert_eq!(r, 0);
        let wind = [0.0; 3];
        let em = [0.0, 0.005, 0.005, 0.005, 1e-10];
        let mut n = 0u32;
        assert_eq!(
            unsafe { nm_chem_world_step(h, 0.05, wind.as_ptr(), em.as_ptr(), 1, &mut n) },
            0
        );
        assert!(n >= 1);
        let p = [0.0055, 0.005, 0.005];
        let mut out = [0.0];
        assert_eq!(
            unsafe { nm_chem_world_sample(h, p.as_ptr(), 1, out.as_mut_ptr(), 1) },
            1
        );
        assert!(out[0] > 0.0165);
        let mut b = 0u64;
        assert_eq!(
            unsafe { nm_chem_bank_open_fly(std::ptr::null(), 0, 298.15, 101_325.0, &mut b) },
            0
        );
        assert!(nm_chem_bank_bind(b, h) >= 1);
        let id = "gr21a_gr63a";
        let ci = unsafe { nm_chem_bank_class(b, id.as_ptr(), id.len() as u32) };
        assert!(ci >= 0);
        let mut st = [0.0, 0.0];
        let mut ev = 0.0;
        let bg = [0.0165];
        // Adapted to the starting background: nothing evoked.
        assert_eq!(
            unsafe { nm_chem_receptor_air(b, ci, st.as_mut_ptr(), bg.as_ptr(), 1, 0.01, &mut ev) },
            0
        );
        assert_eq!(ev, 0.0);
        let puff = [0.0165 * 3.0];
        assert_eq!(
            unsafe {
                nm_chem_receptor_air(b, ci, st.as_mut_ptr(), puff.as_ptr(), 1, 0.001, &mut ev)
            },
            0
        );
        assert!(ev > 10.0, "{ev}");
        let id = "ppk28";
        let wc = unsafe { nm_chem_bank_class(b, id.as_ptr(), id.len() as u32) };
        let names = "water,sucrose";
        let mut st2 = [0.0, 0.0];
        let c = [1.0, 0.1];
        // A sucrose solution: the water cell's response has no source.
        assert_eq!(
            unsafe {
                nm_chem_receptor_contact(
                    b,
                    wc,
                    st2.as_mut_ptr(),
                    names.as_ptr(),
                    names.len() as u32,
                    c.as_ptr(),
                    2,
                    0.01,
                    &mut ev,
                )
            },
            1
        );
        let names = "water";
        assert_eq!(
            unsafe {
                nm_chem_receptor_contact(
                    b,
                    wc,
                    st2.as_mut_ptr(),
                    names.as_ptr(),
                    names.len() as u32,
                    c.as_ptr(),
                    1,
                    0.01,
                    &mut ev,
                )
            },
            0
        );
        assert!((ev - 12.0).abs() < 1e-9);
        assert_eq!(nm_chem_bank_close(b), 0);
        assert_eq!(nm_chem_world_close(h), 0);
        assert!(nm_chem_world_close(h) < 0);
    }

    #[test]
    fn header_declares_every_exported_function() {
        let header = include_str!("../include/nm_chem.h");
        let src = include_str!("lib.rs");
        for line in src.lines() {
            let l = line.trim_start();
            if let Some(rest) = l
                .strip_prefix("pub unsafe extern \"C\" fn ")
                .or_else(|| l.strip_prefix("pub extern \"C\" fn "))
            {
                let name = rest.split('(').next().unwrap();
                assert!(
                    header.contains(&format!(" {name}(")),
                    "{name} missing from nm_chem.h"
                );
            }
        }
    }
}
