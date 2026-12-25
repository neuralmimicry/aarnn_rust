// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Morphometrics under their standard (NeuroM) names, per structural
//! domain (`axon`, `basal_dendrite`, `apical_dendrite`, `neuron_morphology`,
//! `soma`), in the measurement-annotation form morphology catalogues store:
//! each kind carries `raw` or `minimum`/`maximum`/`median`/`mean`/
//! `standard_deviation` items with units.
//!
//! Conventions (NeuroM): a neurite is a root section and its subtree, typed
//! by its root; root sections have branch order 0; path distances run from
//! the neurite start to the end of each section; radial distances are from
//! the soma centre to the end point of each section; bifurcations are
//! sections with exactly two children; a child's first point repeats its
//! parent's last point (MorphIO semantics, as `aarnn_sonata` reads them).

use serde::{Deserialize, Serialize};

use super::morph::{APICAL, AXON, BASAL, Morphology, soma_metrics};

/// One value of a measurement.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MeasurementItem {
    /// `raw`, `minimum`, `maximum`, `median`, `mean`, `standard_deviation`.
    pub name: String,
    pub unit: String,
    pub value: f64,
}

/// One measurement kind of one structural domain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MeasurementKind {
    pub structural_domain: String,
    pub pref_label: String,
    pub measurement_items: Vec<MeasurementItem>,
}

impl MeasurementKind {
    /// The `raw` value, else the `mean`.
    pub fn headline(&self) -> Option<f64> {
        self.item("raw").or_else(|| self.item("mean"))
    }

    pub fn item(&self, name: &str) -> Option<f64> {
        self.measurement_items
            .iter()
            .find(|i| i.name == name)
            .map(|i| i.value)
    }
}

const UM: &str = "μm";
const UM2: &str = "μm²";
const UM3: &str = "μm³";
const RAD: &str = "radian";
const ONE: &str = "dimensionless";

/// Neurite domains in report order.
pub const NEURITE_DOMAINS: [(&str, i32); 3] = [
    ("axon", AXON),
    ("basal_dendrite", BASAL),
    ("apical_dendrite", APICAL),
];

fn dist(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    (libm::pow(a[0] - b[0], 2.0) + libm::pow(a[1] - b[1], 2.0) + libm::pow(a[2] - b[2], 2.0)).sqrt()
}

fn dist3(a: &[f64; 4], c: [f64; 3]) -> f64 {
    (libm::pow(a[0] - c[0], 2.0) + libm::pow(a[1] - c[1], 2.0) + libm::pow(a[2] - c[2], 2.0)).sqrt()
}

fn sub(a: &[f64; 4], b: &[f64; 4]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn angle(u: [f64; 3], v: [f64; 3]) -> Option<f64> {
    let nu = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
    let nv = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if nu <= 0.0 || nv <= 0.0 {
        return None;
    }
    let c = ((u[0] * v[0] + u[1] * v[1] + u[2] * v[2]) / (nu * nv)).clamp(-1.0, 1.0);
    Some(libm::acos(c))
}

/// `[minimum, maximum, median, mean, standard_deviation]` (population SD).
pub fn summary(values: &[f64]) -> Option<[f64; 5]> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    let mean = v.iter().sum::<f64>() / n as f64;
    let sd = (v.iter().map(|x| libm::pow(x - mean, 2.0)).sum::<f64>() / n as f64).sqrt();
    Some([v[0], v[n - 1], median, mean, sd])
}

struct Out(Vec<MeasurementKind>);

impl Out {
    fn raw(&mut self, domain: &str, label: &str, unit: &str, value: f64) {
        self.0.push(MeasurementKind {
            structural_domain: domain.into(),
            pref_label: label.into(),
            measurement_items: vec![MeasurementItem {
                name: "raw".into(),
                unit: unit.into(),
                value,
            }],
        });
    }

    fn stats(&mut self, domain: &str, label: &str, unit: &str, values: &[f64]) {
        let Some(s) = summary(values) else { return };
        let names = ["minimum", "maximum", "median", "mean", "standard_deviation"];
        self.0.push(MeasurementKind {
            structural_domain: domain.into(),
            pref_label: label.into(),
            measurement_items: names
                .iter()
                .zip(s)
                .map(|(n, value)| MeasurementItem {
                    name: (*n).into(),
                    unit: unit.into(),
                    value,
                })
                .collect(),
        });
    }
}

/// Per-section facts shared by the features.
struct Tree<'m> {
    m: &'m Morphology,
    children: Vec<Vec<usize>>,
    /// Root section of each section's neurite.
    root: Vec<usize>,
    order: Vec<usize>,
    length: Vec<f64>,
    area: Vec<f64>,
    volume: Vec<f64>,
    path_end: Vec<f64>,
    subtree_sections: Vec<usize>,
    subtree_length: Vec<f64>,
    strahler: Vec<usize>,
}

fn section_area_volume(points: &[[f64; 4]]) -> (f64, f64) {
    let (mut area, mut vol) = (0.0, 0.0);
    for w in points.windows(2) {
        let l = dist(&w[0], &w[1]);
        let (r1, r2) = (w[0][3] / 2.0, w[1][3] / 2.0);
        area += std::f64::consts::PI * (r1 + r2) * (libm::pow(r1 - r2, 2.0) + l * l).sqrt();
        vol += std::f64::consts::PI * l / 3.0 * (r1 * r1 + r1 * r2 + r2 * r2);
    }
    (area, vol)
}

impl<'m> Tree<'m> {
    fn new(m: &'m Morphology) -> Self {
        let n = m.sections.len();
        let mut children = vec![Vec::new(); n];
        for (i, s) in m.sections.iter().enumerate() {
            if let Some(p) = s.parent
                && p < n
                && p != i
            {
                children[p].push(i);
            }
        }
        // Parent-first order (robust to any section numbering).
        let mut topo = Vec::with_capacity(n);
        let mut stack: Vec<usize> = (0..n)
            .filter(|i| m.sections[*i].parent.is_none_or(|p| p >= n || p == *i))
            .rev()
            .collect();
        let mut seen = vec![false; n];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            topo.push(i);
            for c in children[i].iter().rev() {
                stack.push(*c);
            }
        }
        let mut root: Vec<usize> = (0..n).collect();
        let mut order = vec![0usize; n];
        let mut path_end = vec![0.0; n];
        let length: Vec<f64> = m.sections.iter().map(|s| s.length()).collect();
        let (area, volume): (Vec<f64>, Vec<f64>) = m
            .sections
            .iter()
            .map(|s| section_area_volume(&s.points))
            .unzip();
        for &i in &topo {
            let base = match m.sections[i].parent.filter(|p| *p < n && *p != i) {
                Some(p) => {
                    root[i] = root[p];
                    order[i] = order[p] + 1;
                    path_end[p]
                }
                None => 0.0,
            };
            path_end[i] = base + length[i];
        }
        let mut subtree_sections = vec![1usize; n];
        let mut subtree_length = length.clone();
        let mut strahler = vec![1usize; n];
        for &i in topo.iter().rev() {
            if children[i].is_empty() {
                continue;
            }
            let mut best = 0;
            let mut ties = 0;
            for &c in &children[i] {
                subtree_sections[i] += subtree_sections[c];
                subtree_length[i] += subtree_length[c];
                match strahler[c].cmp(&best) {
                    std::cmp::Ordering::Greater => {
                        best = strahler[c];
                        ties = 1;
                    }
                    std::cmp::Ordering::Equal => ties += 1,
                    std::cmp::Ordering::Less => {}
                }
            }
            strahler[i] = if ties >= 2 { best + 1 } else { best };
        }
        Tree {
            m,
            children,
            root,
            order,
            length,
            area,
            volume,
            path_end,
            subtree_sections,
            subtree_length,
            strahler,
        }
    }

    fn roots(&self) -> Vec<usize> {
        (0..self.m.sections.len())
            .filter(|i| self.root[*i] == *i)
            .collect()
    }

    fn neurite_type(&self, i: usize) -> i32 {
        self.m.sections[self.root[i]].section_type
    }

    /// Point of a child section just after the branch point.
    fn after_branch(&self, c: usize) -> Option<&[f64; 4]> {
        let p = &self.m.sections[c].points;
        p.get(1).or_else(|| p.first())
    }
}

/// All measurement kinds of `m`.
pub fn measurements(m: &Morphology) -> Vec<MeasurementKind> {
    let t = Tree::new(m);
    let soma = soma_metrics(m);
    let c = soma.centre;
    let mut out = Out(Vec::new());
    let n = m.sections.len();
    let radial_end = |i: usize| {
        m.sections[i]
            .points
            .last()
            .map(|p| dist3(p, c))
            .unwrap_or(0.0)
    };
    let neurite_total_length: Vec<f64> = (0..n).map(|i| t.subtree_length[t.root[i]]).collect();
    for (domain, kind) in NEURITE_DOMAINS {
        let secs: Vec<usize> = (0..n).filter(|i| t.neurite_type(*i) == kind).collect();
        if secs.is_empty() {
            continue;
        }
        let leaves: Vec<usize> = secs
            .iter()
            .copied()
            .filter(|i| t.children[*i].is_empty())
            .collect();
        let bifs: Vec<usize> = secs
            .iter()
            .copied()
            .filter(|i| t.children[*i].len() == 2)
            .collect();
        let max_radial = secs
            .iter()
            .flat_map(|i| m.sections[*i].points.iter())
            .map(|p| dist3(p, c))
            .fold(0.0, f64::max);
        out.raw(domain, "neurite_max_radial_distance", UM, max_radial);
        out.raw(domain, "number_of_sections", ONE, secs.len() as f64);
        out.raw(domain, "number_of_bifurcations", ONE, bifs.len() as f64);
        out.raw(domain, "number_of_leaves", ONE, leaves.len() as f64);
        let sum = |v: &[f64], s: &[usize]| s.iter().map(|i| v[*i]).sum::<f64>();
        out.raw(domain, "total_length", UM, sum(&t.length, &secs));
        out.raw(domain, "total_area", UM2, sum(&t.area, &secs));
        out.raw(domain, "total_volume", UM3, sum(&t.volume, &secs));
        let pick =
            |v: &dyn Fn(usize) -> f64, s: &[usize]| s.iter().map(|i| v(*i)).collect::<Vec<f64>>();
        let len = |i: usize| t.length[i];
        let ord = |i: usize| t.order[i] as f64;
        let path = |i: usize| t.path_end[i];
        out.stats(domain, "section_lengths", UM, &pick(&len, &secs));
        out.stats(domain, "section_term_lengths", UM, &pick(&len, &leaves));
        out.stats(domain, "section_bif_lengths", UM, &pick(&len, &bifs));
        out.stats(domain, "section_branch_orders", ONE, &pick(&ord, &secs));
        out.stats(domain, "section_bif_branch_orders", ONE, &pick(&ord, &bifs));
        out.stats(
            domain,
            "section_term_branch_orders",
            ONE,
            &pick(&ord, &leaves),
        );
        out.stats(domain, "section_path_distances", UM, &pick(&path, &secs));
        let taper = |i: usize| {
            let p = &m.sections[i].points;
            match (p.first(), p.last()) {
                (Some(a), Some(b)) if dist(a, b) > 0.0 => (a[3] - b[3]) / dist(a, b),
                _ => f64::NAN,
            }
        };
        out.stats(domain, "section_taper_rates", ONE, &pick(&taper, &secs));
        let mut local = Vec::new();
        let mut remote = Vec::new();
        let mut asym = Vec::new();
        let mut asym_len = Vec::new();
        let mut sibling = Vec::new();
        let mut power = Vec::new();
        for &b in &bifs {
            let (c0, c1) = (t.children[b][0], t.children[b][1]);
            let Some(bp) = m.sections[b].points.last() else {
                continue;
            };
            if let (Some(a0), Some(a1)) = (t.after_branch(c0), t.after_branch(c1))
                && let Some(x) = angle(sub(a0, bp), sub(a1, bp))
            {
                local.push(x);
            }
            if let (Some(e0), Some(e1)) =
                (m.sections[c0].points.last(), m.sections[c1].points.last())
                && let Some(x) = angle(sub(e0, bp), sub(e1, bp))
            {
                remote.push(x);
            }
            let (n0, n1) = (t.subtree_sections[c0] as f64, t.subtree_sections[c1] as f64);
            asym.push(if n0 == n1 {
                0.0
            } else {
                (n0 - n1).abs() / (n0 + n1)
            });
            let total = neurite_total_length[b];
            if total > 0.0 {
                asym_len.push((t.subtree_length[c0] - t.subtree_length[c1]).abs() / total);
            }
            if let (Some(a0), Some(a1)) = (t.after_branch(c0), t.after_branch(c1)) {
                let (r0, r1) = (a0[3] / 2.0, a1[3] / 2.0);
                let (lo, hi) = if r0 < r1 { (r0, r1) } else { (r1, r0) };
                if hi > 0.0 {
                    sibling.push(lo / hi);
                }
                let rp = bp[3] / 2.0;
                if rp > 0.0 {
                    power.push(libm::pow(r0 / rp, 1.5) + libm::pow(r1 / rp, 1.5));
                }
            }
        }
        out.stats(domain, "local_bifurcation_angles", RAD, &local);
        out.stats(domain, "remote_bifurcation_angles", RAD, &remote);
        out.stats(domain, "partition_asymmetry", ONE, &asym);
        out.stats(domain, "partition_asymmetry_length", ONE, &asym_len);
        out.stats(domain, "sibling_ratios", ONE, &sibling);
        out.stats(domain, "diameter_power_relations", ONE, &power);
        out.stats(
            domain,
            "section_radial_distances",
            UM,
            &pick(&radial_end, &secs),
        );
        out.stats(
            domain,
            "section_term_radial_distances",
            UM,
            &pick(&radial_end, &leaves),
        );
        out.stats(
            domain,
            "section_bif_radial_distances",
            UM,
            &pick(&radial_end, &bifs),
        );
        out.stats(domain, "terminal_path_lengths", UM, &pick(&path, &leaves));
        out.stats(
            domain,
            "section_volumes",
            UM3,
            &pick(&|i| t.volume[i], &secs),
        );
        out.stats(domain, "section_areas", UM2, &pick(&|i| t.area[i], &secs));
        let tort = |i: usize| {
            let p = &m.sections[i].points;
            match (p.first(), p.last()) {
                (Some(a), Some(b)) if dist(a, b) > 0.0 => t.length[i] / dist(a, b),
                _ => f64::NAN,
            }
        };
        out.stats(domain, "section_tortuosity", ONE, &pick(&tort, &secs));
        out.stats(
            domain,
            "section_strahler_orders",
            ONE,
            &pick(&|i| t.strahler[i] as f64, &secs),
        );
    }
    // Whole morphology.
    let roots = t.roots();
    let all_points = || m.sections.iter().flat_map(|s| s.points.iter());
    let max_radial = all_points().map(|p| dist3(p, c)).fold(0.0, f64::max);
    let dom = "neuron_morphology";
    out.raw(dom, "morphology_max_radial_distance", UM, max_radial);
    let per = |f: &dyn Fn(usize) -> f64| roots.iter().map(|r| f(*r)).collect::<Vec<f64>>();
    out.stats(
        dom,
        "number_of_sections_per_neurite",
        ONE,
        &per(&|r| t.subtree_sections[r] as f64),
    );
    out.stats(
        dom,
        "total_length_per_neurite",
        UM,
        &per(&|r| t.subtree_length[r]),
    );
    let area_of = |r: usize| {
        (0..n)
            .filter(|i| t.root[*i] == r)
            .map(|i| t.area[i])
            .sum::<f64>()
    };
    out.stats(dom, "total_area_per_neurite", UM2, &per(&area_of));
    let extent = |k: usize| {
        let (lo, hi) = all_points().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p[k]), hi.max(p[k]))
        });
        if hi >= lo { hi - lo } else { 0.0 }
    };
    out.raw(dom, "total_height", UM, extent(1));
    out.raw(dom, "total_width", UM, extent(0));
    out.raw(dom, "total_depth", UM, extent(2));
    out.raw(dom, "number_of_neurites", ONE, roots.len() as f64);
    // Share of neurite length (segment midpoints) above the soma (+y).
    let (mut above, mut total) = (0.0, 0.0);
    for s in &m.sections {
        for w in s.points.windows(2) {
            let l = dist(&w[0], &w[1]);
            total += l;
            if (w[0][1] + w[1][1]) / 2.0 > c[1] {
                above += l;
            }
        }
    }
    if total > 0.0 {
        out.raw(dom, "length_fraction_above_soma", ONE, above / total);
    }
    if soma.present {
        out.raw("soma", "soma_surface_area", UM2, soma.surface_um2);
        out.raw("soma", "soma_radius", UM, soma.radius_um);
    }
    out.0
}
