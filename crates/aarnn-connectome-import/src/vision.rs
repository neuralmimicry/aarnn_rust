// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Complete optic lobe for the whole-body fly import ([`crate::bio`]):
//! every optic-lobe cell is a network neuron (the import keeps every cell of
//! the connectome); this module only places the eye's input onto it.
//!
//! 1. Columns. Each `anchor_type` cell (Mi1: one per medulla column) is a
//!    column. Its position on the medulla sheet comes from its skeleton root
//!    (BANC `root_position`, mostly inside its column) or soma (male CNS),
//!    projected onto the sheet plane (the anchors' two principal axes),
//!    oriented anterior-posterior (u, posterior +) and dorsal-ventral
//!    (v, dorsal +); male CNS anchors with an assigned hexagonal column
//!    (`assignedOlHex1/2`) take the sheet point that column maps to.
//! 2. Membership. The other `place_types` cells (and the photoreceptors)
//!    join the column with which they exchange the most synapses, propagated
//!    from the anchors (label propagation, at least `min_votes` synapses).
//! 3. Eye. EVERY column is matched to the eye lattice
//!    (`aarnn-ommatidia-lattice-v1`), one-to-one and greedy by distance after
//!    standardising the sheet and the eye, with the first optic chiasm's
//!    inversion (frontal visual field -> posterior medulla; dorsal stays
//!    dorsal). The medulla has about 780-880 columns per side and the lattice
//!    721 ommatidia: columns without an ommatidium get no eye channel (their
//!    cells stay in the network and are reported), and their photoreceptors
//!    are reported as unrouted.
//! 4. R1-R6. BANC has no outer photoreceptors and most male CNS R1-R6 are
//!    untraced: each column with an ommatidium has an R1-R6 channel that
//!    drives that column's L1/L2/L3 with the per-terminal template
//!    (`r16_template`) times six terminals (neural superposition).
//!    RECONSTRUCTION, NOT CONNECTOME (D43): no neuron is invented; the
//!    reconstructed synapses are input entries, counted apart from the
//!    connectome's in the import report.
//! 5. Graded cells. [`graded_class`] names the non-spiking class of any
//!    neuron of the dataset (lamina, medulla and lobula columns,
//!    photoreceptors), not only of column members.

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
    /// One cell of this type per medulla column (Mi1).
    pub anchor_type: String,
    /// Column cell types that place cells (and photoreceptors) in columns by
    /// their synapses, and whose per-column cell the R1-R6 template drives.
    /// Placement only: every cell of every type is in the network.
    pub place_types: Vec<String>,
    /// Cell types whose input is broken down by presynaptic type in the
    /// import report (report only; e.g. the visual projection neurons).
    #[serde(default)]
    pub report_types: Vec<String>,
    /// Synapses per R1-R6 terminal onto each lamina type (male CNS traced
    /// terminals, D43), and terminals per cartridge.
    pub r16_template: BTreeMap<String, f64>,
    pub r16_terminals: f64,
    /// Transmitter of R1-R6 (sign from the import's sign table).
    pub r16_transmitter: String,
    #[serde(default = "five")]
    pub min_votes: u32,
    /// Non-spiking neuron classes (graded membrane, tonic release).
    #[serde(default)]
    pub graded: Vec<GradedClass>,
}

fn five() -> u32 {
    5
}

/// A graded (non-spiking) neuron class: its cells integrate their input on a
/// leaky membrane and release transmitter as a sigmoid of voltage;
/// `tonic_current` sets the resting release. A cell belongs to the class
/// when its type is one of `types` or starts with one of `type_prefixes`
/// and, if `super_classes` is set, its super class is one of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradedClass {
    pub name: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub type_prefixes: Vec<String>,
    #[serde(default)]
    pub super_classes: Vec<String>,
    pub tonic_current: f64,
    #[serde(default = "tau")]
    pub tau_ms: f64,
    #[serde(default = "rmax")]
    pub release_max_hz: f64,
    /// Graded status assumed (no intracellular recording of these types).
    #[serde(default)]
    pub assumed: bool,
    #[serde(default)]
    pub why: String,
}

fn tau() -> f64 {
    20.0
}
fn rmax() -> f64 {
    50.0
}

impl GradedClass {
    /// Whether `n` belongs to the class: one of its super classes (if any
    /// are given) and one of its types or type prefixes in a type field. A
    /// class with super classes and no types is the whole super class.
    pub fn matches(&self, n: &Neuron, type_fields: &[String]) -> bool {
        if !self.super_classes.is_empty() && !self.super_classes.contains(&n.super_class) {
            return false;
        }
        if self.types.is_empty() && self.type_prefixes.is_empty() {
            return !self.super_classes.is_empty();
        }
        type_fields.iter().any(|f| {
            n.field(f).is_some_and(|v| {
                v.split([',', ';']).map(str::trim).any(|t| {
                    self.types.iter().any(|w| w == t)
                        || self.type_prefixes.iter().any(|p| t.starts_with(p.as_str()))
                })
            })
        })
    }
}

/// The graded class of `n`, the first class in `cfg.graded` order that
/// matches it.
pub fn graded_class<'a>(
    cfg: &'a VisionConfig,
    n: &Neuron,
    type_fields: &[String],
) -> Option<&'a GradedClass> {
    cfg.graded.iter().find(|g| g.matches(n, type_fields))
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

/// One medulla column.
#[derive(Debug, Clone)]
pub struct Column {
    /// Lattice ommatidium id, None when the eye has none left for it.
    pub omm: Option<usize>,
    pub anchor: u32,
    /// The column's cell per place type (the best-voted member).
    pub cells: BTreeMap<String, u32>,
    /// Every cell placed in the column, by type (place types and
    /// photoreceptors): the best-voted member first, then by id.
    pub members: BTreeMap<String, Vec<u32>>,
    /// Eye channel per receptor group (`r16`, `r7`, `r8`), set by the bio
    /// layout once the channels exist.
    pub channels: BTreeMap<&'static str, u32>,
    /// Neighbouring columns of the same eye (indices): the six nearest on
    /// the sheet, within twice the median sixth-neighbour distance.
    pub neighbours: Vec<usize>,
    pub sheet: [f64; 2],
}

pub struct Plan {
    pub columns: [Vec<Column>; 2],
    /// Ommatidia per eye in the lattice.
    pub ommatidia: [usize; 2],
    /// Photoreceptor (extra) -> (side, column index).
    pub extra_column: HashMap<u32, (usize, usize)>,
    pub report: Value,
}

impl Plan {
    /// Per eye, every column's cells by type (dataset ids, the best-voted
    /// first), its ommatidium, sheet position, hex coordinate (when the
    /// dataset assigns one) and eye channels: the column template.
    pub fn column_cells(&self, ds: &Dataset, label: &dyn Fn(u32) -> String) -> [Value; 2] {
        let side = |s: usize| -> Value {
            self.columns[s]
                .iter()
                .enumerate()
                .map(|(k, c)| {
                    let anchor = &ds.neurons[c.anchor as usize];
                    json!({
                        "column": k,
                        "ommatidium": c.omm,
                        "anchor_id": anchor.id,
                        "hex": anchor.ol_hex,
                        "sheet_um": [c.sheet[0] / 1e3, c.sheet[1] / 1e3],
                        "neighbours": c.neighbours,
                        "cells": c.members.iter().map(|(t, v)| (t.clone(), v.iter().map(|&i| ds.neurons[i as usize].id).collect::<Vec<_>>())).collect::<BTreeMap<_, _>>(),
                        "channels": c.channels.iter().map(|(r, &ch)| (r.to_string(), json!(label(ch)))).collect::<BTreeMap<_, _>>(),
                    })
                })
                .collect()
        };
        [side(0), side(1)]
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

/// Place the eye onto the complete optic lobe. `extras` are photoreceptor
/// candidates to place in columns.
pub fn plan(
    cfg: &VisionConfig,
    ds: &Dataset,
    es: &EdgeStore,
    type_fields: &[String],
    extras: &[u32],
) -> Result<Plan> {
    let lattice = load_lattice(Path::new(&cfg.lattice))?;
    let place_types = cfg.place_types.clone();
    if !place_types.contains(&cfg.anchor_type) {
        bail!(
            "vision: anchor_type {} must be a place type",
            cfg.anchor_type
        );
    }

    // Visual set: place-type cells (sided) and the extras.
    let mut vtype: HashMap<u32, String> = HashMap::new();
    let mut vside: HashMap<u32, usize> = HashMap::new();
    for (i, n) in ds.neurons.iter().enumerate() {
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
    // Undirected synapse counts within the visual set (same side), and the
    // directed ones between place-type cells (column template).
    let mut adj: HashMap<u32, HashMap<u32, u32>> = HashMap::new();
    let mut directed: HashMap<(u32, u32), u32> = HashMap::new();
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
        if vtype.contains_key(&a) && vtype.contains_key(&b) {
            *directed.entry((a, b)).or_default() += c;
        }
    }
    // Column template: per (pre type, post type), synapses onto each
    // column's post cell from the pre type's cell of the same column and of
    // each neighbouring column (sums and counts, both sides).
    let mut template: BTreeMap<(String, String), [f64; 4]> = BTreeMap::new();

    let (ap, dv) = body_axes(ds.kind);
    let mut columns: [Vec<Column>; 2] = [Vec::new(), Vec::new()];
    let mut extra_column: HashMap<u32, (usize, usize)> = HashMap::new();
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
        let anchors_all = anchors.len();
        let anchors: Vec<u32> = anchors
            .into_iter()
            .filter(|&i| point(i).is_some())
            .collect();
        if anchors.len() < 8 {
            bail!(
                "vision: side {side}: {} {} anchors with a position (need at least 8)",
                anchors.len(),
                cfg.anchor_type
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
                    // extras vote only through column cells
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

        // 3. Column contents: the best-voted cell per place type.
        let mut cells: Vec<BTreeMap<String, (u32, u32)>> = vec![BTreeMap::new(); anchors.len()];
        for (k, &i) in anchors.iter().enumerate() {
            cells[k].insert(cfg.anchor_type.clone(), (i, u32::MAX));
        }
        let mut placed_by_type: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for (i, t) in &vtype {
            if vside[i] != side {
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
        // Every member of every column, by type (photoreceptors by their
        // own type), the best-voted first.
        let mut members_of: Vec<BTreeMap<String, Vec<u32>>> = vec![BTreeMap::new(); anchors.len()];
        for (i, t) in &vtype {
            if vside[i] == side
                && let Some(&k) = col.get(i)
            {
                members_of[k].entry(t.clone()).or_default().push(*i);
            }
        }
        for &i in extras {
            if vside.get(&i) == Some(&side)
                && let Some(&k) = col.get(&i)
            {
                let n = &ds.neurons[i as usize];
                let t = type_fields
                    .iter()
                    .find_map(|f| n.field(f).filter(|v| !v.is_empty()))
                    .unwrap_or("photoreceptor");
                members_of[k].entry(t.to_string()).or_default().push(i);
            }
        }
        for (k, m) in members_of.iter_mut().enumerate() {
            for (t, v) in m.iter_mut() {
                let first = cells[k].get(t).map(|c| c.0);
                v.sort_by_key(|&i| (Some(i) != first, ds.neurons[i as usize].id));
            }
        }
        // Column template: neighbours are the six nearest columns on the
        // sheet, within twice the median sixth-neighbour distance.
        let mut neighbours_of: Vec<Vec<usize>> = vec![Vec::new(); anchors.len()];
        {
            let n = anchors.len();
            let nn: Vec<Vec<(f64, usize)>> = (0..n)
                .map(|a| {
                    let mut d: Vec<(f64, usize)> = (0..n)
                        .filter(|&b| b != a)
                        .map(|b| (d2(sheet_std[a], sheet_std[b]), b))
                        .collect();
                    d.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap().then(x.1.cmp(&y.1)));
                    d.truncate(6);
                    d
                })
                .collect();
            // Column positions are noisy without a hex assignment (BANC:
            // median nearest-neighbour distance a third of the sixth), so
            // the cut is on the sixth: twice its median distance (4x the
            // square) leaves edge columns with fewer neighbours.
            let mut sixth: Vec<f64> = nn.iter().filter_map(|v| v.last().map(|x| x.0)).collect();
            sixth.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let lim = sixth.get(sixth.len() / 2).copied().unwrap_or(0.0) * 4.0;
            for k in 0..n {
                let nbrs: Vec<usize> = nn[k].iter().filter(|x| x.0 <= lim).map(|x| x.1).collect();
                neighbours_of[k] = nbrs.clone();
                for (tpost, &(post, _)) in &cells[k] {
                    for tpre in &place_types {
                        let e = template
                            .entry((tpre.clone(), tpost.clone()))
                            .or_insert([0.0; 4]);
                        if let Some(&(pre, _)) = cells[k].get(tpre)
                            && pre != post
                        {
                            e[0] += directed.get(&(pre, post)).copied().unwrap_or(0) as f64;
                            e[1] += 1.0;
                        }
                        for &j in &nbrs {
                            if let Some(&(pre, _)) = cells[j].get(tpre) {
                                e[2] += directed.get(&(pre, post)).copied().unwrap_or(0) as f64;
                                e[3] += 1.0;
                            }
                        }
                    }
                }
            }
        }

        // 4. Every column onto the eye: frontal field -> posterior medulla,
        //    dorsal -> dorsal, one-to-one by standardised distance.
        let eye = &lattice[side];
        let eye_pts: Vec<[f64; 2]> = eye
            .iter()
            .map(|o| {
                let frontal = if side == 0 { -o.az } else { o.az };
                [frontal, o.el]
            })
            .collect();
        let eye_std = standardise(&eye_pts);
        let mut pairs: Vec<(f64, usize, usize)> = Vec::with_capacity(anchors.len() * eye.len());
        for (k, s) in sheet_std.iter().enumerate() {
            for (o, e) in eye_std.iter().enumerate() {
                pairs.push((d2(*s, *e), k, o));
            }
        }
        pairs.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap()
                .then(a.1.cmp(&b.1))
                .then(a.2.cmp(&b.2))
        });
        let mut omm_of: Vec<Option<usize>> = vec![None; anchors.len()];
        let mut used = vec![false; eye.len()];
        let mut match_err = Vec::new();
        for (d, k, o) in pairs {
            if omm_of[k].is_some() || used[o] {
                continue;
            }
            omm_of[k] = Some(o);
            used[o] = true;
            match_err.push(d.sqrt());
        }
        for (k, &a) in anchors.iter().enumerate() {
            columns[side].push(Column {
                omm: omm_of[k].map(|o| eye[o].id),
                anchor: a,
                cells: cells[k].iter().map(|(t, (i, _))| (t.clone(), *i)).collect(),
                members: std::mem::take(&mut members_of[k]),
                channels: BTreeMap::new(),
                neighbours: std::mem::take(&mut neighbours_of[k]),
                sheet: sheet[k],
            });
        }
        // 5. Photoreceptors in columns.
        let mut ex_side = [0usize; 3];
        for &i in extras {
            if vside.get(&i) != Some(&side) {
                continue;
            }
            match col.get(&i) {
                Some(&k) => {
                    extra_column.insert(i, (side, k));
                    if omm_of[k].is_some() {
                        ex_side[0] += 1;
                    } else {
                        ex_side[1] += 1;
                    }
                }
                None => ex_side[2] += 1,
            }
        }
        let with_omm = omm_of.iter().filter(|o| o.is_some()).count();
        let mut me = match_err.clone();
        me.sort_by(|a, b| a.partial_cmp(b).unwrap());
        side_reports.push(json!({
            "side": if side == 0 { "left" } else { "right" },
            "anchors": anchors_all,
            "anchors_with_position": anchors.len(),
            "anchors_sheet_from_hex": from_hex,
            "sheet_pca_sd_um": [evals[0].sqrt() / 1e3, evals[1].sqrt() / 1e3, evals[2].sqrt() / 1e3],
            "place_type_cells_in_a_column": placed_by_type.iter().map(|(t, (all, p))| (t.clone(), json!([all, p]))).collect::<BTreeMap<_, _>>(),
            "columns": anchors.len(),
            "columns_with_ommatidium": with_omm,
            "columns_without_ommatidium": anchors.len() - with_omm,
            "ommatidia": eye.len(),
            "ommatidia_without_column": eye.len() - with_omm,
            "eye_match_distance_sd": {"median": me.get(me.len() / 2), "max": me.last()},
            "photoreceptors": {"column_with_ommatidium": ex_side[0], "column_without_ommatidium": ex_side[1], "no_column": ex_side[2]},
        }));
    }

    let report = json!({
        "method": "complete optic lobe (vision.rs): every optic-lobe cell is a neuron; Mi1-anchored columns, label propagation, every column matched one-to-one to the eye lattice (chiasm-inverted), R1-R6 template on each column with an ommatidium (reconstruction, D43)",
        "lattice": cfg.lattice,
        "column_template": {
            "about": "synapses onto each column's post-type cell from the pre-type cell of the same column (col) and of each neighbouring column (nbr: the six nearest columns on the sheet, within twice the median sixth-neighbour distance), mean over n_col / n_nbr pairs, every column of both sides, best-voted cell per type; pairs below 0.5 synapses in both are left out",
            "pairs": template.iter().filter_map(|((a, b), v)| {
                let col = if v[1] > 0.0 { v[0] / v[1] } else { 0.0 };
                let nbr = if v[3] > 0.0 { v[2] / v[3] } else { 0.0 };
                (col >= 0.5 || nbr >= 0.5).then(|| (format!("{a}->{b}"), json!({"col": (col * 100.0).round() / 100.0, "nbr": (nbr * 100.0).round() / 100.0, "n_col": v[1], "n_nbr": v[3]})))
            }).collect::<BTreeMap<_, _>>(),
        },
        "sides": side_reports,
    });
    Ok(Plan {
        columns,
        ommatidia: [lattice[0].len(), lattice[1].len()],
        extra_column,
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
