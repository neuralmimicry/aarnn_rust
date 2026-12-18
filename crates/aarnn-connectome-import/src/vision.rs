// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Column-reduced optic lobe for the whole-body fly import ([`crate::bio`]).
//!
//! The optic lobe repeats one circuit in about 800 retinotopic columns per
//! eye (73k intrinsic cells in BANC), which the dense runner cannot hold
//! next to the rest of the brain. The import keeps the column circuit at the
//! connectome's resolution in a subset of columns spread evenly over each
//! eye, and every projection neuron that reads the columns:
//!
//! 1. Columns. Each `anchor_type` cell (Mi1: one per medulla column) is a
//!    column. Its position on the medulla sheet comes from its skeleton root
//!    (BANC `root_position`, mostly inside its column) or soma (male CNS),
//!    projected onto the sheet plane (the anchors' two principal axes),
//!    oriented anterior-posterior (u, posterior +) and dorsal-ventral
//!    (v, dorsal +); male CNS anchors with an assigned hexagonal column
//!    (`assignedOlHex1/2`) take the sheet point that column maps to.
//! 2. Membership. The other columnar cells (and the photoreceptors) join
//!    the column with which they exchange the most synapses, propagated from
//!    the anchors (label propagation, at least `min_votes` synapses).
//! 3. Kept columns. `columns_per_eye` complete columns per side by
//!    farthest-point sampling on the sheet; each stands for the columns
//!    nearest to it (its Voronoi cell, `n_columns`).
//! 4. Eye. Each kept column takes one ommatidium of the eye lattice
//!    (`aarnn-ommatidia-lattice-v1`): the sheet and the eye are matched after
//!    standardising both, with the first optic chiasm's inversion (frontal
//!    visual field -> posterior medulla; dorsal stays dorsal).
//! 5. Coarse graining. A kept column's cells represent `n_columns` columns:
//!    their synapses onto non-columnar cells (projection and central cells)
//!    are multiplied by `n_columns`, so a projection neuron receives the
//!    columnar drive of its whole receptive field; synapses between columnar
//!    cells and the inputs of every cell keep their counts.
//! 6. R1-R6. BANC has no outer photoreceptors and most male CNS R1-R6 are
//!    untraced: each kept column's R1-R6 channel drives its own L1/L2/L3 with
//!    the per-terminal template (`r16_template`) times six terminals (neural
//!    superposition). RECONSTRUCTION, NOT CONNECTOME (D43).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dataset::{Dataset, EdgeStore, Kind, Neuron};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisionConfig {
    /// Eye lattice (`aarnn-ommatidia-lattice-v1` JSON), relative to the
    /// working directory or absolute.
    pub lattice: String,
    pub columns_per_eye: usize,
    /// One cell of this type per medulla column (Mi1).
    pub anchor_type: String,
    /// Column cell types kept in every kept column.
    pub columnar_types: Vec<String>,
    /// Columnar types used to place cells in columns but not kept.
    #[serde(default)]
    pub assign_only_types: Vec<String>,
    /// Projection neurons kept whole (they read the columns).
    pub projection_types: Vec<String>,
    /// Synapses per R1-R6 terminal onto each lamina type (male CNS traced
    /// terminals, D43), and terminals per cartridge.
    pub r16_template: BTreeMap<String, f64>,
    pub r16_terminals: f64,
    /// Transmitter of R1-R6 (sign from the import's sign table).
    pub r16_transmitter: String,
    #[serde(default = "five")]
    pub min_votes: u32,
    /// Fraction of `columnar_types` a column needs to be kept.
    #[serde(default = "complete")]
    pub min_complete: f64,
    /// Where a side has fewer than `columns_per_eye` such columns (its
    /// optic lobe only partly typed in the dataset), the threshold steps
    /// down by 0.05 to this floor; the threshold used is reported.
    #[serde(default = "complete_floor")]
    pub min_complete_floor: f64,
    /// Non-spiking column cells (graded membrane, tonic release).
    #[serde(default)]
    pub graded: Vec<GradedClass>,
}

fn five() -> u32 {
    5
}
fn complete() -> f64 {
    0.6
}
fn complete_floor() -> f64 {
    0.35
}

/// A graded (non-spiking) neuron type for columnar cells: they integrate
/// their input on a leaky membrane and release transmitter as a sigmoid of
/// voltage. `tonic_current` sets the resting release.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradedClass {
    pub name: String,
    pub types: Vec<String>,
    pub tonic_current: f64,
    #[serde(default = "tau")]
    pub tau_ms: f64,
    #[serde(default = "rmax")]
    pub release_max_hz: f64,
    #[serde(default)]
    pub why: String,
}

fn tau() -> f64 {
    20.0
}
fn rmax() -> f64 {
    50.0
}

/// One ommatidium of the lattice.
#[derive(Debug, Clone, Copy)]
pub struct Omm {
    pub id: usize,
    pub az: f64,
    pub el: f64,
}

/// Both eyes of an `aarnn-ommatidia-lattice-v1` file (0 left, 1 right).
pub fn load_lattice(path: &Path) -> Result<[Vec<Omm>; 2]> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let v: Value = serde_json::from_str(&text).context("eye lattice JSON")?;
    if v["schema"] != "aarnn-ommatidia-lattice-v1" {
        bail!("{}: not an aarnn-ommatidia-lattice-v1 file", path.display());
    }
    let mut eyes: [Vec<Omm>; 2] = [Vec::new(), Vec::new()];
    for e in v["eyes"].as_array().context("eyes")? {
        let s = match e["side"].as_str() {
            Some("left") => 0,
            Some("right") => 1,
            _ => bail!("eye side must be left or right"),
        };
        for o in e["ommatidia"].as_array().context("ommatidia")? {
            eyes[s].push(Omm {
                id: o["id"].as_u64().context("id")? as usize,
                az: o["az_rad"].as_f64().context("az_rad")?,
                el: o["el_rad"].as_f64().context("el_rad")?,
            });
        }
    }
    if eyes[0].is_empty() || eyes[1].is_empty() {
        bail!("{}: both eyes needed", path.display());
    }
    Ok(eyes)
}

/// A kept column.
#[derive(Debug, Clone)]
pub struct Kept {
    pub omm: usize,
    pub anchor: u32,
    /// Columns (anchors) it stands for, itself included.
    pub n_columns: usize,
    /// Kept cell per columnar type.
    pub cells: BTreeMap<String, u32>,
    pub sheet: [f64; 2],
}

pub struct Plan {
    pub kept: [Vec<Kept>; 2],
    /// Selected columnar cell -> (side, kept index).
    pub columnar: HashMap<u32, (usize, usize)>,
    pub projection: Vec<u32>,
    /// Photoreceptor (extra) -> (side, kept index) when its column is kept.
    pub extra_kept: HashMap<u32, (usize, usize)>,
    /// Extras with a column that is not kept, and without a column.
    pub extra_unkept: usize,
    pub extra_unplaced: usize,
    /// Graded class name per selected columnar cell.
    pub graded: HashMap<u32, String>,
    pub report: Value,
}

impl Plan {
    /// Coarse-graining gain of a selected columnar cell or routed extra.
    pub fn gain(&self, i: u32) -> Option<f64> {
        let (s, k) = self.columnar.get(&i).or_else(|| self.extra_kept.get(&i))?;
        Some(self.kept[*s][*k].n_columns as f64)
    }
}

fn side_index(n: &Neuron) -> Option<usize> {
    match n.side.as_deref() {
        Some("left") => Some(0),
        Some("right") => Some(1),
        _ => None,
    }
}

pub(crate) fn type_in(n: &Neuron, fields: &[String], types: &[String]) -> Option<String> {
    for f in fields {
        if let Some(v) = n.field(f) {
            for t in v.split([',', ';']).map(str::trim) {
                if let Some(w) = types.iter().find(|w| *w == t) {
                    return Some(w.clone());
                }
            }
        }
    }
    None
}

/// Eigenvectors of a symmetric 3x3 matrix (Jacobi), columns sorted by
/// decreasing eigenvalue.
fn eigen3(mut a: [[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..64 {
        let (mut p, mut q, mut big) = (0, 1, 0.0);
        for i in 0..3 {
            for j in i + 1..3 {
                if a[i][j].abs() > big {
                    big = a[i][j].abs();
                    p = i;
                    q = j;
                }
            }
        }
        if big < 1e-12 * (a[0][0].abs() + a[1][1].abs() + a[2][2].abs() + 1e-300) {
            break;
        }
        let theta = 0.5 * (2.0 * a[p][q]).atan2(a[q][q] - a[p][p]);
        let (c, s) = (theta.cos(), theta.sin());
        for k in 0..3 {
            let (akp, akq) = (a[k][p], a[k][q]);
            a[k][p] = c * akp - s * akq;
            a[k][q] = s * akp + c * akq;
        }
        for k in 0..3 {
            let (apk, aqk) = (a[p][k], a[q][k]);
            a[p][k] = c * apk - s * aqk;
            a[q][k] = s * apk + c * aqk;
        }
        for row in &mut v {
            let (vp, vq) = (row[p], row[q]);
            row[p] = c * vp - s * vq;
            row[q] = s * vp + c * vq;
        }
    }
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&x, &y| {
        a[y][y]
            .partial_cmp(&a[x][x])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let vals = [a[idx[0]][idx[0]], a[idx[1]][idx[1]], a[idx[2]][idx[2]]];
    let mut vecs = [[0.0; 3]; 3];
    for (c, &i) in idx.iter().enumerate() {
        for r in 0..3 {
            vecs[c][r] = v[r][i];
        }
    }
    (vals, vecs)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(a: [f64; 3]) -> [f64; 3] {
    let n = dot(a, a).sqrt().max(1e-300);
    [a[0] / n, a[1] / n, a[2] / n]
}

/// Body axes in a release's coordinates: (posterior, dorsal) unit vectors.
/// BANC: y runs anterior -> posterior (brain to nerve cord), z ventral ->
/// dorsal (Kenyon cell somata lie at higher y and z than the antennal-lobe
/// ORN terminals). Male CNS: z anterior -> posterior, y dorsal -> ventral
/// (KC somata at lower y and higher z than the AL projection neurons').
pub fn body_axes(kind: Kind) -> ([f64; 3], [f64; 3]) {
    match kind {
        Kind::Banc => ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        Kind::MaleCns => ([0.0, 0.0, 1.0], [0.0, -1.0, 0.0]),
    }
}

/// Standardise 2D points (zero mean, unit SD per axis).
fn standardise(p: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let n = p.len().max(1) as f64;
    let mut m = [0.0; 2];
    for q in p {
        m[0] += q[0] / n;
        m[1] += q[1] / n;
    }
    let mut sd = [0.0; 2];
    for q in p {
        sd[0] += (q[0] - m[0]).powi(2) / n;
        sd[1] += (q[1] - m[1]).powi(2) / n;
    }
    let sd = [sd[0].sqrt().max(1e-12), sd[1].sqrt().max(1e-12)];
    p.iter()
        .map(|q| [(q[0] - m[0]) / sd[0], (q[1] - m[1]) / sd[1]])
        .collect()
}

fn d2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

/// Least-squares affine map hex -> sheet (u, v) over the anchors that have
/// both; None when fewer than 10.
fn fit_hex(pairs: &[([f64; 2], [f64; 2])]) -> Option<[[f64; 3]; 2]> {
    if pairs.len() < 10 {
        return None;
    }
    // normal equations for [h1 h2 1] -> u and -> v
    let mut ata = [[0.0; 3]; 3];
    let mut atb = [[0.0; 3]; 2];
    for (h, s) in pairs {
        let x = [h[0], h[1], 1.0];
        for i in 0..3 {
            for j in 0..3 {
                ata[i][j] += x[i] * x[j];
            }
            atb[0][i] += x[i] * s[0];
            atb[1][i] += x[i] * s[1];
        }
    }
    let solve = |b: [f64; 3]| -> Option<[f64; 3]> {
        let m = ata;
        let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        if det.abs() < 1e-12 {
            return None;
        }
        let mut out = [0.0; 3];
        for (c, o) in out.iter_mut().enumerate() {
            let mut mm = m;
            for r in 0..3 {
                mm[r][c] = b[r];
            }
            let dc = mm[0][0] * (mm[1][1] * mm[2][2] - mm[1][2] * mm[2][1])
                - mm[0][1] * (mm[1][0] * mm[2][2] - mm[1][2] * mm[2][0])
                + mm[0][2] * (mm[1][0] * mm[2][1] - mm[1][1] * mm[2][0]);
            *o = dc / det;
        }
        Some(out)
    };
    Some([solve(atb[0])?, solve(atb[1])?])
}

/// Build the column-reduced optic lobe. `extras` are photoreceptor
/// candidates to place in columns; `eligible` filters proofread cells.
pub fn plan(
    cfg: &VisionConfig,
    ds: &Dataset,
    es: &EdgeStore,
    type_fields: &[String],
    eligible: &dyn Fn(&Neuron) -> bool,
    extras: &[u32],
) -> Result<Plan> {
    let lattice = load_lattice(Path::new(&cfg.lattice))?;
    let mut place_types = cfg.columnar_types.clone();
    place_types.extend(cfg.assign_only_types.iter().cloned());
    if !place_types.contains(&cfg.anchor_type) {
        bail!(
            "vision: anchor_type {} must be a columnar type",
            cfg.anchor_type
        );
    }

    // Visual set: columnar cells (typed, sided) and the extras.
    let mut vtype: HashMap<u32, String> = HashMap::new();
    let mut vside: HashMap<u32, usize> = HashMap::new();
    for (i, n) in ds.neurons.iter().enumerate() {
        if !eligible(n) {
            continue;
        }
        let Some(s) = side_index(n) else { continue };
        if let Some(t) = type_in(n, type_fields, &place_types) {
            vtype.insert(i as u32, t);
            vside.insert(i as u32, s);
        }
    }
    let extra_set: HashSet<u32> = extras.iter().copied().collect();
    for &i in extras {
        if let Some(s) = side_index(&ds.neurons[i as usize]) {
            vside.insert(i, s);
        }
    }
    // Undirected synapse counts within the visual set (same side).
    let mut adj: HashMap<u32, HashMap<u32, u32>> = HashMap::new();
    for e in 0..es.len() {
        let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
        let (Some(sa), Some(sb)) = (vside.get(&a), vside.get(&b)) else {
            continue;
        };
        if sa != sb || a == b {
            continue;
        }
        *adj.entry(a).or_default().entry(b).or_default() += c;
        *adj.entry(b).or_default().entry(a).or_default() += c;
    }

    let (ap, dv) = body_axes(ds.kind);
    let mut kept: [Vec<Kept>; 2] = [Vec::new(), Vec::new()];
    let mut columnar: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut extra_kept: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut extra_unkept = 0usize;
    let mut extra_unplaced = 0usize;
    let mut side_reports = Vec::new();
    for side in 0..2usize {
        // 1. Anchors and their sheet points.
        let mut anchors: Vec<u32> = vtype
            .iter()
            .filter(|(i, t)| **t == cfg.anchor_type && vside[*i] == side)
            .map(|(i, _)| *i)
            .collect();
        anchors.sort_by_key(|&i| ds.neurons[i as usize].id);
        let point = |i: u32| -> Option<[f64; 3]> {
            let n = &ds.neurons[i as usize];
            n.root_nm.or(n.position_nm)
        };
        let anchors: Vec<u32> = anchors
            .into_iter()
            .filter(|&i| point(i).is_some())
            .collect();
        if anchors.len() < cfg.columns_per_eye.max(8) {
            bail!(
                "vision: side {side}: {} {} anchors with a position (need at least {})",
                anchors.len(),
                cfg.anchor_type,
                cfg.columns_per_eye.max(8)
            );
        }
        let pts: Vec<[f64; 3]> = anchors.iter().map(|&i| point(i).unwrap()).collect();
        let n = pts.len() as f64;
        let mut mean = [0.0; 3];
        for p in &pts {
            for k in 0..3 {
                mean[k] += p[k] / n;
            }
        }
        let mut cov = [[0.0; 3]; 3];
        for p in &pts {
            for r in 0..3 {
                for c in 0..3 {
                    cov[r][c] += (p[r] - mean[r]) * (p[c] - mean[c]) / n;
                }
            }
        }
        let (evals, evecs) = eigen3(cov);
        let normal = evecs[2];
        let u_axis = unit({
            let k = dot(ap, normal);
            [
                ap[0] - k * normal[0],
                ap[1] - k * normal[1],
                ap[2] - k * normal[2],
            ]
        });
        let mut v_axis = unit(cross(normal, u_axis));
        if dot(v_axis, dv) < 0.0 {
            v_axis = [-v_axis[0], -v_axis[1], -v_axis[2]];
        }
        let mut sheet: Vec<[f64; 2]> = pts
            .iter()
            .map(|p| {
                let d = [p[0] - mean[0], p[1] - mean[1], p[2] - mean[2]];
                [dot(d, u_axis), dot(d, v_axis)]
            })
            .collect();
        // Male CNS: assigned hex columns, mapped onto the sheet.
        let pairs: Vec<([f64; 2], [f64; 2])> = anchors
            .iter()
            .zip(&sheet)
            .filter_map(|(&i, s)| ds.neurons[i as usize].ol_hex.map(|h| (h, *s)))
            .collect();
        let hex_fit = fit_hex(&pairs);
        let mut from_hex = 0usize;
        if let Some(f) = hex_fit {
            for (k, &i) in anchors.iter().enumerate() {
                if let Some(h) = ds.neurons[i as usize].ol_hex {
                    sheet[k] = [
                        f[0][0] * h[0] + f[0][1] * h[1] + f[0][2],
                        f[1][0] * h[0] + f[1][1] * h[1] + f[1][2],
                    ];
                    from_hex += 1;
                }
            }
        }
        let sheet_std = standardise(&sheet);

        // 2. Label propagation from the anchors.
        let mut col: HashMap<u32, usize> = HashMap::new();
        for (k, &i) in anchors.iter().enumerate() {
            col.insert(i, k);
        }
        let mut members: Vec<u32> = vside
            .iter()
            .filter(|(i, s)| **s == side && !col.contains_key(*i))
            .filter(|(i, _)| {
                vtype.get(*i).is_some_and(|t| *t != cfg.anchor_type) || extra_set.contains(*i)
            })
            .map(|(i, _)| *i)
            .collect();
        members.sort_by_key(|&i| ds.neurons[i as usize].id);
        let mut votes_for: HashMap<u32, u32> = HashMap::new();
        for _pass in 0..8 {
            let mut changes: Vec<(u32, usize, u32)> = Vec::new();
            for &i in &members {
                let Some(nb) = adj.get(&i) else { continue };
                let mut tally: BTreeMap<usize, u32> = BTreeMap::new();
                for (j, c) in nb {
                    // extras vote only through columnar cells
                    if extra_set.contains(j) {
                        continue;
                    }
                    if let Some(&k) = col.get(j) {
                        *tally.entry(k).or_default() += *c;
                    }
                }
                let best = tally.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)));
                if let Some((&k, &c)) = best
                    && c >= cfg.min_votes
                    && col.get(&i) != Some(&k)
                {
                    changes.push((i, k, c));
                }
            }
            if changes.is_empty() {
                break;
            }
            for (i, k, c) in changes {
                col.insert(i, k);
                votes_for.insert(i, c);
            }
        }

        // 3. Column contents: best cell per type.
        let mut cells: Vec<BTreeMap<String, (u32, u32)>> = vec![BTreeMap::new(); anchors.len()];
        for (k, &i) in anchors.iter().enumerate() {
            cells[k].insert(cfg.anchor_type.clone(), (i, u32::MAX));
        }
        let mut placed_by_type: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for (i, t) in &vtype {
            if vside[i] != side || !cfg.columnar_types.contains(t) {
                continue;
            }
            let e = placed_by_type.entry(t.clone()).or_default();
            e.0 += 1;
            if let Some(&k) = col.get(i) {
                e.1 += 1;
                if *t == cfg.anchor_type {
                    continue;
                }
                let v = votes_for.get(i).copied().unwrap_or(0);
                let slot = cells[k].entry(t.clone()).or_insert((*i, v));
                if v > slot.1
                    || (v == slot.1 && ds.neurons[*i as usize].id < ds.neurons[slot.0 as usize].id)
                {
                    *slot = (*i, v);
                }
            }
        }
        let ntypes = cfg.columnar_types.len() as f64;
        let completeness: Vec<f64> = cells
            .iter()
            .map(|c| {
                cfg.columnar_types
                    .iter()
                    .filter(|t| c.contains_key(*t))
                    .count() as f64
                    / ntypes
            })
            .collect();

        // 4. Kept columns: farthest-point sampling among complete columns.
        let floor = cfg.min_complete_floor.min(cfg.min_complete);
        let mut threshold = cfg.min_complete;
        let mut cand: Vec<usize>;
        loop {
            cand = (0..anchors.len())
                .filter(|&k| completeness[k] >= threshold - 1e-9)
                .collect();
            if cand.len() >= cfg.columns_per_eye || threshold - 0.05 < floor - 1e-9 {
                break;
            }
            threshold -= 0.05;
        }
        let mut complete_hist = [0usize; 10];
        for &c in &completeness {
            complete_hist[((c * 10.0) as usize).min(9)] += 1;
        }
        let want = cfg.columns_per_eye.min(cand.len());
        let mut picked: Vec<usize> = Vec::with_capacity(want);
        if want > 0 {
            let first = *cand
                .iter()
                .min_by(|&&a, &&b| {
                    d2(sheet_std[a], [0.0, 0.0])
                        .partial_cmp(&d2(sheet_std[b], [0.0, 0.0]))
                        .unwrap()
                        .then(a.cmp(&b))
                })
                .unwrap();
            picked.push(first);
            let mut mind: Vec<f64> = cand
                .iter()
                .map(|&k| d2(sheet_std[k], sheet_std[first]))
                .collect();
            while picked.len() < want {
                let (ci, _) = mind
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap().then(b.0.cmp(&a.0)))
                    .unwrap();
                let k = cand[ci];
                picked.push(k);
                for (m, &c) in mind.iter_mut().zip(&cand) {
                    *m = m.min(d2(sheet_std[c], sheet_std[k]));
                }
            }
        }
        // Voronoi on the sheet: every column to its nearest kept column.
        let mut n_cols = vec![0usize; picked.len()];
        for k in 0..anchors.len() {
            let (j, _) = picked
                .iter()
                .enumerate()
                .map(|(j, &p)| (j, d2(sheet_std[k], sheet_std[p])))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap().then(a.0.cmp(&b.0)))
                .unwrap();
            n_cols[j] += 1;
        }

        // 5. Ommatidia: frontal field -> posterior medulla, dorsal -> dorsal.
        let eye = &lattice[side];
        let eye_pts: Vec<[f64; 2]> = eye
            .iter()
            .map(|o| {
                let frontal = if side == 0 { -o.az } else { o.az };
                [frontal, o.el]
            })
            .collect();
        let eye_std = standardise(&eye_pts);
        let mut pairs: Vec<(f64, usize, usize)> = Vec::with_capacity(picked.len() * eye.len());
        for (j, &k) in picked.iter().enumerate() {
            for (o, e) in eye_std.iter().enumerate() {
                pairs.push((d2(sheet_std[k], *e), j, o));
            }
        }
        pairs.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap()
                .then(a.1.cmp(&b.1))
                .then(a.2.cmp(&b.2))
        });
        let mut omm_of: Vec<Option<usize>> = vec![None; picked.len()];
        let mut used = vec![false; eye.len()];
        let mut match_err = Vec::new();
        for (d, j, o) in pairs {
            if omm_of[j].is_some() || used[o] {
                continue;
            }
            omm_of[j] = Some(o);
            used[o] = true;
            match_err.push(d.sqrt());
        }
        for (j, &k) in picked.iter().enumerate() {
            let cells_k: BTreeMap<String, u32> =
                cells[k].iter().map(|(t, (i, _))| (t.clone(), *i)).collect();
            let kidx = kept[side].len();
            for &i in cells_k.values() {
                columnar.insert(i, (side, kidx));
            }
            kept[side].push(Kept {
                omm: eye[omm_of[j].unwrap()].id,
                anchor: anchors[k],
                n_columns: n_cols[j],
                cells: cells_k,
                sheet: sheet[k],
            });
        }
        // 6. Extras (photoreceptors) in kept columns.
        let anchor_kept: HashMap<usize, usize> =
            picked.iter().enumerate().map(|(j, &k)| (k, j)).collect();
        let mut ex_side = [0usize; 3];
        for &i in extras {
            if vside.get(&i) != Some(&side) {
                continue;
            }
            match col.get(&i).map(|k| anchor_kept.get(k)) {
                Some(Some(&j)) => {
                    extra_kept.insert(i, (side, j));
                    ex_side[0] += 1;
                }
                Some(None) => {
                    extra_unkept += 1;
                    ex_side[1] += 1;
                }
                None => {
                    extra_unplaced += 1;
                    ex_side[2] += 1;
                }
            }
        }
        // Retinotopy check: how far apart (on the sheet, in columns) the cells
        // of one kept column are from their anchor, by type.
        let mut gains: Vec<usize> = n_cols.clone();
        gains.sort();
        let per_type_kept: BTreeMap<String, usize> = cfg
            .columnar_types
            .iter()
            .map(|t| {
                (
                    t.clone(),
                    kept[side]
                        .iter()
                        .filter(|k| k.cells.contains_key(t))
                        .count(),
                )
            })
            .collect();
        let mut me = match_err.clone();
        me.sort_by(|a, b| a.partial_cmp(b).unwrap());
        side_reports.push(json!({
            "side": if side == 0 { "left" } else { "right" },
            "anchors": anchors.len(),
            "anchors_sheet_from_hex": from_hex,
            "sheet_pca_sd_um": [evals[0].sqrt() / 1e3, evals[1].sqrt() / 1e3, evals[2].sqrt() / 1e3],
            "columnar_cells_placed": placed_by_type.iter().map(|(t, (all, p))| (t.clone(), json!([all, p]))).collect::<BTreeMap<_, _>>(),
            "complete_columns": cand.len(),
            "completeness_threshold": threshold,
            "completeness_histogram_deciles": complete_hist,
            "kept_columns": picked.len(),
            "columns_per_kept_column": {"min": gains.first(), "median": gains.get(gains.len() / 2), "max": gains.last()},
            "kept_cells_per_type": per_type_kept,
            "eye_match_distance_sd": {"median": me.get(me.len() / 2), "max": me.last()},
            "photoreceptors": {"in_kept_columns": ex_side[0], "column_not_kept": ex_side[1], "no_column": ex_side[2]},
            "kept": kept[side].iter().map(|k| json!({"ommatidium": k.omm, "anchor_id": ds.neurons[k.anchor as usize].id, "n_columns": k.n_columns, "sheet_um": [k.sheet[0] / 1e3, k.sheet[1] / 1e3], "cells": k.cells.len()})).collect::<Vec<_>>(),
        }));
    }

    // Projection neurons, whole.
    let mut projection: Vec<u32> = Vec::new();
    let mut proj_types: BTreeMap<String, usize> = BTreeMap::new();
    for (i, n) in ds.neurons.iter().enumerate() {
        if !eligible(n) || columnar.contains_key(&(i as u32)) {
            continue;
        }
        if let Some(t) = type_in(n, type_fields, &cfg.projection_types) {
            projection.push(i as u32);
            *proj_types.entry(t).or_default() += 1;
        }
    }
    projection.sort_by_key(|&i| ds.neurons[i as usize].id);

    let mut graded: HashMap<u32, String> = HashMap::new();
    for (&i, _) in &columnar {
        if let Some(t) = vtype.get(&i)
            && let Some(g) = cfg.graded.iter().find(|g| g.types.contains(t))
        {
            graded.insert(i, g.name.clone());
        }
    }
    let report = json!({
        "method": "column-reduced optic lobe (vision.rs): Mi1-anchored columns, label propagation, farthest-point kept columns, chiasm-inverted eye match, Voronoi coarse-graining gain on columnar -> non-columnar synapses, R1-R6 template (reconstruction, D43)",
        "lattice": cfg.lattice,
        "columns_per_eye": cfg.columns_per_eye,
        "sides": side_reports,
        "columnar_cells_kept": columnar.len(),
        "projection_cells": projection.len(),
        "projection_types": proj_types,
        "graded_cells": graded.len(),
        "photoreceptors_routed": extra_kept.len(),
        "photoreceptors_column_not_kept": extra_unkept,
        "photoreceptors_without_column": extra_unplaced,
    });
    Ok(Plan {
        kept,
        columnar,
        projection,
        extra_kept,
        extra_unkept,
        extra_unplaced,
        graded,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eigen3_sorts_axes_by_variance() {
        let (vals, vecs) = eigen3([[1.0, 0.0, 0.0], [0.0, 9.0, 0.0], [0.0, 0.0, 4.0]]);
        assert!((vals[0] - 9.0).abs() < 1e-9 && (vals[2] - 1.0).abs() < 1e-9);
        assert!(vecs[0][1].abs() > 0.999 && vecs[2][0].abs() > 0.999);
    }

    #[test]
    fn hex_fit_recovers_an_affine_map() {
        let pairs: Vec<([f64; 2], [f64; 2])> = (0..30)
            .map(|k| {
                let h = [(k % 6) as f64, (k / 6) as f64];
                (h, [2.0 * h[0] - h[1] + 5.0, 0.5 * h[1] + 1.0])
            })
            .collect();
        let f = fit_hex(&pairs).unwrap();
        assert!(
            (f[0][0] - 2.0).abs() < 1e-9
                && (f[0][1] + 1.0).abs() < 1e-9
                && (f[0][2] - 5.0).abs() < 1e-9
        );
        assert!((f[1][1] - 0.5).abs() < 1e-9 && (f[1][2] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn standardised_points_have_unit_spread() {
        let s = standardise(&[[0.0, 10.0], [2.0, 30.0], [4.0, 20.0]]);
        let m: f64 = s.iter().map(|p| p[0]).sum::<f64>() / 3.0;
        let v: f64 = s.iter().map(|p| p[1] * p[1]).sum::<f64>() / 3.0;
        assert!(m.abs() < 1e-12 && (v - 1.0).abs() < 1e-9);
    }
}
