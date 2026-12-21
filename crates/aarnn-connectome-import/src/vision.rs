// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Complete optic lobe for the whole-body fly import ([`crate::bio`]):
//! every optic-lobe cell is a network neuron (the import keeps every cell of
//! the connectome); this module only places the eye's input onto it.
//!
//! 1. Columns. Each `anchor_type` cell (Mi1: one per medulla column) is a
//!    column.
//! 2. Membership. The other `place_types` cells (and the photoreceptors)
//!    join the column with which they exchange the most synapses, propagated
//!    from the anchors (label propagation, at least `min_votes` synapses).
//! 3. Position and neighbours. A column's position is the per-axis median
//!    of its `position_types` cells' points (BANC), else its anchor's
//!    (skeleton root or soma), projected onto the sheet plane (the two
//!    principal axes), oriented anterior-posterior (u, posterior +) and
//!    dorsal-ventral (v, dorsal +); male CNS anchors with an assigned
//!    hexagonal column (`assignedOlHex1/2`) take the sheet point that column
//!    maps to. Neighbouring columns: [`neighbour_rule`].
//! 4. Eye. An individual's lattice (`aarnn-ommatidia-lattice-v2`, built
//!    from this import's columns by [`crate::eye_lattice`]) names each
//!    ommatidium's column anchor: one ommatidium per cartridge column,
//!    retinotopic (checked: [`retinotopy`]). The generic eye
//!    (`aarnn-ommatidia-lattice-v1`, NeuroMechFly, 721 per eye) is the
//!    fallback: every column matched one-to-one and greedy by distance after
//!    standardising the sheet and the eye, with the first optic chiasm's
//!    inversion (frontal visual field -> posterior medulla; dorsal stays
//!    dorsal). That keeps the global layout but scrambles neighbourhoods
//!    (neighbouring BANC columns p95 34 deg apart on the eye, about seven
//!    ommatidium spacings). Columns without an ommatidium get no eye
//!    channel (their cells stay in the network and are reported), and their
//!    photoreceptors are reported as unrouted.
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
    /// Eye lattice: an individual's (`aarnn-ommatidia-lattice-v2`, from
    /// this dataset's columns) or the generic eye (`-v1`), relative to the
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
    /// Cell types whose points give a column's position: the per-axis
    /// median of the column's best-voted cell of each type (BANC
    /// `position`, else the skeleton root). Empty: the anchor's point. For
    /// a dataset without hex columns (BANC) the medulla column cells: the
    /// Mi1 skeleton roots alone are noisy (their six nearest agree with the
    /// six most-connected columns for 38 % of neighbours on the BANC right
    /// eye, the medulla cells' median position for 73 %).
    #[serde(default)]
    pub position_types: Vec<String>,
    /// Cell types whose points (every sided cell of these types, in a
    /// column or not) give each eye's sheet frame and scale for the
    /// generic-eye match. Empty: the columns' own positions. In an optic
    /// lobe only partly typed (BANC left: Mi1 in 558 of about 870 columns)
    /// the typed columns then keep their place on the whole sheet rather
    /// than being stretched over the whole eye.
    #[serde(default)]
    pub sheet_types: Vec<String>,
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
    /// Scale the synapses onto these cells by their input resistance, like
    /// the spiking central neurons (`dynamics.input_resistance_scaling`). A
    /// graded neuron's membrane obeys the same physics: without it the
    /// summed synaptic current of a medulla column cell is a few percent of
    /// its tonic current and contrast barely moves its release.
    #[serde(default)]
    pub input_resistance: bool,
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
    /// Whether `n` belongs to the class (see [`class_matches`]).
    pub fn matches(&self, n: &Neuron, type_fields: &[String]) -> bool {
        class_matches(
            n,
            type_fields,
            &self.super_classes,
            &self.types,
            &self.type_prefixes,
        )
    }
}

/// Whether `n` belongs to a named cell class: one of its super classes (if
/// any are given) and one of its types or type prefixes in a type field. A
/// class with super classes and no types is the whole super class.
pub fn class_matches(
    n: &Neuron,
    type_fields: &[String],
    super_classes: &[String],
    types: &[String],
    type_prefixes: &[String],
) -> bool {
    if !super_classes.is_empty() && !super_classes.contains(&n.super_class) {
        return false;
    }
    if types.is_empty() && type_prefixes.is_empty() {
        return !super_classes.is_empty();
    }
    type_fields.iter().any(|f| {
        n.field(f).is_some_and(|v| {
            v.split([',', ';']).map(str::trim).any(|t| {
                types.iter().any(|w| w == t)
                    || type_prefixes.iter().any(|p| t.starts_with(p.as_str()))
            })
        })
    })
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
    pub pale: bool,
    /// Per-individual lattice (v2): the body id of the column anchor this
    /// ommatidium belongs to (None: an ommatidium without a column).
    pub anchor: Option<u64>,
}

/// Head-frame unit axis of an ommatidium.
pub fn axis(o: &Omm) -> [f64; 3] {
    [o.el.cos() * o.az.cos(), o.el.cos() * o.az.sin(), o.el.sin()]
}

/// An eye lattice: the generic eye (`aarnn-ommatidia-lattice-v1`, the
/// NeuroMechFly eye) or one individual's (`aarnn-ommatidia-lattice-v2`,
/// one ommatidium per cartridge column of its connectome, each naming its
/// column's anchor).
pub struct Lattice {
    pub schema: String,
    pub individual: Option<String>,
    /// 0 left, 1 right; ommatidium ids are positions.
    pub eyes: [Vec<Omm>; 2],
    /// Why an eye of a per-individual lattice was kept generic (its
    /// `summary.fallback`): the import maps it by its anchor ids and reports
    /// its retinotopy, but does not fail on it.
    pub fallback: [Option<String>; 2],
    pub json: Value,
}

impl Lattice {
    /// Whether an eye maps its ommatidia to columns by anchor id.
    pub fn mapped(&self, side: usize) -> bool {
        self.eyes[side].iter().any(|o| o.anchor.is_some())
    }
}

pub fn load_lattice(path: &Path) -> Result<Lattice> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let v: Value = serde_json::from_str(&text).context("eye lattice JSON")?;
    let schema = v["schema"].as_str().unwrap_or("").to_string();
    if schema != "aarnn-ommatidia-lattice-v1" && schema != "aarnn-ommatidia-lattice-v2" {
        bail!(
            "{}: not an aarnn-ommatidia-lattice-v1/v2 file",
            path.display()
        );
    }
    let mut eyes: [Vec<Omm>; 2] = [Vec::new(), Vec::new()];
    let mut fallback: [Option<String>; 2] = [None, None];
    for e in v["eyes"].as_array().context("eyes")? {
        let s = match e["side"].as_str() {
            Some("left") => 0,
            Some("right") => 1,
            _ => bail!("eye side must be left or right"),
        };
        fallback[s] = e["summary"]["fallback"].as_str().map(str::to_string);
        for o in e["ommatidia"].as_array().context("ommatidia")? {
            let id = o["id"].as_u64().context("id")? as usize;
            if id != eyes[s].len() {
                bail!(
                    "{}: {} eye: ommatidium ids must run 0..n in order (found {id} at {})",
                    path.display(),
                    e["side"],
                    eyes[s].len()
                );
            }
            eyes[s].push(Omm {
                id,
                az: o["az_rad"].as_f64().context("az_rad")?,
                el: o["el_rad"].as_f64().context("el_rad")?,
                pale: o["pale"].as_bool().unwrap_or(false),
                anchor: o["anchor_id"].as_u64(),
            });
        }
    }
    if eyes[0].is_empty() || eyes[1].is_empty() {
        bail!("{}: both eyes needed", path.display());
    }
    Ok(Lattice {
        schema,
        individual: v["individual"].as_str().map(str::to_string),
        eyes,
        fallback,
        json: v,
    })
}

/// Angles (rad) between the axes of neighbouring columns' ommatidia, each
/// pair once.
pub fn neighbour_angles(
    eye: &[Omm],
    omm_of: &[Option<usize>],
    neighbours: &[Vec<usize>],
) -> Vec<f64> {
    let mut v = Vec::new();
    for (j, nb) in neighbours.iter().enumerate() {
        let Some(a) = omm_of[j] else { continue };
        for &k in nb {
            if k > j
                && let Some(b) = omm_of.get(k).copied().flatten()
            {
                v.push(dot(axis(&eye[a]), axis(&eye[b])).clamp(-1.0, 1.0).acos());
            }
        }
    }
    v
}

/// The eye's ommatidium spacing: the median angle (rad) from each
/// ommatidium to its nearest neighbour.
pub fn lattice_spacing(eye: &[Omm]) -> f64 {
    let ax: Vec<[f64; 3]> = eye.iter().map(axis).collect();
    let mut nn: Vec<f64> = (0..ax.len())
        .map(|i| {
            (0..ax.len())
                .filter(|&k| k != i)
                .map(|k| dot(ax[i], ax[k]).clamp(-1.0, 1.0).acos())
                .fold(f64::INFINITY, f64::min)
        })
        .collect();
    nn.sort_by(|a, b| a.total_cmp(b));
    nn.get(nn.len() / 2).copied().unwrap_or(0.0)
}

/// Retinotopy limit: the 95th percentile angle between neighbouring
/// columns' ommatidia, in lattice spacings.
pub const RETINOTOPY_P95_LIMIT: f64 = 1.6;

/// Quantiles (degrees) of the neighbour angles, the lattice spacing and
/// whether the 95th percentile is within [`RETINOTOPY_P95_LIMIT`] spacings.
pub fn retinotopy(eye: &[Omm], omm_of: &[Option<usize>], neighbours: &[Vec<usize>]) -> Value {
    let mut a = neighbour_angles(eye, omm_of, neighbours);
    a.sort_by(|x, y| x.total_cmp(y));
    let q = |f: f64| -> Option<f64> {
        (!a.is_empty()).then(|| a[((a.len() - 1) as f64 * f).round() as usize].to_degrees())
    };
    let spacing = lattice_spacing(eye).to_degrees();
    let p95 = q(0.95);
    json!({
        "neighbour_pairs": a.len(),
        "neighbour_angle_deg": {"p05": q(0.05), "median": q(0.5), "p95": p95, "max": q(1.0)},
        "lattice_spacing_deg": spacing,
        "p95_in_spacings": p95.map(|p| p / spacing.max(1e-12)),
        "limit_in_spacings": RETINOTOPY_P95_LIMIT,
        "pass": p95.is_some_and(|p| p <= RETINOTOPY_P95_LIMIT * spacing),
    })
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
    /// Neighbouring columns of the same eye (indices): the dataset's hex
    /// neighbours where it assigns hex columns (male CNS), otherwise the six
    /// columns that share the most synapses with this one, weighed by their
    /// distance ([`neighbour_rule`]).
    pub neighbours: Vec<usize>,
    pub sheet: [f64; 2],
    /// The column's position (nm): the per-axis median of its
    /// `position_types` cells' points, else the anchor's.
    pub pos: [f64; 3],
    /// Generic-eye ommatidium from the one-to-one match (seed of an
    /// individual lattice, [`crate::eye_lattice`]); equals `omm` with a
    /// generic lattice.
    pub generic_omm: Option<usize>,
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
                        "pos_um": [c.pos[0] / 1e3, c.pos[1] / 1e3, c.pos[2] / 1e3],
                        "neighbours": c.neighbours,
                        "cells": c.members.iter().map(|(t, v)| (t.clone(), v.iter().map(|&i| ds.neurons[i as usize].id).collect::<Vec<_>>())).collect::<BTreeMap<_, _>>(),
                        "channels": c.channels.iter().map(|(r, &ch)| (r.to_string(), json!(label(ch)))).collect::<BTreeMap<_, _>>(),
                    })
                })
                .collect()
        };
        [side(0), side(1)]
    }

    /// Both eyes' columns as the lattice builder takes them: cartridge
    /// columns hold R7/R8 photoreceptors or a lamina monopolar cell L1, L2
    /// or L3; pale/yellow from typed R7p/R8p or R7y/R8y.
    pub fn lattice_columns(&self, ds: &Dataset) -> [Vec<crate::eye_lattice::ColumnIn>; 2] {
        let side = |s: usize| {
            self.columns[s]
                .iter()
                .map(|c| {
                    let has = |t: &str| c.members.contains_key(t);
                    let pr = c
                        .members
                        .keys()
                        .any(|k| k.starts_with("R7") || k.starts_with("R8"));
                    let (p, y) = (has("R7p") || has("R8p"), has("R7y") || has("R8y"));
                    crate::eye_lattice::ColumnIn {
                        generic_omm: c.generic_omm,
                        hex: ds.neurons[c.anchor as usize].ol_hex,
                        sheet: Some([c.sheet[0] / 1e3, c.sheet[1] / 1e3]),
                        cartridge: pr || has("L1") || has("L2") || has("L3"),
                        pale: match (p, y) {
                            (true, false) => Some(true),
                            (false, true) => Some(false),
                            _ => None,
                        },
                        neighbours: c.neighbours.clone(),
                        anchor_id: ds.neurons[c.anchor as usize].id,
                    }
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
    standardise_by(p, p)
}

/// Standardise 2D points by the mean and SD of `reference`.
fn standardise_by(p: &[[f64; 2]], reference: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let n = reference.len().max(1) as f64;
    let mut m = [0.0; 2];
    for q in reference {
        m[0] += q[0] / n;
        m[1] += q[1] / n;
    }
    let mut sd = [0.0; 2];
    for q in reference {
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

/// Per-axis median of points.
fn median3(p: &[[f64; 3]]) -> [f64; 3] {
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut v: Vec<f64> = p.iter().map(|q| q[k]).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        let m = v.len() / 2;
        *o = if v.len() % 2 == 1 {
            v[m]
        } else {
            0.5 * (v[m - 1] + v[m])
        };
    }
    out
}

/// The sheet plane of 3D points: their mean, two principal axes oriented
/// anterior-posterior (u, posterior +) and dorsal-ventral (v, dorsal +),
/// and the principal variances.
struct Frame {
    mean: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
    evals: [f64; 3],
}

impl Frame {
    fn project(&self, p: [f64; 3]) -> [f64; 2] {
        let d = [
            p[0] - self.mean[0],
            p[1] - self.mean[1],
            p[2] - self.mean[2],
        ];
        [dot(d, self.u), dot(d, self.v)]
    }
}

fn sheet_frame(pts: &[[f64; 3]], ap: [f64; 3], dv: [f64; 3]) -> Frame {
    let n = pts.len() as f64;
    let mut mean = [0.0; 3];
    for p in pts {
        for k in 0..3 {
            mean[k] += p[k] / n;
        }
    }
    let mut cov = [[0.0; 3]; 3];
    for p in pts {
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
    Frame {
        mean,
        u: u_axis,
        v: v_axis,
        evals,
    }
}

/// Hex steps to the six neighbouring columns in the male CNS axial
/// convention (`assignedOlHex1/2`).
const HEX_STEPS: [(i64, i64); 6] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, -1)];

/// Fewest neighbours a column keeps ([`neighbour_rule`]).
pub const MIN_NEIGHBOURS: usize = 3;

/// Neighbouring columns of one eye.
///
/// Where the dataset assigns hex columns to most anchors (male CNS), a
/// column's neighbours are the columns at its six adjacent hex coordinates.
/// Otherwise (BANC) they are the six columns with the highest synapses x
/// exp(-(d / 3s)^2) between their cells, d the distance between the column
/// positions and s the median nearest-column distance; a column with fewer
/// than six connected columns fills up with its nearest columns within
/// twice the median sixth-nearest distance. Measured against the male CNS
/// hex grid (18 Dec 2026), the six most-connected columns are hex
/// neighbours for 82-88 % of pairs, the six nearest by soma position for
/// 60 %, and the weighted score for 84-89 %; the errors are mostly second-
/// ring columns.
///
/// A pair is kept when both columns list each other (adjacent columns do;
/// a second-ring column usually appears in only one ranking). A column left
/// with fewer than [`MIN_NEIGHBOURS`] takes back its best-ranked partners.
/// BANC v888 right eye: 2,377 of 2,864 listed pairs are listed by both.
pub fn neighbour_rule(
    pos: &[[f64; 3]],
    hexes: &[Option<[f64; 2]>],
    links: &HashMap<(usize, usize), u64>,
) -> (Vec<Vec<usize>>, Value) {
    let n = pos.len();
    let by_hex: HashMap<(i64, i64), usize> = hexes
        .iter()
        .enumerate()
        .filter_map(|(k, h)| h.map(|h| ((h[0].round() as i64, h[1].round() as i64), k)))
        .collect();
    let use_hex = by_hex.len() * 2 >= n;
    let mut partners: Vec<Vec<(usize, u64)>> = vec![Vec::new(); n];
    for (&(a, b), &c) in links {
        partners[a].push((b, c));
        partners[b].push((a, c));
    }
    let dist = |a: usize, b: usize| -> f64 {
        let (p, q) = (pos[a], pos[b]);
        ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
    };
    let nearest: Vec<Vec<(f64, usize)>> = (0..n)
        .map(|a| {
            let mut d: Vec<(f64, usize)> = (0..n)
                .filter(|&b| b != a)
                .map(|b| (dist(a, b), b))
                .collect();
            d.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
            d.truncate(6);
            d
        })
        .collect();
    let median = |mut v: Vec<f64>| -> f64 {
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let s = median(
        nearest
            .iter()
            .filter_map(|v| v.first().map(|x| x.0))
            .collect(),
    );
    let lim = 2.0
        * median(
            nearest
                .iter()
                .filter_map(|v| v.last().map(|x| x.0))
                .collect(),
        );
    // Synapses with each column's best and sixth-best partner column: how
    // strongly the dataset links neighbouring columns.
    let mut ranked: Vec<Vec<u64>> = partners
        .iter()
        .map(|v| v.iter().map(|x| x.1).collect())
        .collect();
    for v in &mut ranked {
        v.sort_unstable_by(|a, b| b.cmp(a));
    }
    let rank_median = |k: usize| -> f64 {
        median(
            ranked
                .iter()
                .map(|v| v.get(k).copied().unwrap_or(0) as f64)
                .collect(),
        )
    };
    let partner_synapses = json!({"best": rank_median(0), "sixth": rank_median(5)});
    let (mut by_hex_n, mut by_syn, mut filled) = (0usize, 0usize, 0usize);
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for a in 0..n {
        if use_hex && let Some(h) = hexes[a] {
            let (q, r) = (h[0].round() as i64, h[1].round() as i64);
            out[a] = HEX_STEPS
                .iter()
                .filter_map(|(dq, dr)| by_hex.get(&(q + dq, r + dr)).copied())
                .collect();
            by_hex_n += 1;
            continue;
        }
        let mut cand: Vec<(f64, usize)> = partners[a]
            .iter()
            .map(|&(b, c)| {
                (
                    c as f64 * (-(dist(a, b) / (3.0 * s).max(1e-9)).powi(2)).exp(),
                    b,
                )
            })
            .collect();
        cand.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        let mut v: Vec<usize> = cand.iter().take(6).map(|x| x.1).collect();
        by_syn += 1;
        for &(d, b) in &nearest[a] {
            if v.len() >= 6 {
                break;
            }
            if d <= lim && !v.contains(&b) {
                v.push(b);
                filled += 1;
            }
        }
        out[a] = v;
    }
    // Adjacent columns list each other; a one-sided pair is usually a
    // second-ring column in one column's ranking. Keep the pairs both list,
    // then let a column left with fewer than MIN_NEIGHBOURS take back its
    // best-ranked partners (both ways).
    let listed: Vec<HashSet<usize>> = out.iter().map(|v| v.iter().copied().collect()).collect();
    let mut both: Vec<Vec<usize>> = (0..n)
        .map(|a| {
            out[a]
                .iter()
                .copied()
                .filter(|&b| listed[b].contains(&a))
                .collect()
        })
        .collect();
    let mutual_pairs = both.iter().map(Vec::len).sum::<usize>() / 2;
    let one_sided = out
        .iter()
        .enumerate()
        .flat_map(|(a, v)| v.iter().map(move |&b| (a, b)))
        .filter(|&(a, b)| !listed[b].contains(&a))
        .count();
    let mut restored = 0usize;
    for a in 0..n {
        for &b in &out[a] {
            if both[a].len() >= MIN_NEIGHBOURS {
                break;
            }
            if !both[a].contains(&b) {
                both[a].push(b);
                if !both[b].contains(&a) {
                    both[b].push(a);
                }
                restored += 1;
            }
        }
    }
    let counts = json!({
        "rule": if use_hex { "hex neighbours (dataset hex columns); synapse-weighted for anchors without one; pairs both columns list" } else { "six columns with the most synapses x exp(-(d/3s)^2), d column distance, s median nearest-column distance; pairs both columns list" },
        "columns_by_hex": by_hex_n,
        "columns_by_synapses": by_syn,
        "neighbours_filled_by_nearest": filled,
        "pairs_listed_by_both": mutual_pairs,
        "one_sided_pairs_dropped": one_sided,
        "pairs_restored_for_columns_with_few": restored,
        "nearest_column_distance_um": s / 1e3,
        "partner_column_synapses_median": partner_synapses,
    });
    (both, counts)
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
        // Column positions: the per-axis median of the position-type cells'
        // points (BANC), else the anchor's.
        let pos: Vec<[f64; 3]> = (0..anchors.len())
            .map(|k| {
                let mut p: Vec<[f64; 3]> = cfg
                    .position_types
                    .iter()
                    .filter_map(|t| cells[k].get(t))
                    .filter_map(|&(i, _)| {
                        let n = &ds.neurons[i as usize];
                        n.position_nm.or(n.root_nm)
                    })
                    .collect();
                if p.is_empty() {
                    p.push(pts[k]);
                }
                median3(&p)
            })
            .collect();
        // The sheet: the positions' two principal axes, oriented
        // anterior-posterior (u) and dorsal-ventral (v); male CNS anchors
        // with an assigned hex column take the sheet point that column maps
        // to.
        // A partly typed optic lobe: the whole sheet (every cell of the
        // sheet types on this side, in a column or not) gives the frame and
        // the scale, so the typed columns keep their place on it.
        let reference: Vec<[f64; 3]> = if cfg.sheet_types.is_empty() {
            Vec::new()
        } else {
            ds.neurons
                .iter()
                .filter(|n| side_index(n) == Some(side))
                .filter(|n| type_in(n, type_fields, &cfg.sheet_types).is_some())
                .filter_map(|n| n.position_nm.or(n.root_nm))
                .collect()
        };
        let whole_sheet = reference.len() >= 8;
        let frame = sheet_frame(if whole_sheet { &reference } else { &pos }, ap, dv);
        let evals = frame.evals;
        let mut sheet: Vec<[f64; 2]> = pos.iter().map(|&p| frame.project(p)).collect();
        let reference_sheet: Vec<[f64; 2]> = reference.iter().map(|&p| frame.project(p)).collect();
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
        let sheet_std = if whole_sheet {
            standardise_by(&sheet, &reference_sheet)
        } else {
            standardise(&sheet)
        };

        // Neighbouring columns ([`neighbour_rule`]): synapses between the
        // cells of different columns.
        let mut links: HashMap<(usize, usize), u64> = HashMap::new();
        for (i, nb) in &adj {
            let Some(&a) = col.get(i) else { continue };
            if vside.get(i) != Some(&side) {
                continue;
            }
            for (j, c) in nb {
                if let Some(&b) = col.get(j)
                    && a < b
                    && vside.get(j) == Some(&side)
                {
                    *links.entry((a, b)).or_default() += *c as u64;
                }
            }
        }
        let hexes: Vec<Option<[f64; 2]>> = anchors
            .iter()
            .map(|&i| ds.neurons[i as usize].ol_hex)
            .collect();
        let (mut neighbours_of, rule_counts) = neighbour_rule(&pos, &hexes, &links);
        for k in 0..anchors.len() {
            let nbrs = &neighbours_of[k];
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
                    for &j in nbrs {
                        if let Some(&(pre, _)) = cells[j].get(tpre) {
                            e[2] += directed.get(&(pre, post)).copied().unwrap_or(0) as f64;
                            e[3] += 1.0;
                        }
                    }
                }
            }
        }

        // 4. Columns onto the eye. An individual's lattice (v2) names each
        //    ommatidium's column anchor: that column takes it (retinotopic
        //    by construction, `eye_lattice.rs`). The generic eye (v1) is
        //    matched one-to-one by standardised distance, frontal field ->
        //    posterior medulla, dorsal -> dorsal (the fallback; it keeps the
        //    global layout but not local neighbourhoods).
        let eye = &lattice.eyes[side];
        let mut omm_of: Vec<Option<usize>> = vec![None; anchors.len()];
        let mut match_err = Vec::new();
        let mapping = if lattice.mapped(side) {
            let by_id: HashMap<u64, usize> = anchors
                .iter()
                .enumerate()
                .map(|(k, &a)| (ds.neurons[a as usize].id, k))
                .collect();
            for o in eye {
                let Some(a) = o.anchor else { continue };
                let Some(&k) = by_id.get(&a) else {
                    bail!(
                        "vision: {} eye lattice: ommatidium {} names anchor {a}, not a {} column \
                         of this import (lattice built for another dataset or version?)",
                        if side == 0 { "left" } else { "right" },
                        o.id,
                        cfg.anchor_type
                    );
                };
                if omm_of[k].is_some() {
                    bail!("vision: two ommatidia name column anchor {a}");
                }
                omm_of[k] = Some(o.id);
            }
            "individual lattice: each ommatidium names its column's anchor"
        } else {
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
            let mut used = vec![false; eye.len()];
            for (d, k, o) in pairs {
                if omm_of[k].is_some() || used[o] {
                    continue;
                }
                omm_of[k] = Some(o);
                used[o] = true;
                match_err.push(d.sqrt());
            }
            "generic eye: one-to-one by standardised distance (fallback)"
        };
        let retino = retinotopy(eye, &omm_of, &neighbours_of);
        let side_name = if side == 0 { "left" } else { "right" };
        if let Some(why) = &lattice.fallback[side] {
            eprintln!(
                "[vision] {side_name} eye kept generic in the lattice ({why}); retinotopy \
                 p95 {} spacings, reported, not enforced",
                retino["p95_in_spacings"]
            );
        } else if lattice.mapped(side) && retino["pass"] != true {
            bail!(
                "vision: {} eye lattice fails the retinotopy check (neighbouring columns' \
                 ommatidia p95 {} spacings apart, limit {RETINOTOPY_P95_LIMIT}): {retino}",
                side_name,
                retino["p95_in_spacings"]
            );
        }
        for (k, &a) in anchors.iter().enumerate() {
            columns[side].push(Column {
                omm: omm_of[k],
                anchor: a,
                cells: cells[k].iter().map(|(t, (i, _))| (t.clone(), *i)).collect(),
                members: std::mem::take(&mut members_of[k]),
                channels: BTreeMap::new(),
                neighbours: std::mem::take(&mut neighbours_of[k]),
                sheet: sheet[k],
                pos: pos[k],
                generic_omm: if lattice.mapped(side) {
                    None
                } else {
                    omm_of[k]
                },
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
            "column_position": if cfg.position_types.is_empty() { json!("anchor point") } else { json!({"median_of_types": cfg.position_types}) },
            "sheet_frame": if whole_sheet { json!({"whole_sheet_of_types": cfg.sheet_types, "cells": reference.len()}) } else { json!("the columns") },
            "neighbours": rule_counts,
            "sheet_pca_sd_um": [evals[0].sqrt() / 1e3, evals[1].sqrt() / 1e3, evals[2].sqrt() / 1e3],
            "place_type_cells_in_a_column": placed_by_type.iter().map(|(t, (all, p))| (t.clone(), json!([all, p]))).collect::<BTreeMap<_, _>>(),
            "columns": anchors.len(),
            "columns_with_ommatidium": with_omm,
            "columns_without_ommatidium": anchors.len() - with_omm,
            "ommatidia": eye.len(),
            "ommatidia_without_column": eye.len() - with_omm,
            "eye_mapping": mapping,
            "lattice_fallback": lattice.fallback[side],
            "eye_match_distance_sd": {"median": me.get(me.len() / 2), "max": me.last()},
            "retinotopy": retino,
            "photoreceptors": {"column_with_ommatidium": ex_side[0], "column_without_ommatidium": ex_side[1], "no_column": ex_side[2]},
        }));
    }

    let report = json!({
        "method": "complete optic lobe (vision.rs): every optic-lobe cell is a neuron; Mi1-anchored columns, label propagation; an individual lattice maps one ommatidium to each cartridge column by its anchor (retinotopic, checked), the generic eye matches columns one-to-one (chiasm-inverted, fallback); R1-R6 template on each column with an ommatidium (reconstruction, D43)",
        "lattice": cfg.lattice,
        "lattice_schema": lattice.schema,
        "lattice_individual": lattice.individual,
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
        ommatidia: [lattice.eyes[0].len(), lattice.eyes[1].len()],
        extra_column,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const GRID: i64 = 12;

    /// A two-eyed optic lobe on a hex grid: per column a Mi1 (anchor) and an
    /// L1 (30 synapses onto its Mi1), and 10 synapses between neighbouring
    /// columns' Mi1s. Returns the dataset, edges and each side's hex per
    /// Mi1 body id.
    fn optic_lobe() -> (Dataset, EdgeStore, Vec<(u64, usize, [i64; 2])>) {
        let mut neurons = Vec::new();
        let mut mi1 = Vec::new();
        let mut index_of: HashMap<(usize, i64, i64), u32> = HashMap::new();
        for side in 0..2usize {
            for q in 0..GRID {
                for r in 0..GRID {
                    // the medulla sheet in the y-z plane (BANC posterior,
                    // dorsal); x = q - r/2 puts HEX_STEPS one spacing apart
                    let p = [
                        if side == 0 { 3e5 } else { 1e5 },
                        6e3 * (q as f64 - 0.5 * r as f64),
                        6e3 * (r as f64 * 3f64.sqrt() / 2.0),
                    ];
                    for t in ["Mi1", "L1"] {
                        let id = 1000 + neurons.len() as u64;
                        if t == "Mi1" {
                            index_of.insert((side, q, r), neurons.len() as u32);
                            mi1.push((id, side, [q, r]));
                        }
                        neurons.push(Neuron {
                            id,
                            super_class: "optic_lobe_intrinsic".into(),
                            cell_type: Some(t.into()),
                            side: Some(if side == 0 { "left" } else { "right" }.into()),
                            root_nm: Some(p),
                            position_nm: Some(p),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        let (mut pre, mut post, mut count) = (Vec::new(), Vec::new(), Vec::new());
        for (&(side, q, r), &m) in &index_of {
            pre.push(m + 1);
            post.push(m);
            count.push(30);
            for (dq, dr) in HEX_STEPS {
                if let Some(&n) = index_of.get(&(side, q + dq, r + dr)) {
                    pre.push(m);
                    post.push(n);
                    count.push(10);
                }
            }
        }
        let index = neurons
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i as u32))
            .collect();
        let ds = Dataset {
            kind: Kind::Banc,
            neurons,
            index,
            sources: Vec::new(),
        };
        let es = EdgeStore {
            rows: pre.len() as u64,
            pre,
            post,
            count,
            zero_count_rows: 0,
            unknown_endpoint_rows: 0,
            unknown_endpoint_synapses: 0,
            unknown_bodies: 0,
            frag_out: Vec::new(),
            frag_in: Vec::new(),
            frag_frag_rows: 0,
            frag_frag_synapses: 0,
        };
        (ds, es, mi1)
    }

    fn config(lattice: &Path) -> VisionConfig {
        VisionConfig {
            lattice: lattice.to_str().unwrap().into(),
            anchor_type: "Mi1".into(),
            place_types: vec!["Mi1".into(), "L1".into()],
            report_types: Vec::new(),
            r16_template: [("L1".to_string(), 40.0)].into_iter().collect(),
            r16_terminals: 6.0,
            r16_transmitter: "histamine".into(),
            min_votes: 5,
            position_types: Vec::new(),
            sheet_types: Vec::new(),
            graded: Vec::new(),
        }
    }

    /// An individual lattice: each Mi1's ommatidium at its hex position on
    /// the eye (`perm` reassigns the anchors to scramble it).
    fn write_lattice(dir: &Path, mi1: &[(u64, usize, [i64; 2])], perm: bool) -> PathBuf {
        let eyes: Vec<Value> = (0..2)
            .map(|side| {
                let cols: Vec<&(u64, usize, [i64; 2])> =
                    mi1.iter().filter(|m| m.1 == side).collect();
                let n = cols.len();
                let om: Vec<Value> = cols
                    .iter()
                    .enumerate()
                    .map(|(k, (_, _, h))| {
                        let a = if perm {
                            cols[(k * 37 + 11) % n].0
                        } else {
                            cols[k].0
                        };
                        let (x, y) = (
                            h[0] as f64 - 0.5 * h[1] as f64,
                            h[1] as f64 * 3f64.sqrt() / 2.0,
                        );
                        json!({"id": k, "az_rad": 0.08 * (x - 8.0), "el_rad": 0.08 * (y - 5.0),
                            "pale": false, "anchor_id": a})
                    })
                    .collect();
                json!({"side": if side == 0 { "left" } else { "right" }, "ommatidia": om})
            })
            .collect();
        let p = dir.join(if perm {
            "scrambled.json"
        } else {
            "lattice.json"
        });
        let v = json!({"schema": "aarnn-ommatidia-lattice-v2", "individual": "grid", "eyes": eyes});
        std::fs::write(&p, v.to_string()).unwrap();
        p
    }

    #[test]
    fn an_individual_lattice_maps_columns_by_anchor_and_is_checked() {
        let (ds, es, mi1) = optic_lobe();
        let dir = tempfile::tempdir().unwrap();
        let good = write_lattice(dir.path(), &mi1, false);
        let plan = plan(&config(&good), &ds, &es, &["cell_type".into()], &[]).unwrap();
        for side in 0..2 {
            let cols = &plan.columns[side];
            assert_eq!(cols.len(), (GRID * GRID) as usize);
            for c in cols {
                // the lattice's ommatidium of this anchor
                let id = ds.neurons[c.anchor as usize].id;
                let k = mi1
                    .iter()
                    .filter(|m| m.1 == side)
                    .position(|m| m.0 == id)
                    .unwrap();
                assert_eq!(c.omm, Some(k));
                // neighbours from the synapses between columns: the hex ones
                // (the two corners with two take back a third, which gives
                // that column a seventh)
                let n = c.neighbours.len();
                assert!((MIN_NEIGHBOURS..=7).contains(&n), "{n} neighbours");
                // the column's L1 joined it
                assert!(c.cells.contains_key("L1"));
            }
            let r = &plan.report["sides"][side]["retinotopy"];
            assert_eq!(r["pass"], true, "{r}");
            assert!(r["p95_in_spacings"].as_f64().unwrap() < 1.2, "{r}");
        }
        // The same columns with the anchors shuffled over the eye fail.
        let bad = write_lattice(dir.path(), &mi1, true);
        let e = plan_err(&config(&bad), &ds, &es);
        assert!(e.contains("fails the retinotopy check"), "{e}");
        // The same eye kept generic with a reason (fallback): mapped by its
        // anchors, retinotopy reported, not enforced.
        let mut v: Value = serde_json::from_slice(&std::fs::read(&bad).unwrap()).unwrap();
        v["eyes"][0]["summary"] = json!({"fallback": "partly typed optic lobe"});
        let kept = dir.path().join("kept.json");
        std::fs::write(&kept, v.to_string()).unwrap();
        let e = plan_err(&config(&kept), &ds, &es);
        assert!(e.contains("right eye lattice fails"), "{e}");
        v["eyes"][1]["summary"] = json!({"fallback": "partly typed optic lobe"});
        std::fs::write(&kept, v.to_string()).unwrap();
        let kept_plan = super::plan(&config(&kept), &ds, &es, &["cell_type".into()], &[]).unwrap();
        for side in 0..2 {
            let r = &kept_plan.report["sides"][side];
            assert_eq!(r["lattice_fallback"], "partly typed optic lobe");
            assert_eq!(r["retinotopy"]["pass"], false, "{r}");
        }
        // A lattice naming a body that is not a column fails.
        let mut v: Value = serde_json::from_slice(&std::fs::read(&good).unwrap()).unwrap();
        v["eyes"][1]["ommatidia"][0]["anchor_id"] = json!(999_999u64);
        let other = dir.path().join("other.json");
        std::fs::write(&other, v.to_string()).unwrap();
        let e = plan_err(&config(&other), &ds, &es);
        assert!(e.contains("names anchor 999999"), "{e}");
    }

    fn plan_err(cfg: &VisionConfig, ds: &Dataset, es: &EdgeStore) -> String {
        match plan(cfg, ds, es, &["cell_type".into()], &[]) {
            Ok(_) => panic!("plan should fail"),
            Err(e) => format!("{e:#}"),
        }
    }

    #[test]
    fn neighbour_rule_prefers_hex_then_connected_close_columns() {
        // Four columns in a row, 6 um apart; column 0 shares synapses with
        // 1 (strong) and 3 (stronger but three columns away).
        let pos: Vec<[f64; 3]> = (0..4).map(|k| [0.0, 6e3 * k as f64, 0.0]).collect();
        let links: HashMap<(usize, usize), u64> =
            [((0, 1), 50), ((0, 3), 80), ((1, 2), 50), ((2, 3), 50)]
                .into_iter()
                .collect();
        let (nb, _) = neighbour_rule(&pos, &[None; 4], &links);
        // weighted by exp(-(d/3s)^2): 50 x 0.89 > 80 x 0.37
        assert_eq!(nb[0][0], 1);
        // hex wins when most columns have one
        let hexes = [
            Some([0.0, 0.0]),
            Some([1.0, 0.0]),
            Some([5.0, 5.0]),
            Some([1.0, 1.0]),
        ];
        let (nb, _) = neighbour_rule(&pos, &hexes, &links);
        let mut n0 = nb[0].clone();
        n0.sort_unstable();
        assert_eq!(n0, vec![1, 3]);
    }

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
