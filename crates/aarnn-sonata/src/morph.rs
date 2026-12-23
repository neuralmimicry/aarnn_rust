// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Neuron morphologies referenced by SONATA node attributes: SWC,
//! Neurolucida ASC and the Blue Brain H5v1 format (single files and merged
//! containers). Each is kept twice:
//!
//! - **losslessly** ([`MorphSource`]): every SWC sample and comment line, the
//!   whole ASC s-expression tree (markers, spines, colours, names, endings,
//!   comments, numbers as written), the whole H5 tree (points, structure,
//!   perimeters, organelles, metadata attributes) with its datatypes. It is
//!   written back unchanged by [`MorphSource::write`].
//! - **typed** ([`Morphology`]): soma, section tree with types and every
//!   point's diameter, perimeters, mitochondria, endoplasmic reticulum,
//!   markers and spines, for AARNN's morphology model and fidelity levels.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::h5::{self, H5Group, Values};

/// SWC / H5 section types (Cannon et al.): 1 soma, 2 axon, 3 basal
/// dendrite, 4 apical dendrite, larger values custom.
pub const SOMA: i32 = 1;
pub const AXON: i32 = 2;
pub const BASAL: i32 = 3;
pub const APICAL: i32 = 4;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub section_type: i32,
    pub parent: Option<usize>,
    /// x, y, z, diameter (µm).
    pub points: Vec<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perimeters: Vec<f64>,
}

impl Section {
    /// Path length along the section's points (µm).
    pub fn length(&self) -> f64 {
        self.points
            .windows(2)
            .map(|w| {
                let d = [w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]];
                (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
            })
            .sum()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mitochondrion {
    pub parent: Option<usize>,
    /// Neurite section of each point, its relative offset along the
    /// section and the mitochondrion's diameter there.
    pub neurite_section: Vec<i64>,
    pub offset: Vec<f64>,
    pub diameter: Vec<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EndoplasmicReticulum {
    pub section_index: i64,
    pub volume: f64,
    pub surface_area: f64,
    pub filament_count: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub label: String,
    pub section: Option<usize>,
    pub points: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spine {
    pub section: Option<usize>,
    pub point: [f64; 4],
}

/// The typed morphology AARNN uses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Morphology {
    /// Soma points (SWC samples, H5 soma section or ASC contour).
    pub soma: Vec<[f64; 4]>,
    /// `single_point`, `three_point_cylinders`, `cylinders`, `contour`, `undefined`.
    pub soma_kind: String,
    pub sections: Vec<Section>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mitochondria: Vec<Mitochondrion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endoplasmic_reticulum: Vec<EndoplasmicReticulum>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spines: Vec<Spine>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

impl Morphology {
    /// Total neurite length per section type (µm).
    pub fn length_by_type(&self) -> BTreeMap<i32, f64> {
        let mut m = BTreeMap::new();
        for s in &self.sections {
            *m.entry(s.section_type).or_insert(0.0) += s.length();
        }
        m
    }

    /// Path distance from the soma to `pos` (0-1) along section `id` (µm).
    pub fn path_distance(&self, id: usize, pos: f64) -> Option<f64> {
        let s = self.sections.get(id)?;
        let mut d = s.length() * pos.clamp(0.0, 1.0);
        let mut p = s.parent;
        let mut guard = 0;
        while let Some(i) = p {
            let ps = self.sections.get(i)?;
            d += ps.length();
            p = ps.parent;
            guard += 1;
            if guard > self.sections.len() {
                return None;
            }
        }
        Some(d)
    }

    pub fn point_count(&self) -> usize {
        self.soma.len() + self.sections.iter().map(|s| s.points.len()).sum::<usize>()
    }

    /// Standard morphometrics (NeuroM-style definitions).
    pub fn morphometrics(&self) -> Morphometrics {
        let n = self.sections.len();
        let mut children = vec![0usize; n];
        for s in &self.sections {
            if let Some(p) = s.parent {
                if p < n {
                    children[p] += 1;
                }
            }
        }
        let mut order = vec![0u32; n];
        for i in 0..n {
            // Parents precede children in every format the reader accepts;
            // fall back to a walk otherwise.
            order[i] = match self.sections[i].parent {
                Some(p) if p < i => order[p] + 1,
                Some(_) => {
                    let mut k = 0;
                    let mut q = self.sections[i].parent;
                    while let Some(x) = q {
                        k += 1;
                        q = self.sections.get(x).and_then(|s| s.parent);
                        if k > n as u32 {
                            break;
                        }
                    }
                    k
                }
                None => 0,
            };
        }
        let mut by_type: BTreeMap<String, TypeMetrics> = BTreeMap::new();
        let centre = if self.soma.is_empty() {
            [0.0; 3]
        } else {
            let k = self.soma.len() as f64;
            [0, 1, 2].map(|d| self.soma.iter().map(|p| p[d]).sum::<f64>() / k)
        };
        let mut sholl: BTreeMap<u64, u64> = BTreeMap::new();
        let step = 10.0;
        let mut max_path: f64 = 0.0;
        let mut max_radial: f64 = 0.0;
        for (i, s) in self.sections.iter().enumerate() {
            let t = by_type.entry(type_label(s.section_type)).or_default();
            t.sections += 1;
            if children[i] >= 2 {
                t.bifurcations += 1;
            }
            if children[i] == 0 {
                t.terminals += 1;
            }
            if s.parent.is_none() {
                t.stems += 1;
            }
            t.max_branch_order = t.max_branch_order.max(order[i]);
            for w in s.points.windows(2) {
                let (a, b) = (w[0], w[1]);
                let h = (crate::sq(b[0] - a[0]) + crate::sq(b[1] - a[1]) + crate::sq(b[2] - a[2]))
                    .sqrt();
                let (r1, r2) = (a[3] / 2.0, b[3] / 2.0);
                // Frustum: lateral area and volume.
                let slant = (h * h + crate::sq(r1 - r2)).sqrt();
                t.length_um += h;
                t.area_um2 += std::f64::consts::PI * (r1 + r2) * slant;
                t.volume_um3 += std::f64::consts::PI * h * (r1 * r1 + r1 * r2 + r2 * r2) / 3.0;
                // Sholl crossings of 10 um shells.
                let ra = (crate::sq(a[0] - centre[0])
                    + crate::sq(a[1] - centre[1])
                    + crate::sq(a[2] - centre[2]))
                .sqrt();
                let rb = (crate::sq(b[0] - centre[0])
                    + crate::sq(b[1] - centre[1])
                    + crate::sq(b[2] - centre[2]))
                .sqrt();
                let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
                let mut k = (lo / step).floor() as u64 + 1;
                while (k as f64) * step <= hi {
                    *sholl.entry(k * step as u64).or_default() += 1;
                    k += 1;
                }
                max_radial = max_radial.max(rb).max(ra);
            }
            if let Some(d) = self.path_distance(i, 1.0) {
                max_path = max_path.max(d);
            }
        }
        let soma_radius = if self.soma.is_empty() {
            0.0
        } else {
            let k = self.soma.len() as f64;
            let mean_r = self.soma.iter().map(|p| p[3] / 2.0).sum::<f64>() / k;
            let spread = self
                .soma
                .iter()
                .map(|p| {
                    (crate::sq(p[0] - centre[0])
                        + crate::sq(p[1] - centre[1])
                        + crate::sq(p[2] - centre[2]))
                    .sqrt()
                })
                .fold(0.0f64, f64::max);
            mean_r.max(spread)
        };
        Morphometrics {
            sections: n as u64,
            points: self.point_count() as u64,
            soma_radius_um: soma_radius,
            soma_kind: self.soma_kind.clone(),
            max_path_distance_um: max_path,
            max_radial_distance_um: max_radial,
            by_type,
            sholl_10um: sholl,
            mitochondria: self.mitochondria.len() as u64,
            er_sections: self.endoplasmic_reticulum.len() as u64,
            spines: self.spines.len() as u64,
            markers: self.markers.len() as u64,
        }
    }
}

pub fn type_label(t: i32) -> String {
    match t {
        SOMA => "soma".into(),
        AXON => "axon".into(),
        BASAL => "basal_dendrite".into(),
        APICAL => "apical_dendrite".into(),
        x => format!("custom_{x}"),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TypeMetrics {
    pub sections: u64,
    pub stems: u64,
    pub bifurcations: u64,
    pub terminals: u64,
    pub max_branch_order: u32,
    pub length_um: f64,
    pub area_um2: f64,
    pub volume_um3: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Morphometrics {
    pub sections: u64,
    pub points: u64,
    pub soma_radius_um: f64,
    pub soma_kind: String,
    pub max_path_distance_um: f64,
    pub max_radial_distance_um: f64,
    pub by_type: BTreeMap<String, TypeMetrics>,
    /// Neurite crossings per 10 um shell radius (Sholl).
    pub sholl_10um: BTreeMap<u64, u64>,
    pub mitochondria: u64,
    pub er_sections: u64,
    pub spines: u64,
    pub markers: u64,
}

// ------------------------------------------------------------------ lossless

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum SwcLine {
    Comment {
        text: String,
    },
    Sample {
        id: i64,
        kind: i32,
        x: f64,
        y: f64,
        z: f64,
        r: f64,
        parent: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra: Vec<String>,
    },
}

/// One node of a Neurolucida ASC s-expression.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", content = "v", rename_all = "snake_case")]
pub enum Sx {
    List(Vec<Sx>),
    /// `<( ... )>` spine.
    Spine(Vec<Sx>),
    /// A bare token as written (numbers keep their text).
    Atom(String),
    Str(String),
    Bar,
    Comment(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum MorphSource {
    Swc {
        lines: Vec<SwcLine>,
    },
    Asc {
        tree: Vec<Sx>,
    },
    /// A whole H5v1 file, or one morphology's group of a merged container.
    H5 {
        root: H5Group,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MorphologyRecord {
    /// The node attribute value (`morphology`, without extension).
    pub name: String,
    /// `swc`, `asc` or `h5`.
    pub format: String,
    /// File (relative to the circuit base) and, for a container, the group.
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_group: Option<String>,
    pub source: MorphSource,
    pub morphology: Morphology,
}

// ------------------------------------------------------------------ SWC

pub fn parse_swc(text: &str) -> Result<Vec<SwcLine>> {
    let mut out = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('#') {
            out.push(SwcLine::Comment {
                text: line.to_string(),
            });
            continue;
        }
        let f: Vec<&str> = t.split_whitespace().collect();
        if f.len() < 7 {
            bail!("SWC line {}: {} fields", n + 1, f.len());
        }
        let num = |s: &str| -> Result<f64> {
            s.parse::<f64>()
                .with_context(|| format!("SWC line {}: {s:?}", n + 1))
        };
        out.push(SwcLine::Sample {
            id: num(f[0])? as i64,
            kind: num(f[1])? as i32,
            x: num(f[2])?,
            y: num(f[3])?,
            z: num(f[4])?,
            r: num(f[5])?,
            parent: num(f[6])? as i64,
            extra: f[7..].iter().map(|s| s.to_string()).collect(),
        });
    }
    Ok(out)
}

pub fn write_swc(lines: &[SwcLine]) -> String {
    let mut s = String::new();
    for l in lines {
        match l {
            SwcLine::Comment { text } => s.push_str(text),
            SwcLine::Sample {
                id,
                kind,
                x,
                y,
                z,
                r,
                parent,
                extra,
            } => {
                s.push_str(&format!("{id} {kind} {x} {y} {z} {r} {parent}"));
                for e in extra {
                    s.push(' ');
                    s.push_str(e);
                }
            }
        }
        s.push('\n');
    }
    s
}

/// SWC samples -> sections (MorphIO semantics: a section is an unbranched
/// run of samples of one type; a child section starts with a copy of its
/// parent's last point; soma samples form the soma).
pub fn swc_morphology(lines: &[SwcLine]) -> Morphology {
    struct S {
        kind: i32,
        p: [f64; 4],
        parent: i64,
    }
    let mut samples: BTreeMap<i64, S> = BTreeMap::new();
    let mut order = Vec::new();
    for l in lines {
        if let SwcLine::Sample {
            id,
            kind,
            x,
            y,
            z,
            r,
            parent,
            ..
        } = l
        {
            samples.insert(
                *id,
                S {
                    kind: *kind,
                    p: [*x, *y, *z, 2.0 * r],
                    parent: *parent,
                },
            );
            order.push(*id);
        }
    }
    let mut children: BTreeMap<i64, usize> = BTreeMap::new();
    for s in samples.values() {
        *children.entry(s.parent).or_insert(0) += 1;
    }
    let mut m = Morphology::default();
    let mut sec_of: BTreeMap<i64, usize> = BTreeMap::new();
    for id in order {
        let s = &samples[&id];
        if s.kind == SOMA {
            m.soma.push(s.p);
            continue;
        }
        let parent = samples.get(&s.parent);
        let continues = parent.is_some_and(|ps| {
            ps.kind == s.kind && ps.kind != SOMA && children.get(&s.parent).copied() == Some(1)
        });
        if continues {
            if let Some(&si) = sec_of.get(&s.parent) {
                m.sections[si].points.push(s.p);
                sec_of.insert(id, si);
                continue;
            }
        }
        let parent_sec = parent
            .filter(|ps| ps.kind != SOMA)
            .and_then(|_| sec_of.get(&s.parent).copied());
        let mut points = Vec::new();
        if let (Some(ps), Some(_)) = (parent, parent_sec) {
            points.push(ps.p);
        }
        points.push(s.p);
        m.sections.push(Section {
            section_type: s.kind,
            parent: parent_sec,
            points,
            perimeters: vec![],
        });
        sec_of.insert(id, m.sections.len() - 1);
    }
    m.soma_kind = match m.soma.len() {
        0 => "undefined",
        1 => "single_point",
        3 => "three_point_cylinders",
        _ => "cylinders",
    }
    .into();
    m
}

// ------------------------------------------------------------------ ASC

pub fn parse_asc(text: &str) -> Result<Vec<Sx>> {
    let b: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    fn atom_end(c: char) -> bool {
        c.is_whitespace() || matches!(c, '(' | ')' | '|' | '<' | '>' | ';' | '"' | ',')
    }
    fn parse_seq(b: &[char], i: &mut usize, close: Option<char>) -> Result<Vec<Sx>> {
        let mut out = Vec::new();
        while *i < b.len() {
            let c = b[*i];
            if c.is_whitespace() || c == ',' {
                *i += 1;
            } else if c == ';' {
                let start = *i + 1;
                while *i < b.len() && b[*i] != '\n' {
                    *i += 1;
                }
                out.push(Sx::Comment(
                    b[start..*i]
                        .iter()
                        .collect::<String>()
                        .trim_end()
                        .to_string(),
                ));
            } else if c == '(' {
                *i += 1;
                out.push(Sx::List(parse_seq(b, i, Some(')'))?));
            } else if c == '<' {
                *i += 1;
                // `<( ... )>`: a spine holding one point list.
                let inner = parse_seq(b, i, Some('>'))?;
                out.push(Sx::Spine(inner));
            } else if Some(c) == close {
                *i += 1;
                return Ok(out);
            } else if c == ')' || c == '>' {
                bail!("unbalanced {c:?} at {}", *i);
            } else if c == '|' {
                *i += 1;
                out.push(Sx::Bar);
            } else if c == '"' {
                *i += 1;
                let start = *i;
                while *i < b.len() && b[*i] != '"' {
                    *i += 1;
                }
                out.push(Sx::Str(b[start..*i].iter().collect()));
                *i += 1;
            } else {
                let start = *i;
                while *i < b.len() && !atom_end(b[*i]) {
                    *i += 1;
                }
                out.push(Sx::Atom(b[start..*i].iter().collect()));
            }
        }
        if close.is_some() {
            bail!("unterminated list");
        }
        Ok(out)
    }
    parse_seq(&b, &mut i, None)
}

pub fn write_asc(tree: &[Sx]) -> String {
    fn w(x: &Sx, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        match x {
            Sx::List(items) | Sx::Spine(items) => {
                let spine = matches!(x, Sx::Spine(_));
                let flat = items.iter().all(|c| matches!(c, Sx::Atom(_) | Sx::Str(_)));
                out.push_str(&pad);
                out.push_str(if spine { "<" } else { "(" });
                if flat {
                    let parts: Vec<String> = items.iter().map(token).collect();
                    out.push_str(&parts.join(" "));
                } else {
                    out.push('\n');
                    for c in items {
                        w(c, depth + 1, out);
                    }
                    out.push_str(&pad);
                }
                out.push_str(if spine { ">" } else { ")" });
                out.push('\n');
            }
            Sx::Comment(c) => {
                out.push_str(&pad);
                out.push(';');
                out.push_str(c);
                out.push('\n');
            }
            other => {
                out.push_str(&pad);
                out.push_str(&token(other));
                out.push('\n');
            }
        }
    }
    fn token(x: &Sx) -> String {
        match x {
            Sx::Atom(a) => a.clone(),
            Sx::Str(s) => format!("\"{s}\""),
            Sx::Bar => "|".into(),
            _ => String::new(),
        }
    }
    let mut out = String::new();
    for x in tree {
        w(x, 0, &mut out);
    }
    out
}

const MARKERS: &[&str] = &[
    "Dot",
    "OpenCircle",
    "FilledCircle",
    "Plus",
    "Cross",
    "OpenStar",
    "FilledStar",
    "OpenQuadStar",
    "FilledQuadStar",
    "OpenSquare",
    "FilledSquare",
    "OpenDiamond",
    "FilledDiamond",
    "OpenUpTriangle",
    "FilledUpTriangle",
    "OpenDownTriangle",
    "FilledDownTriangle",
    "Circle1",
    "Circle2",
    "Circle3",
    "Circle4",
    "Circle5",
    "Circle6",
    "Circle7",
    "Circle8",
    "Circle9",
    "Flower",
    "Flower2",
    "Flower3",
    "SnowFlake",
    "Splat",
    "Asterisk",
    "MalteseCross",
    "Pinwheel",
    "TriStar",
    "GunSight",
    "Square",
    "CircleArrow",
    "CircleCross",
    "DoubleCircle",
    "TexacoStar",
    "ShadedStar",
];

fn as_point(items: &[Sx]) -> Option<[f64; 4]> {
    let nums: Vec<f64> = items
        .iter()
        .map_while(|x| match x {
            Sx::Atom(a) => a.parse::<f64>().ok(),
            _ => None,
        })
        .collect();
    if nums.len() >= 3 {
        Some([
            nums[0],
            nums[1],
            nums[2],
            nums.get(3).copied().unwrap_or(0.0),
        ])
    } else {
        None
    }
}

fn head_atom(items: &[Sx]) -> Option<&str> {
    match items.first() {
        Some(Sx::Atom(a)) => Some(a.as_str()),
        _ => None,
    }
}

fn has_flag(items: &[Sx], flag: &str) -> bool {
    items.iter().any(|x| match x {
        Sx::List(c) => c.len() == 1 && head_atom(c) == Some(flag),
        _ => false,
    })
}

fn marker_of(items: &[Sx]) -> Option<Marker> {
    let head = head_atom(items)?;
    if !MARKERS.contains(&head) {
        return None;
    }
    let mut label = head.to_string();
    let mut points = Vec::new();
    for x in &items[1..] {
        if let Sx::List(c) = x {
            if head_atom(c) == Some("Name") {
                if let Some(Sx::Str(s)) = c.get(1) {
                    label = format!("{head}:{s}");
                }
            } else if let Some(p) = as_point(c) {
                points.push(p);
            }
        }
    }
    Some(Marker {
        label,
        section: None,
        points,
    })
}

fn asc_section(
    items: &[Sx],
    kind: i32,
    parent: Option<usize>,
    start: Option<[f64; 4]>,
    m: &mut Morphology,
) {
    let id = m.sections.len();
    m.sections.push(Section {
        section_type: kind,
        parent,
        points: start.into_iter().collect(),
        perimeters: vec![],
    });
    for x in items {
        match x {
            Sx::List(c) => {
                if let Some(p) = as_point(c) {
                    m.sections[id].points.push(p);
                } else if let Some(mut mk) = marker_of(c) {
                    mk.section = Some(id);
                    m.markers.push(mk);
                } else if matches!(c.first(), Some(Sx::List(_)) | Some(Sx::Spine(_)))
                    || c.iter().any(|y| matches!(y, Sx::Bar))
                {
                    // A fork: branches separated by `|`.
                    let last = m.sections[id].points.last().copied();
                    for branch in c.split(|y| matches!(y, Sx::Bar)) {
                        if branch
                            .iter()
                            .any(|y| matches!(y, Sx::List(_) | Sx::Spine(_)))
                        {
                            asc_section(branch, kind, Some(id), last, m);
                        }
                    }
                }
            }
            Sx::Spine(c) => {
                let p = c.iter().find_map(|y| match y {
                    Sx::List(l) => as_point(l),
                    _ => None,
                });
                if let Some(point) = p.or_else(|| as_point(c)) {
                    m.spines.push(Spine {
                        section: Some(id),
                        point,
                    });
                }
            }
            _ => {}
        }
    }
}

pub fn asc_morphology(tree: &[Sx]) -> Morphology {
    let mut m = Morphology {
        soma_kind: "undefined".into(),
        ..Default::default()
    };
    for x in tree {
        let Sx::List(items) = x else { continue };
        if has_flag(items, "CellBody")
            || matches!(items.first(), Some(Sx::Str(s)) if s == "CellBody")
        {
            for c in items {
                if let Sx::List(l) = c {
                    if let Some(p) = as_point(l) {
                        m.soma.push(p);
                    }
                }
            }
            m.soma_kind = "contour".into();
        } else if let Some(kind) = [("Axon", AXON), ("Dendrite", BASAL), ("Apical", APICAL)]
            .iter()
            .find(|(f, _)| has_flag(items, f))
            .map(|(_, k)| *k)
        {
            asc_section(items, kind, None, None, &mut m);
        } else if let Some(mk) = marker_of(items) {
            m.markers.push(mk);
        }
    }
    m
}

// ------------------------------------------------------------------ H5v1

/// The typed morphology of an H5v1 tree (a file root or a container group).
pub fn h5_morphology(g: &H5Group) -> Result<Morphology> {
    let pts = g
        .dataset("points")
        .context("H5 morphology without points")?;
    let st = g
        .dataset("structure")
        .context("H5 morphology without structure")?;
    let pw = pts.inner();
    let n_pts = pts.rows();
    let p = |i: usize, k: usize| pts.values.f64_at(i * pw + k).unwrap_or(f64::NAN);
    let sw = st.inner();
    let rows = st.rows();
    let s = |i: usize, k: usize| st.values.i64_at(i * sw + k).unwrap_or(-1);
    let perim = g.dataset("perimeters");
    let mut m = Morphology::default();
    // H5v1 section ids include the soma (section 0 when present); typed
    // sections exclude it, so ids shift by the soma count.
    let soma_rows: Vec<usize> = (0..rows).filter(|&i| s(i, 1) as i32 == SOMA).collect();
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    for i in 0..rows {
        let start = s(i, 0).max(0) as usize;
        let end = if i + 1 < rows {
            s(i + 1, 0).max(0) as usize
        } else {
            n_pts
        };
        let points: Vec<[f64; 4]> = (start..end.min(n_pts))
            .map(|j| [p(j, 0), p(j, 1), p(j, 2), p(j, 3)])
            .collect();
        if s(i, 1) as i32 == SOMA {
            m.soma.extend(points);
            continue;
        }
        let parent = s(i, 2);
        let parent = if parent < 0 {
            None
        } else {
            map.get(&(parent as usize)).copied()
        };
        let perimeters = perim
            .map(|d| (start..end).filter_map(|j| d.values.f64_at(j)).collect())
            .unwrap_or_default();
        map.insert(i, m.sections.len());
        m.sections.push(Section {
            section_type: s(i, 1) as i32,
            parent,
            points,
            perimeters,
        });
    }
    m.soma_kind = match m.soma.len() {
        0 => "undefined",
        1 => "single_point",
        3 => "three_point_cylinders",
        _ => "contour",
    }
    .into();
    let _ = soma_rows;
    if let Some(mito) = g.path("organelles/mitochondria") {
        if let (Some(mp), Some(ms)) = (mito.dataset("points"), mito.dataset("structure")) {
            let w = mp.inner();
            let n = mp.rows();
            let sw = ms.inner();
            for i in 0..ms.rows() {
                let start = ms.values.i64_at(i * sw).unwrap_or(0).max(0) as usize;
                let end = if i + 1 < ms.rows() {
                    ms.values.i64_at((i + 1) * sw).unwrap_or(0).max(0) as usize
                } else {
                    n
                };
                let parent = ms.values.i64_at(i * sw + 1).unwrap_or(-1);
                let mut mt = Mitochondrion {
                    parent: (parent >= 0).then_some(parent as usize),
                    ..Default::default()
                };
                for j in start..end.min(n) {
                    mt.neurite_section
                        .push(mp.values.f64_at(j * w).unwrap_or(-1.0) as i64);
                    mt.offset
                        .push(mp.values.f64_at(j * w + 1).unwrap_or(f64::NAN));
                    mt.diameter
                        .push(mp.values.f64_at(j * w + 2).unwrap_or(f64::NAN));
                }
                m.mitochondria.push(mt);
            }
        }
    }
    if let Some(er) = g.path("organelles/endoplasmic_reticulum") {
        if let Some(si) = er.dataset("section_index") {
            for i in 0..si.values.len() {
                let f = |n: &str| er.dataset(n).and_then(|d| d.values.f64_at(i));
                m.endoplasmic_reticulum.push(EndoplasmicReticulum {
                    section_index: si.values.i64_at(i).unwrap_or(-1),
                    volume: f("volume").unwrap_or(f64::NAN),
                    surface_area: f("surface_area").unwrap_or(f64::NAN),
                    filament_count: f("filament_count").unwrap_or(0.0) as i64,
                });
            }
        }
    }
    let mut meta_attrs = g.attrs.clone();
    if let Some(md) = g.group("metadata") {
        meta_attrs.extend(md.attrs.iter().cloned());
    }
    for a in meta_attrs {
        let v = match &a.values {
            Values::Str(s) if s.len() == 1 => serde_json::json!(s[0]),
            other => serde_json::to_value(other).unwrap_or_default(),
        };
        m.metadata.insert(a.name, v);
    }
    Ok(m)
}

// ------------------------------------------------------------------ I/O

impl MorphSource {
    pub fn morphology(&self) -> Result<Morphology> {
        Ok(match self {
            MorphSource::Swc { lines } => swc_morphology(lines),
            MorphSource::Asc { tree } => asc_morphology(tree),
            MorphSource::H5 { root } => h5_morphology(root)?,
        })
    }

    /// Bytes of the file this source was read from.
    pub fn file_bytes(&self) -> Result<Vec<u8>> {
        Ok(match self {
            MorphSource::Swc { lines } => write_swc(lines).into_bytes(),
            MorphSource::Asc { tree } => write_asc(tree).into_bytes(),
            MorphSource::H5 { root } => h5::encode(root)?,
        })
    }
}

/// Read one morphology file (`.swc`, `.asc`, `.h5`).
pub fn read_file(path: &Path) -> Result<MorphSource> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Ok(match ext.as_str() {
        "swc" => MorphSource::Swc {
            lines: parse_swc(&std::fs::read_to_string(path)?)
                .with_context(|| path.display().to_string())?,
        },
        "asc" => MorphSource::Asc {
            tree: parse_asc(&std::fs::read_to_string(path)?)
                .with_context(|| path.display().to_string())?,
        },
        "h5" => {
            let f = h5::open(path)?;
            let root = f.root_group().map_err(|e| anyhow::anyhow!("{e}"))?;
            MorphSource::H5 {
                root: h5::capture_group(&root, "")?,
            }
        }
        other => bail!("unknown morphology format {other:?}"),
    })
}

/// Read one morphology from a merged H5 container.
pub fn read_container(path: &Path, name: &str) -> Result<MorphSource> {
    let f = h5::open(path)?;
    read_container_in(&f, name).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

/// One morphology of an open merged container (`/<name>` groups).
pub fn read_container_in(f: &hdf5_reader::Hdf5File, name: &str) -> Result<MorphSource> {
    let g = f
        .group(&format!("/{name}"))
        .map_err(|e| anyhow::anyhow!("no morphology {name}: {e}"))?;
    Ok(MorphSource::H5 {
        root: h5::capture_group(&g, "")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWC: &str = "# test cell\n1 1 0 0 0 5 -1\n2 3 0 5 0 1 1\n3 3 0 10 0 0.8 2\n4 3 2 14 0 0.5 3\n5 3 -2 14 0 0.5 3\n6 2 0 -5 0 0.4 1\n";

    #[test]
    fn swc_sections_and_round_trip() {
        let lines = parse_swc(SWC).unwrap();
        let m = swc_morphology(&lines);
        assert_eq!(m.soma.len(), 1);
        // trunk (2,3), two children of the fork, axon
        assert_eq!(m.sections.len(), 4);
        assert_eq!(m.sections[0].points.len(), 2);
        assert_eq!(m.sections[1].parent, Some(0));
        assert_eq!(m.sections[1].points[0], m.sections[0].points[1]);
        assert_eq!(m.sections[3].section_type, AXON);
        assert!((m.path_distance(1, 1.0).unwrap() - (5.0 + 20f64.sqrt())).abs() < 1e-9);
        let again = parse_swc(&write_swc(&lines)).unwrap();
        assert_eq!(lines, again);
    }

    #[test]
    fn asc_tree_markers_spines_and_round_trip() {
        let asc = r#"; a comment
("CellBody" (Color Red) (CellBody) (0 0 0 2) (1 0 0 2) (0 1 0 2))
( (Color Yellow) (Dendrite)
  (0 0 0 2) (0 5 0 2)
  (Dot (Color White) (Name "syn") (0 4 0 1))
  <(0 3 1 0.5)>
  ( (0 6 1 1) (0 8 1 1) Normal
  | (0 6 -1 1) (0 9 -1 1) Incomplete
  )
)
"#;
        let tree = parse_asc(asc).unwrap();
        let m = asc_morphology(&tree);
        assert_eq!(m.soma.len(), 3);
        assert_eq!(m.soma_kind, "contour");
        assert_eq!(m.sections.len(), 3);
        assert_eq!(m.sections[1].parent, Some(0));
        assert_eq!(m.sections[1].points[0], [0.0, 5.0, 0.0, 2.0]);
        assert_eq!(m.markers.len(), 1);
        assert_eq!(m.markers[0].label, "Dot:syn");
        assert_eq!(m.spines.len(), 1);
        let again = parse_asc(&write_asc(&tree)).unwrap();
        assert_eq!(tree, again);
        assert_eq!(asc_morphology(&again), m);
    }
}
