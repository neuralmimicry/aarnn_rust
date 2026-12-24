// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Morphology viewer support.
//!
//! The morphology model and the topology inference are the SONATA crate's
//! (`aarnn_sonata::morph`, `aarnn_sonata::topology`); this module only
//! adapts them for display: morphometrics, render geometry with section
//! types, topology class and spike-initiation-zone marker, canonical cells
//! for neurons without a reconstruction, and side-by-side comparison.
//!
//! [`morphometrics`] is a thin adapter until `aarnn_sonata::morph::
//! morphometrics` lands; the field names follow that API (lengths and
//! area/volume by type, sections, bifurcations, stems, max branch order,
//! max path distance, Sholl) so the switch is mechanical.

use std::collections::BTreeMap;
use std::path::Path;

pub use aarnn_sonata::morph::{APICAL, AXON, BASAL, Morphology, SOMA, Section};
pub use aarnn_sonata::topology::{NeuronTopology, TopologyHints, TopologyInference, infer};
use serde::{Deserialize, Serialize};

/// Section type name.
pub fn section_type_name(t: i32) -> String {
    match t {
        SOMA => "soma".into(),
        AXON => "axon".into(),
        BASAL => "basal_dendrite".into(),
        APICAL => "apical_dendrite".into(),
        x => format!("type{x}"),
    }
}

/// All topology classes (for filters and the canonical-cell picker).
pub const TOPOLOGY_CLASSES: [NeuronTopology; 6] = [
    NeuronTopology::Multipolar,
    NeuronTopology::Unipolar,
    NeuronTopology::PseudoUnipolar,
    NeuronTopology::Bipolar,
    NeuronTopology::Anaxonal,
    NeuronTopology::Unknown,
];

/// Parse a topology class name.
pub fn topology_from_name(s: &str) -> NeuronTopology {
    let n = s.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    TOPOLOGY_CLASSES
        .into_iter()
        .find(|c| c.name() == n)
        .unwrap_or(NeuronTopology::Unknown)
}

/// Soma geometry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SomaMetrics {
    pub centre: [f64; 3],
    pub radius_um: f64,
    pub surface_um2: f64,
    pub kind: String,
    /// False when the file has no soma samples (centre = tree root).
    pub present: bool,
}

/// Where the soma sits relative to the neurite tree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SomaRelation {
    /// Euclidean distance from the soma centre to the neurite centroid (µm).
    pub soma_to_tree_centroid_um: f64,
    /// Path distance from the soma to where the neurites diverge (µm; 0 for
    /// multipolar cells).
    pub junction_path_um: Option<f64>,
    /// Path distance from the soma to the spike-initiation zone (µm).
    pub siz_path_um: Option<f64>,
    /// Euclidean distance from the soma centre to the SIZ (µm).
    pub siz_euclid_um: Option<f64>,
    /// Whether signals from the dendrites pass through the soma.
    pub soma_on_path: Option<bool>,
}

/// Morphometrics of one cell.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Morphometrics {
    pub total_length_um: f64,
    pub length_by_type: BTreeMap<String, f64>,
    pub area_by_type: BTreeMap<String, f64>,
    pub volume_by_type: BTreeMap<String, f64>,
    pub total_area_um2: f64,
    pub total_volume_um3: f64,
    pub sections: usize,
    pub sections_by_type: BTreeMap<String, usize>,
    pub bifurcations: usize,
    pub terminations: usize,
    pub stems: usize,
    pub stems_by_type: BTreeMap<String, usize>,
    pub max_branch_order: usize,
    /// Sections per branch order (index = order, 1 = stem).
    pub branch_order_counts: Vec<usize>,
    pub max_path_distance_um: f64,
    pub max_radial_distance_um: f64,
    pub diameter_min_um: f64,
    pub diameter_mean_um: f64,
    pub diameter_max_um: f64,
    /// Section lengths (µm), for a histogram.
    pub section_lengths_um: Vec<f64>,
    pub sholl_step_um: f64,
    /// Crossings at radius `(i + 1) * sholl_step_um`.
    pub sholl_crossings: Vec<u32>,
    pub soma: SomaMetrics,
    pub soma_relation: SomaRelation,
    pub points: usize,
    /// True when the diameters are missing (all zero) so areas/volumes are 0.
    pub diameters_missing: bool,
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    (libm::pow(a[0] - b[0], 2.0) + libm::pow(a[1] - b[1], 2.0) + libm::pow(a[2] - b[2], 2.0)).sqrt()
}

fn xyz(p: &[f64; 4]) -> [f64; 3] {
    [p[0], p[1], p[2]]
}

/// Soma centre and radius.
pub fn soma_metrics(m: &Morphology) -> SomaMetrics {
    if m.soma.is_empty() {
        let c = m
            .sections
            .iter()
            .find(|s| s.parent.is_none())
            .and_then(|s| s.points.first())
            .map(xyz)
            .unwrap_or([0.0; 3]);
        return SomaMetrics {
            centre: c,
            kind: m.soma_kind.clone(),
            present: false,
            ..Default::default()
        };
    }
    let n = m.soma.len() as f64;
    let c = [
        m.soma.iter().map(|p| p[0]).sum::<f64>() / n,
        m.soma.iter().map(|p| p[1]).sum::<f64>() / n,
        m.soma.iter().map(|p| p[2]).sum::<f64>() / n,
    ];
    let r = if m.soma.len() >= 3 && m.soma_kind == "contour" {
        m.soma.iter().map(|p| dist(xyz(p), c)).sum::<f64>() / n
    } else {
        let d = m.soma.iter().map(|p| p[3]).fold(0.0, f64::max) / 2.0;
        if d > 0.0 {
            d
        } else {
            m.soma.iter().map(|p| dist(xyz(p), c)).fold(0.0, f64::max)
        }
    };
    SomaMetrics {
        centre: c,
        radius_um: r,
        surface_um2: 4.0 * std::f64::consts::PI * r * r,
        kind: m.soma_kind.clone(),
        present: true,
    }
}

/// Branch order of every section (stems are order 1).
pub fn branch_orders(m: &Morphology) -> Vec<usize> {
    let mut order = vec![0usize; m.sections.len()];
    for i in 0..m.sections.len() {
        let mut o = 1;
        let mut p = m.sections[i].parent;
        let mut guard = 0;
        while let Some(j) = p {
            o += 1;
            p = m.sections.get(j).and_then(|s| s.parent);
            guard += 1;
            if guard > m.sections.len() {
                break;
            }
        }
        order[i] = o;
    }
    order
}

/// Morphometrics of `m`. `inference` adds the soma/SIZ relation.
pub fn morphometrics(
    m: &Morphology,
    inference: Option<&TopologyInference>,
    sholl_step_um: f64,
) -> Morphometrics {
    let soma = soma_metrics(m);
    let mut out = Morphometrics {
        soma: soma.clone(),
        sholl_step_um: if sholl_step_um > 0.0 {
            sholl_step_um
        } else {
            10.0
        },
        points: m.point_count(),
        ..Default::default()
    };
    let mut children = vec![0usize; m.sections.len()];
    for s in &m.sections {
        if let Some(p) = s.parent
            && p < children.len()
        {
            children[p] += 1;
        }
    }
    let orders = branch_orders(m);
    let mut dsum = 0.0;
    let mut dn = 0usize;
    let mut dmin = f64::INFINITY;
    let mut dmax: f64 = 0.0;
    let mut centroid = [0.0f64; 3];
    let mut centroid_w = 0.0;
    let mut segs: Vec<([f64; 3], [f64; 3])> = Vec::new();
    for (i, s) in m.sections.iter().enumerate() {
        let t = section_type_name(s.section_type);
        let len = s.length();
        out.total_length_um += len;
        *out.length_by_type.entry(t.clone()).or_default() += len;
        *out.sections_by_type.entry(t.clone()).or_default() += 1;
        out.section_lengths_um.push(len);
        if s.parent.is_none() {
            out.stems += 1;
            *out.stems_by_type.entry(t.clone()).or_default() += 1;
        }
        match children[i] {
            0 => out.terminations += 1,
            1 => {}
            _ => out.bifurcations += 1,
        }
        let o = orders[i];
        out.max_branch_order = out.max_branch_order.max(o);
        if out.branch_order_counts.len() <= o {
            out.branch_order_counts.resize(o + 1, 0);
        }
        out.branch_order_counts[o] += 1;
        let (mut area, mut vol) = (0.0, 0.0);
        for w in s.points.windows(2) {
            let (a, b) = (xyz(&w[0]), xyz(&w[1]));
            let l = dist(a, b);
            let (r1, r2) = (w[0][3] / 2.0, w[1][3] / 2.0);
            area += std::f64::consts::PI * (r1 + r2) * (libm::pow(r1 - r2, 2.0) + l * l).sqrt();
            vol += std::f64::consts::PI * l / 3.0 * (r1 * r1 + r1 * r2 + r2 * r2);
            let mid = [
                (a[0] + b[0]) / 2.0,
                (a[1] + b[1]) / 2.0,
                (a[2] + b[2]) / 2.0,
            ];
            for k in 0..3 {
                centroid[k] += mid[k] * l;
            }
            centroid_w += l;
            segs.push((a, b));
        }
        for p in &s.points {
            if p[3] > 0.0 {
                dsum += p[3];
                dn += 1;
                dmin = dmin.min(p[3]);
                dmax = dmax.max(p[3]);
            }
            out.max_radial_distance_um = out.max_radial_distance_um.max(dist(xyz(p), soma.centre));
        }
        *out.area_by_type.entry(t.clone()).or_default() += area;
        *out.volume_by_type.entry(t).or_default() += vol;
        out.total_area_um2 += area;
        out.total_volume_um3 += vol;
        if children[i] == 0
            && let Some(pd) = m.path_distance(i, 1.0)
        {
            out.max_path_distance_um = out.max_path_distance_um.max(pd);
        }
    }
    out.sections = m.sections.len();
    out.diameters_missing = dn == 0;
    if dn > 0 {
        out.diameter_mean_um = dsum / dn as f64;
        out.diameter_min_um = dmin;
        out.diameter_max_um = dmax;
    }
    // Sholl crossings.
    let step = out.sholl_step_um;
    let shells = ((out.max_radial_distance_um / step).ceil() as usize).min(2000);
    let mut sholl = vec![0u32; shells];
    for (a, b) in &segs {
        let (da, db) = (dist(*a, soma.centre), dist(*b, soma.centre));
        let (lo, hi) = if da < db { (da, db) } else { (db, da) };
        let first = (lo / step).floor() as usize;
        let last = ((hi / step).ceil() as usize).min(shells);
        for k in first..last {
            let r = (k + 1) as f64 * step;
            if lo < r && r <= hi {
                sholl[k] += 1;
            }
        }
    }
    out.sholl_crossings = sholl;
    let tree_centroid = if centroid_w > 0.0 {
        [
            centroid[0] / centroid_w,
            centroid[1] / centroid_w,
            centroid[2] / centroid_w,
        ]
    } else {
        soma.centre
    };
    out.soma_relation.soma_to_tree_centroid_um = dist(soma.centre, tree_centroid);
    if let Some(inf) = inference {
        out.soma_relation.soma_on_path = inf.soma_on_path;
        if let Some(site) = &inf.initiation_site {
            out.soma_relation.junction_path_um = Some(site.junction_distance_um);
            out.soma_relation.siz_path_um = Some(site.path_distance_um);
            out.soma_relation.siz_euclid_um = site.point.map(|p| dist(p, soma.centre));
        }
    }
    out
}

/// A drawable segment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RenderSegment {
    pub a: [f32; 3],
    pub b: [f32; 3],
    /// Diameters (µm) at `a` and `b`.
    pub da: f32,
    pub db: f32,
    pub section_type: i32,
    pub section: u32,
}

/// Geometry for the 3D viewers (µm, soma-centred).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MorphRender {
    pub soma_centre: [f32; 3],
    pub soma_radius: f32,
    pub soma_present: bool,
    pub segments: Vec<RenderSegment>,
    pub siz: Option<[f32; 3]>,
    pub junction: Option<[f32; 3]>,
    /// Half-extent of the bounding box around the soma (µm).
    pub extent: f32,
    /// Segments dropped to keep the geometry under the limit.
    pub decimated: bool,
}

/// The 3D point at `pos` (0-1) along section `section`.
pub fn point_at(m: &Morphology, section: usize, pos: f64) -> Option<[f64; 3]> {
    let s = m.sections.get(section)?;
    let total = s.length();
    if s.points.is_empty() {
        return None;
    }
    if total <= 0.0 {
        return Some(xyz(&s.points[0]));
    }
    let target = total * pos.clamp(0.0, 1.0);
    let mut acc = 0.0;
    for w in s.points.windows(2) {
        let l = dist(xyz(&w[0]), xyz(&w[1]));
        if acc + l >= target && l > 0.0 {
            let f = (target - acc) / l;
            return Some([
                w[0][0] + f * (w[1][0] - w[0][0]),
                w[0][1] + f * (w[1][1] - w[0][1]),
                w[0][2] + f * (w[1][2] - w[0][2]),
            ]);
        }
        acc += l;
    }
    s.points.last().map(xyz)
}

/// Render geometry, at most `max_segments` segments.
pub fn render(
    m: &Morphology,
    inference: Option<&TopologyInference>,
    max_segments: usize,
) -> MorphRender {
    let soma = soma_metrics(m);
    let c = soma.centre;
    let rel = |p: [f64; 3]| {
        [
            (p[0] - c[0]) as f32,
            (p[1] - c[1]) as f32,
            (p[2] - c[2]) as f32,
        ]
    };
    let total: usize = m
        .sections
        .iter()
        .map(|s| s.points.len().saturating_sub(1))
        .sum();
    let stride = total.div_ceil(max_segments.max(1)).max(1);
    let mut out = MorphRender {
        soma_centre: [0.0; 3],
        soma_radius: soma.radius_um as f32,
        soma_present: soma.present,
        decimated: stride > 1,
        ..Default::default()
    };
    let mut extent: f32 = soma.radius_um as f32;
    for (si, s) in m.sections.iter().enumerate() {
        // Keep the first and last point of every section; stride the rest.
        let n = s.points.len();
        if n < 2 {
            continue;
        }
        let mut idx: Vec<usize> = (0..n).step_by(stride).collect();
        if *idx.last().unwrap_or(&0) != n - 1 {
            idx.push(n - 1);
        }
        for w in idx.windows(2) {
            let (pa, pb) = (&s.points[w[0]], &s.points[w[1]]);
            let (a, b) = (rel(xyz(pa)), rel(xyz(pb)));
            for v in a.iter().chain(b.iter()) {
                extent = extent.max(v.abs());
            }
            out.segments.push(RenderSegment {
                a,
                b,
                da: pa[3] as f32,
                db: pb[3] as f32,
                section_type: s.section_type,
                section: si as u32,
            });
        }
    }
    if let Some(inf) = inference
        && let Some(site) = &inf.initiation_site
    {
        let p = site
            .point
            .or_else(|| site.section.and_then(|s| point_at(m, s, site.position)));
        out.siz = p.map(rel);
        if site.junction_distance_um > 0.0 {
            // Junction: walk from the SIZ section towards the soma until the
            // path distance drops to the junction distance.
            if let Some(mut sec) = site.section {
                let mut guard = 0;
                loop {
                    let start = m
                        .sections
                        .get(sec)
                        .and_then(|s| s.parent)
                        .and_then(|p| m.path_distance(p, 1.0))
                        .unwrap_or(0.0);
                    if start <= site.junction_distance_um + 1e-6 {
                        let len = m.sections[sec].length().max(1e-9);
                        let pos = ((site.junction_distance_um - start) / len).clamp(0.0, 1.0);
                        out.junction = point_at(m, sec, pos).map(rel);
                        break;
                    }
                    match m.sections.get(sec).and_then(|s| s.parent) {
                        Some(p) => sec = p,
                        None => break,
                    }
                    guard += 1;
                    if guard > m.sections.len() {
                        break;
                    }
                }
            }
        }
    }
    out.extent = extent.max(1.0);
    out
}

/// A loaded, analysed morphology.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MorphologyReport {
    pub name: String,
    pub format: String,
    /// `file`, `canonical` (no reconstruction), `circuit` (from a SONATA
    /// store) or `network` (AARNN display geometry).
    pub origin: String,
    pub inference: TopologyInference,
    pub metrics: Morphometrics,
    pub render: MorphRender,
    pub metadata: BTreeMap<String, serde_json::Value>,
    pub species: Option<String>,
    /// Standard (NeuroM-named) measurements per structural domain.
    #[serde(default)]
    pub measurements: Vec<super::measure::MeasurementKind>,
}

/// Analyse a morphology.
pub fn analyse(
    name: &str,
    format: &str,
    origin: &str,
    m: &Morphology,
    hints: &TopologyHints,
    max_segments: usize,
) -> MorphologyReport {
    let inference = infer(m, hints);
    MorphologyReport {
        name: name.into(),
        format: format.into(),
        origin: origin.into(),
        metrics: morphometrics(m, Some(&inference), 10.0),
        render: render(m, Some(&inference), max_segments),
        metadata: m.metadata.clone(),
        species: hints.species.clone(),
        measurements: super::measure::measurements(m),
        inference,
    }
}

/// Load a morphology file (`.swc`, `.asc`, `.h5`).
pub fn load_file(path: &Path) -> anyhow::Result<Morphology> {
    aarnn_sonata::morph::read_file(path)?.morphology()
}

/// Parse an uploaded text morphology (`swc` or `asc`).
pub fn parse_text(format: &str, content: &str) -> anyhow::Result<Morphology> {
    match format
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "swc" => Ok(aarnn_sonata::morph::swc_morphology(
            &aarnn_sonata::morph::parse_swc(content)?,
        )),
        "asc" => Ok(aarnn_sonata::morph::asc_morphology(
            &aarnn_sonata::morph::parse_asc(content)?,
        )),
        other => anyhow::bail!("unsupported text morphology format {other:?} (swc or asc)"),
    }
}

/// Load and analyse a morphology file.
pub fn analyse_file(
    path: &Path,
    hints: &TopologyHints,
    max_segments: usize,
) -> anyhow::Result<(Morphology, MorphologyReport)> {
    let m = load_file(path)?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let format = path
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let r = analyse(&name, &format, "file", &m, hints, max_segments);
    Ok((m, r))
}

fn section(t: i32, parent: Option<usize>, pts: &[[f64; 4]]) -> Section {
    Section {
        section_type: t,
        parent,
        points: pts.to_vec(),
        perimeters: vec![],
    }
}

/// Straight, tapering neurite from `from` along `dir` (unit-ish), `n`
/// points.
fn neurite(from: [f64; 3], dir: [f64; 3], len: f64, d0: f64, d1: f64) -> Vec<[f64; 4]> {
    let n = 6;
    let norm = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2])
        .sqrt()
        .max(1e-9);
    (0..n)
        .map(|i| {
            let f = i as f64 / (n - 1) as f64;
            [
                from[0] + dir[0] / norm * len * f,
                from[1] + dir[1] / norm * len * f,
                from[2] + dir[2] / norm * len * f,
                d0 + (d1 - d0) * f,
            ]
        })
        .collect()
}

/// A canonical cell of a topology class, for neurons with no
/// reconstruction. Dimensions are typical, not fitted; the metadata says
/// so and every viewer labels it "canonical".
pub fn canonical(class: NeuronTopology) -> Morphology {
    let mut m = Morphology {
        soma_kind: "single_point".into(),
        ..Default::default()
    };
    let mut sec = |t: i32, p: Option<usize>, pts: Vec<[f64; 4]>| {
        m.sections.push(section(t, p, &pts));
        m.sections.len() - 1
    };
    let soma_d;
    match class {
        NeuronTopology::Multipolar | NeuronTopology::Unknown => {
            // Pyramidal-like: 4 basal stems, an apical trunk with a tuft, an
            // axon from the soma.
            soma_d = 18.0;
            for (k, dir) in [
                [1.0, -0.3, 0.2],
                [-1.0, -0.4, 0.1],
                [0.3, -0.5, 1.0],
                [-0.2, -0.6, -1.0],
            ]
            .iter()
            .enumerate()
            {
                sec(
                    BASAL,
                    None,
                    neurite([0.0; 3], *dir, 120.0 + 10.0 * k as f64, 2.0, 1.0),
                );
            }
            let trunk = sec(
                APICAL,
                None,
                neurite([0.0, 9.0, 0.0], [0.0, 1.0, 0.0], 350.0, 3.0, 1.5),
            );
            sec(
                APICAL,
                Some(trunk),
                neurite([0.0, 359.0, 0.0], [0.6, 1.0, 0.0], 120.0, 1.2, 0.6),
            );
            sec(
                APICAL,
                Some(trunk),
                neurite([0.0, 359.0, 0.0], [-0.6, 1.0, 0.2], 120.0, 1.2, 0.6),
            );
            sec(
                AXON,
                None,
                neurite([0.0, -9.0, 0.0], [0.0, -1.0, 0.1], 400.0, 1.0, 0.5),
            );
        }
        NeuronTopology::Unipolar => {
            // Insect-like: soma in the cortex rind on a single cell-body
            // fibre; dendritic and axonal arbours branch off past the
            // junction, the SIZ lies on the axonal side.
            soma_d = 8.0;
            let cbf = sec(
                BASAL,
                None,
                neurite([0.0, 4.0, 0.0], [0.0, 1.0, 0.0], 60.0, 1.2, 1.0),
            );
            let d1 = sec(
                BASAL,
                Some(cbf),
                neurite([0.0, 64.0, 0.0], [1.0, 0.6, 0.0], 110.0, 0.8, 0.3),
            );
            sec(
                BASAL,
                Some(d1),
                neurite([95.0, 121.0, 0.0], [0.4, 1.0, 0.3], 50.0, 0.4, 0.2),
            );
            sec(
                BASAL,
                Some(cbf),
                neurite([0.0, 64.0, 0.0], [0.6, 1.0, -0.5], 90.0, 0.7, 0.3),
            );
            sec(
                AXON,
                Some(cbf),
                neurite([0.0, 64.0, 0.0], [-1.0, 0.3, 0.0], 260.0, 0.9, 0.5),
            );
        }
        NeuronTopology::PseudoUnipolar => {
            // Dorsal-root-ganglion-like: one stem that splits into a
            // peripheral and a central axon branch.
            soma_d = 30.0;
            let stem = sec(
                AXON,
                None,
                neurite([0.0, 15.0, 0.0], [0.0, 1.0, 0.0], 80.0, 2.0, 2.0),
            );
            sec(
                AXON,
                Some(stem),
                neurite([0.0, 95.0, 0.0], [1.0, 0.0, 0.0], 500.0, 2.0, 1.5),
            );
            sec(
                AXON,
                Some(stem),
                neurite([0.0, 95.0, 0.0], [-1.0, 0.0, 0.0], 400.0, 1.5, 1.0),
            );
        }
        NeuronTopology::Bipolar => {
            soma_d = 10.0;
            sec(
                BASAL,
                None,
                neurite([0.0, 5.0, 0.0], [0.0, 1.0, 0.0], 150.0, 1.5, 0.5),
            );
            sec(
                AXON,
                None,
                neurite([0.0, -5.0, 0.0], [0.0, -1.0, 0.0], 250.0, 0.8, 0.5),
            );
        }
        NeuronTopology::Anaxonal => {
            soma_d = 9.0;
            for dir in [
                [1.0, 0.2, 0.0],
                [-1.0, 0.1, 0.3],
                [0.1, 1.0, -0.2],
                [0.0, -1.0, 0.4],
            ] {
                sec(BASAL, None, neurite([0.0; 3], dir, 90.0, 1.0, 0.3));
            }
        }
    }
    m.soma = vec![[0.0, 0.0, 0.0, soma_d]];
    m.metadata.insert(
        "canonical".into(),
        serde_json::json!({
            "class": class.name(),
            "note": "typical dimensions for the class, not a reconstruction"
        }),
    );
    m
}

/// One row of a side-by-side comparison.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompareRow {
    pub metric: String,
    pub unit: String,
    pub a: f64,
    pub b: f64,
    /// `b / a` when `a` is non-zero.
    pub ratio: Option<f64>,
}

/// Compare two analysed morphologies metric by metric.
pub fn compare(a: &MorphologyReport, b: &MorphologyReport) -> Vec<CompareRow> {
    let mut rows = Vec::new();
    let mut push = |metric: &str, unit: &str, x: f64, y: f64| {
        rows.push(CompareRow {
            metric: metric.into(),
            unit: unit.into(),
            a: x,
            b: y,
            ratio: (x != 0.0).then(|| y / x),
        });
    };
    let (ma, mb) = (&a.metrics, &b.metrics);
    push("total length", "µm", ma.total_length_um, mb.total_length_um);
    push("total area", "µm²", ma.total_area_um2, mb.total_area_um2);
    push(
        "total volume",
        "µm³",
        ma.total_volume_um3,
        mb.total_volume_um3,
    );
    push("sections", "", ma.sections as f64, mb.sections as f64);
    push("stems", "", ma.stems as f64, mb.stems as f64);
    push(
        "bifurcations",
        "",
        ma.bifurcations as f64,
        mb.bifurcations as f64,
    );
    push(
        "terminations",
        "",
        ma.terminations as f64,
        mb.terminations as f64,
    );
    push(
        "max branch order",
        "",
        ma.max_branch_order as f64,
        mb.max_branch_order as f64,
    );
    push(
        "max path distance",
        "µm",
        ma.max_path_distance_um,
        mb.max_path_distance_um,
    );
    push(
        "max radial distance",
        "µm",
        ma.max_radial_distance_um,
        mb.max_radial_distance_um,
    );
    push(
        "mean diameter",
        "µm",
        ma.diameter_mean_um,
        mb.diameter_mean_um,
    );
    push("soma radius", "µm", ma.soma.radius_um, mb.soma.radius_um);
    push(
        "soma to tree centroid",
        "µm",
        ma.soma_relation.soma_to_tree_centroid_um,
        mb.soma_relation.soma_to_tree_centroid_um,
    );
    push(
        "soma to junction (path)",
        "µm",
        ma.soma_relation.junction_path_um.unwrap_or(0.0),
        mb.soma_relation.junction_path_um.unwrap_or(0.0),
    );
    push(
        "soma to SIZ (path)",
        "µm",
        ma.soma_relation.siz_path_um.unwrap_or(0.0),
        mb.soma_relation.siz_path_um.unwrap_or(0.0),
    );
    let types: std::collections::BTreeSet<&String> = ma
        .length_by_type
        .keys()
        .chain(mb.length_by_type.keys())
        .collect();
    for t in types {
        push(
            &format!("{t} length"),
            "µm",
            ma.length_by_type.get(t).copied().unwrap_or(0.0),
            mb.length_by_type.get(t).copied().unwrap_or(0.0),
        );
    }
    // Standard measurements present in either cell (raw value or mean).
    let key =
        |k: &super::measure::MeasurementKind| (k.structural_domain.clone(), k.pref_label.clone());
    let mut keys: Vec<(String, String)> = Vec::new();
    for k in a.measurements.iter().chain(b.measurements.iter()) {
        if !keys.contains(&key(k)) {
            keys.push(key(k));
        }
    }
    for (domain, label) in keys {
        fn find<'r>(
            r: &'r MorphologyReport,
            domain: &str,
            label: &str,
        ) -> Option<&'r super::measure::MeasurementKind> {
            r.measurements
                .iter()
                .find(|k| k.structural_domain == domain && k.pref_label == label)
        }
        let (ka, kb) = (find(a, &domain, &label), find(b, &domain, &label));
        let unit = ka
            .or(kb)
            .and_then(|k| k.measurement_items.first())
            .map(|i| i.unit.clone())
            .unwrap_or_default();
        let unit = if unit == "dimensionless" {
            String::new()
        } else {
            unit
        };
        push(
            &format!("{domain}: {label}"),
            &unit,
            ka.and_then(|k| k.headline()).unwrap_or(0.0),
            kb.and_then(|k| k.headline()).unwrap_or(0.0),
        );
    }
    rows
}
