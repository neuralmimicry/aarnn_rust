// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Neuron topology (where the soma sits relative to the signal path),
//! inferred from a reconstructed morphology.
//!
//! * multipolar: several neurites leave the soma; the axon (initial
//!   segment) starts at the soma, which is on the signal path (vertebrate
//!   pyramidal, stellate, interneurons, motor neurons);
//! * unipolar (monopolar): one primary neurite (insect cell body fibre)
//!   leaves the soma; dendrites and axon branch off it and the spike
//!   initiation zone (SIZ) lies on the neurite near the arbor, so the soma
//!   is a passive side branch (most insect and nematode neurons);
//! * pseudo-unipolar: one stem splits at a T-junction into a peripheral and
//!   a central axonal branch (vertebrate DRG and cranial sensory ganglia);
//! * bipolar: one dendrite and one axon leave opposite poles (retinal
//!   bipolar cells, olfactory receptor neurons, spiral ganglion);
//! * anaxonal: no axon; release from dendrites (amacrine cells, many insect
//!   local interneurons).
//!
//! The class is inferred from the section tree (stems at the soma, the
//! section types of each subtree, where axon and dendrites diverge); the
//! e-model and the species are evidence, not the answer. Every inference
//! carries its evidence and a confidence.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::morph::{APICAL, AXON, BASAL, Morphology};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeuronTopology {
    Multipolar,
    Unipolar,
    PseudoUnipolar,
    Bipolar,
    Anaxonal,
    Unknown,
}

impl NeuronTopology {
    pub fn name(self) -> &'static str {
        match self {
            Self::Multipolar => "multipolar",
            Self::Unipolar => "unipolar",
            Self::PseudoUnipolar => "pseudo_unipolar",
            Self::Bipolar => "bipolar",
            Self::Anaxonal => "anaxonal",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a spike from the dendrites passes through the soma.
    pub fn soma_on_path(self) -> Option<bool> {
        match self {
            Self::Multipolar | Self::Bipolar => Some(true),
            Self::Unipolar | Self::PseudoUnipolar => Some(false),
            Self::Anaxonal | Self::Unknown => None,
        }
    }
}

/// Where spikes start, as data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InitiationSite {
    /// Section index (into `Morphology::sections`) and position along it.
    pub section: Option<usize>,
    pub position: f64,
    /// Path distance from the soma (µm).
    pub path_distance_um: f64,
    /// Path distance from the soma to where the neurites diverge (the
    /// primary-neurite junction; 0 for a multipolar cell).
    pub junction_distance_um: f64,
    pub point: Option<[f64; 3]>,
    pub basis: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopologyInference {
    pub class: NeuronTopology,
    /// 0-1.
    pub confidence: f64,
    pub soma_on_path: Option<bool>,
    /// Neurites leaving the soma, by section type name.
    pub stems: usize,
    /// Stems that are soma-surface stubs of an untyped skeleton (short and
    /// never leaving the soma's neighbourhood), not neurites.
    #[serde(default)]
    pub stubs: usize,
    pub stems_by_type: BTreeMap<String, usize>,
    /// Whether the section types tell axon from dendrite.
    pub typed: bool,
    pub initiation_site: Option<InitiationSite>,
    pub evidence: Vec<String>,
}

/// The inference for one stored morphology.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopologyRecord {
    pub morphology: String,
    /// Which stored file the tree came from.
    pub source: String,
    pub inference: TopologyInference,
}

/// Counts per class (for reports).
pub fn class_counts(records: &[TopologyRecord]) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for r in records {
        *m.entry(r.inference.class.name().to_string()).or_default() += 1;
    }
    m
}

/// Context that is evidence for (not the source of) the class.
#[derive(Clone, Debug, Default)]
pub struct TopologyHints {
    /// e-model template name (`model_template`), e.g. `hoc:fly_ais_stub_d4`.
    pub model_template: Option<String>,
    /// How the soma was placed (`soma_kind`), e.g. a virtual soma.
    pub soma_kind: Option<String>,
    /// `morph_class` (`PYR`, `INT`, ...).
    pub morph_class: Option<String>,
    /// Cell type name (mtype, cell_type), for classes the tree cannot
    /// show (an amacrine cell is anaxonal by definition).
    pub cell_type: Option<String>,
    /// Species of the circuit, used only to break ties.
    pub species: Option<String>,
}

fn type_name(t: i32) -> String {
    match t {
        1 => "soma".into(),
        2 => "axon".into(),
        3 => "basal_dendrite".into(),
        4 => "apical_dendrite".into(),
        x => format!("type{x}"),
    }
}

struct Tree<'a> {
    m: &'a Morphology,
    children: Vec<Vec<usize>>,
}

impl<'a> Tree<'a> {
    fn new(m: &'a Morphology) -> Self {
        let mut children = vec![Vec::new(); m.sections.len()];
        for (i, s) in m.sections.iter().enumerate() {
            if let Some(p) = s.parent {
                if p < children.len() {
                    children[p].push(i);
                }
            }
        }
        Self { m, children }
    }

    fn stems(&self) -> Vec<usize> {
        (0..self.m.sections.len())
            .filter(|&i| self.m.sections[i].parent.is_none())
            .collect()
    }

    /// Section types present in the subtree of `i` and its length.
    fn subtree(&self, i: usize) -> (BTreeMap<i32, f64>, f64) {
        let mut types = BTreeMap::new();
        let mut total = 0.0;
        let mut stack = vec![i];
        while let Some(k) = stack.pop() {
            let s = &self.m.sections[k];
            let l = s.length();
            *types.entry(s.section_type).or_insert(0.0) += l;
            total += l;
            stack.extend(self.children[k].iter().copied());
        }
        (types, total)
    }

    /// Furthest distance of the subtree of `i` from `c`.
    fn reach(&self, i: usize, c: [f64; 3]) -> f64 {
        let mut best = 0.0f64;
        let mut stack = vec![i];
        while let Some(k) = stack.pop() {
            for p in &self.m.sections[k].points {
                let d = (crate::sq(p[0] - c[0]) + crate::sq(p[1] - c[1]) + crate::sq(p[2] - c[2]))
                    .sqrt();
                best = best.max(d);
            }
            stack.extend(self.children[k].iter().copied());
        }
        best
    }

    fn last_point(&self, i: usize) -> Option<[f64; 3]> {
        self.m.sections[i].points.last().map(|p| [p[0], p[1], p[2]])
    }

    fn path_to_end(&self, i: usize) -> f64 {
        self.m
            .path_distance(i, 1.0)
            .unwrap_or_else(|| self.m.sections[i].length())
    }

    fn path_to_start(&self, i: usize) -> f64 {
        self.m.path_distance(i, 0.0).unwrap_or(0.0)
    }
}

fn soma_centre(m: &Morphology) -> Option<[f64; 3]> {
    if m.soma.is_empty() {
        return None;
    }
    let n = m.soma.len() as f64;
    Some([0, 1, 2].map(|k| m.soma.iter().map(|p| p[k]).sum::<f64>() / n))
}

fn soma_radius(m: &Morphology, c: [f64; 3]) -> f64 {
    if m.soma.is_empty() {
        return 0.0;
    }
    let k = m.soma.len() as f64;
    let mean_r = m.soma.iter().map(|p| p[3] / 2.0).sum::<f64>() / k;
    let spread = m
        .soma
        .iter()
        .map(|p| (crate::sq(p[0] - c[0]) + crate::sq(p[1] - c[1]) + crate::sq(p[2] - c[2])).sqrt())
        .fold(0.0f64, f64::max);
    mean_r.max(spread)
}

/// A stem shorter than this (um of cable) that also stays within this
/// distance of the soma surface is a stub, not a neurite.
pub const STUB_MAX_LENGTH_UM: f64 = 10.0;
pub const STUB_MAX_REACH_UM: f64 = 10.0;

fn dir(a: [f64; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    (n > 1e-9).then(|| [d[0] / n, d[1] / n, d[2] / n])
}

/// Infer the topology of a reconstructed neuron.
pub fn infer(m: &Morphology, hints: &TopologyHints) -> TopologyInference {
    let t = Tree::new(m);
    let stems = t.stems();
    let mut evidence = Vec::new();
    let mut stems_by_type: BTreeMap<String, usize> = BTreeMap::new();
    for &s in &stems {
        *stems_by_type
            .entry(type_name(m.sections[s].section_type))
            .or_default() += 1;
    }
    let all = m.length_by_type();
    let has_axon = all.get(&AXON).copied().unwrap_or(0.0) > 0.0;
    let has_dend =
        all.get(&BASAL).copied().unwrap_or(0.0) + all.get(&APICAL).copied().unwrap_or(0.0) > 0.0;
    // An explicitly labelled axon makes the tree readable; without one
    // axon and dendrite cannot be told apart.
    let typed = has_axon;
    let _ = has_dend;
    evidence.push(format!(
        "{} stem(s) at the soma ({:?}); neurite length by type {:?} um",
        stems.len(),
        stems_by_type,
        all.iter()
            .map(|(k, v)| (type_name(*k), (v * 10.0).round() / 10.0))
            .collect::<BTreeMap<_, _>>()
    ));
    if let Some(k) = &hints.soma_kind {
        evidence.push(format!("soma placement: {k}"));
    }
    if let Some(tpl) = &hints.model_template {
        let l = tpl.to_ascii_lowercase();
        if l.contains("ais_stub") || l.contains("replace_axon") {
            evidence.push(format!(
                "e-model {tpl} adds an axon initial segment stub at the soma (NEURON replace_axon): a simulator convention, not the cell's anatomy"
            ));
        } else {
            evidence.push(format!("e-model {tpl}"));
        }
    }
    // A soma placed by the reconstruction pipeline (a virtual soma or the
    // root of a fragment) rather than traced from the cell body.
    let virtual_soma = hints.soma_kind.as_deref().is_some_and(|k| {
        let k = k.to_ascii_lowercase();
        k.contains("virtual") || k.contains("fragment") || k.contains("root")
    });
    let centre = soma_centre(m);

    let mut class;
    let mut confidence: f64;
    let mut stub_count = 0usize;
    let mut site: Option<InitiationSite> = None;
    if stems.is_empty() {
        class = NeuronTopology::Unknown;
        confidence = 0.0;
        evidence.push("no neurites".into());
    } else if typed {
        let axon_stems: Vec<usize> = stems
            .iter()
            .copied()
            .filter(|&s| m.sections[s].section_type == AXON)
            .collect();
        let dend_stems = stems.len() - axon_stems.len();
        if stems.len() == 1 {
            // One stem: where do axon and dendrites diverge?
            let stem = stems[0];
            let (types, _) = t.subtree(stem);
            let mixed = types.contains_key(&AXON)
                && (types.contains_key(&BASAL) || types.contains_key(&APICAL));
            if mixed {
                class = NeuronTopology::Unipolar;
                confidence = 0.9;
                // Follow the axon-bearing branch from the soma: the
                // junction is the last point where dendrites branch off
                // before the axon, the SIZ the start of the axon.
                let mut k = stem;
                let mut junction = 0.0;
                let mut guard = 0;
                loop {
                    guard += 1;
                    if m.sections[k].section_type == AXON || guard > 100_000 {
                        let start = t.path_to_start(k);
                        site = Some(InitiationSite {
                            section: Some(k),
                            position: 0.0,
                            path_distance_um: start,
                            junction_distance_um: if junction > 0.0 { junction } else { start },
                            point: m.sections[k].points.first().map(|p| [p[0], p[1], p[2]]),
                            basis: "start of the axon on the primary neurite".into(),
                        });
                        break;
                    }
                    let ch = &t.children[k];
                    let axonal: Vec<usize> = ch
                        .iter()
                        .copied()
                        .filter(|&c| t.subtree(c).0.contains_key(&AXON))
                        .collect();
                    if ch.len() > axonal.len() {
                        junction = t.path_to_end(k);
                    }
                    match axonal.first() {
                        Some(&a) => k = a,
                        None => break,
                    }
                }
                evidence.push(
                    "one stem carrying both axon and dendrites: soma off the signal path".into(),
                );
            } else if types.contains_key(&AXON) {
                // One axonal stem: pseudo-unipolar if it splits into two
                // long axonal branches, else an axon-only reconstruction.
                let ch = &t.children[stem];
                let long: Vec<f64> = ch.iter().map(|&c| t.subtree(c).1).collect();
                if ch.len() >= 2 && long.iter().filter(|&&l| l > 50.0).count() >= 2 {
                    class = NeuronTopology::PseudoUnipolar;
                    confidence = 0.8;
                    let j = t.path_to_end(stem);
                    site = Some(InitiationSite {
                        section: Some(stem),
                        position: 1.0,
                        path_distance_um: j,
                        junction_distance_um: j,
                        point: t.last_point(stem),
                        basis: "T-junction of the stem axon (peripheral branch initiates)".into(),
                    });
                    evidence.push("one axonal stem splitting into two long axonal branches".into());
                } else {
                    class = NeuronTopology::Unknown;
                    confidence = 0.2;
                    evidence.push("axon-only reconstruction".into());
                }
            } else {
                class = NeuronTopology::Anaxonal;
                confidence = 0.6;
                evidence.push("one dendritic stem and no axon".into());
            }
        } else if axon_stems.is_empty() {
            // Several dendritic stems; the axon leaves a dendrite
            // (axon-carrying dendrite): still multipolar, SIZ at the axon.
            class = NeuronTopology::Multipolar;
            confidence = 0.7;
            let first_axon = (0..m.sections.len()).find(|&i| {
                m.sections[i].section_type == AXON
                    && m.sections[i]
                        .parent
                        .is_some_and(|p| m.sections[p].section_type != AXON)
            });
            if let Some(a) = first_axon {
                let d = t.path_to_start(a);
                site = Some(InitiationSite {
                    section: Some(a),
                    position: 0.0,
                    path_distance_um: d,
                    junction_distance_um: d,
                    point: m.sections[a].points.first().map(|p| [p[0], p[1], p[2]]),
                    basis: "axon origin on a dendrite (axon-carrying dendrite)".into(),
                });
            }
            evidence.push("axon arises from a dendrite".into());
        } else if stems.len() == 2 && dend_stems == 1 && axon_stems.len() == 1 {
            // Bipolar if the two stems leave opposite poles.
            let opposite = match (
                centre,
                t.last_point(axon_stems[0]),
                stems
                    .iter()
                    .find(|&&s| s != axon_stems[0])
                    .and_then(|&s| t.last_point(s)),
            ) {
                (Some(c), Some(a), Some(d)) => match (dir(c, a), dir(c, d)) {
                    (Some(u), Some(v)) => u[0] * v[0] + u[1] * v[1] + u[2] * v[2] < -0.5,
                    _ => false,
                },
                _ => false,
            };
            class = if opposite {
                NeuronTopology::Bipolar
            } else {
                NeuronTopology::Multipolar
            };
            confidence = if opposite { 0.8 } else { 0.5 };
            evidence.push(if opposite {
                "one axon and one dendrite at opposite poles".into()
            } else {
                "one axon and one dendrite stem, not opposite".into()
            });
        } else {
            class = NeuronTopology::Multipolar;
            confidence = 0.9;
            evidence.push(format!(
                "{} dendritic stem(s) and an axon at the soma",
                dend_stems
            ));
        }
        if site.is_none() && matches!(class, NeuronTopology::Multipolar | NeuronTopology::Bipolar) {
            if let Some(&a) = axon_stems.first() {
                site = Some(InitiationSite {
                    section: Some(a),
                    position: 0.0,
                    path_distance_um: 0.0,
                    junction_distance_um: 0.0,
                    point: m.sections[a].points.first().map(|p| [p[0], p[1], p[2]]),
                    basis: "axon initial segment at the soma".into(),
                });
            }
        }
    } else {
        // Untyped neurites (every neurite one type, e.g. connectome
        // skeletons stored as basal dendrite): stems and geometry only.
        evidence
            .push("section types do not tell axon from dendrite; classified from the stems".into());
        // Skeletons carry short side branches on the soma surface (soma
        // traced as cable, merged fragments): a stem with little cable that
        // never leaves the soma's neighbourhood is a stub, not a neurite.
        let (neurites, stubs): (Vec<usize>, Vec<usize>) = match centre {
            Some(c) => {
                let r = soma_radius(m, c);
                stems.iter().copied().partition(|&st| {
                    t.subtree(st).1 >= STUB_MAX_LENGTH_UM || t.reach(st, c) >= r + STUB_MAX_REACH_UM
                })
            }
            None => (stems.clone(), Vec::new()),
        };
        let neurites = if neurites.is_empty() {
            stems.clone()
        } else {
            neurites
        };
        stub_count = stubs.len();
        if !stubs.is_empty() {
            let cable: f64 = stubs.iter().map(|&st| t.subtree(st).1).sum();
            evidence.push(format!(
                "{} stub(s) at the soma ({:.1} um of cable, each under {STUB_MAX_LENGTH_UM} um and within {STUB_MAX_REACH_UM} um of the soma surface): not counted as neurites",
                stubs.len(),
                cable
            ));
        }
        match neurites.len() {
            1 => {
                class = NeuronTopology::Unipolar;
                confidence = 0.75;
                // The SIZ sits where the primary neurite reaches the arbor:
                // the first branch point with two substantial subtrees.
                let mut k = neurites[0];
                let mut guard = 0;
                loop {
                    guard += 1;
                    let ch = &t.children[k];
                    let big: Vec<usize> = ch
                        .iter()
                        .copied()
                        .filter(|&c| t.subtree(c).1 > 10.0)
                        .collect();
                    if ch.is_empty() || big.len() >= 2 || guard > 10_000 {
                        break;
                    }
                    k = big.first().copied().unwrap_or(ch[0]);
                }
                let j = t.path_to_end(k);
                site = Some(InitiationSite {
                    section: Some(k),
                    position: 1.0,
                    path_distance_um: j,
                    junction_distance_um: j,
                    point: t.last_point(k),
                    basis: "first branch point of the primary neurite with two arbors over 10 um (untyped skeleton)".into(),
                });
                evidence.push(
                    "a single primary neurite leaves the soma: soma off the signal path".into(),
                );
            }
            2 => {
                let opposite = match (centre, t.last_point(neurites[0]), t.last_point(neurites[1]))
                {
                    (Some(c), Some(a), Some(b)) => match (dir(c, a), dir(c, b)) {
                        (Some(u), Some(v)) => u[0] * v[0] + u[1] * v[1] + u[2] * v[2] < -0.5,
                        _ => false,
                    },
                    _ => false,
                };
                class = if opposite {
                    NeuronTopology::Bipolar
                } else {
                    NeuronTopology::Multipolar
                };
                confidence = 0.45;
                evidence.push(format!(
                    "two stems{}",
                    if opposite { " at opposite poles" } else { "" }
                ));
            }
            _ => {
                class = NeuronTopology::Multipolar;
                confidence = 0.7;
                evidence.push(format!("{} neurites at the soma", neurites.len()));
            }
        }
    }
    if virtual_soma {
        confidence *= 0.5;
        evidence.push("soma position reconstructed, not measured: confidence halved".into());
    }
    // Species as a tie-breaker only.
    if confidence < 0.5 {
        if let Some(sp) = &hints.species {
            let s = sp.to_ascii_lowercase();
            let insect = s.contains("drosophila") || s.contains("insect") || s.contains("elegans");
            if insect && class != NeuronTopology::Unipolar && stems.len() - stub_count <= 2 {
                evidence.push(format!(
                    "low confidence; {sp} cells are mostly unipolar (tie-break)"
                ));
                class = NeuronTopology::Unipolar;
                confidence = 0.4;
                if site.is_none() {
                    // Two neurites meet at the root: the junction of the
                    // cell body fibre and the arbor is the root itself.
                    site = Some(InitiationSite {
                        section: None,
                        position: 0.0,
                        path_distance_um: 0.0,
                        junction_distance_um: 0.0,
                        point: centre,
                        basis: "tie-break: two neurites meet at the root, taken as the junction"
                            .into(),
                    });
                }
            }
        }
    }
    if !has_axon
        && hints
            .cell_type
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().contains("amacrine"))
    {
        evidence.push("no axon and an amacrine cell type".into());
        class = NeuronTopology::Anaxonal;
        confidence = confidence.max(0.7);
        site = None;
    }
    let soma_on_path = class.soma_on_path();
    let _ = &hints.morph_class;
    TopologyInference {
        class,
        confidence,
        soma_on_path,
        stems: stems.len(),
        stubs: stub_count,
        stems_by_type,
        typed,
        initiation_site: site,
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::morph::Section;

    fn sec(t: i32, parent: Option<usize>, a: [f64; 3], b: [f64; 3]) -> Section {
        Section {
            section_type: t,
            parent,
            points: vec![[a[0], a[1], a[2], 1.0], [b[0], b[1], b[2], 1.0]],
            perimeters: vec![],
        }
    }

    fn cell(sections: Vec<Section>) -> Morphology {
        Morphology {
            soma: vec![[0.0, 0.0, 0.0, 5.0]],
            soma_kind: "single_point".into(),
            sections,
            ..Default::default()
        }
    }

    #[test]
    fn multipolar_pyramid() {
        let m = cell(vec![
            sec(AXON, None, [0.0, -5.0, 0.0], [0.0, -100.0, 0.0]),
            sec(BASAL, None, [5.0, 0.0, 0.0], [80.0, 0.0, 0.0]),
            sec(BASAL, None, [-5.0, 0.0, 0.0], [-80.0, 0.0, 0.0]),
            sec(APICAL, None, [0.0, 5.0, 0.0], [0.0, 300.0, 0.0]),
        ]);
        let r = infer(&m, &TopologyHints::default());
        assert_eq!(r.class, NeuronTopology::Multipolar);
        assert_eq!(r.soma_on_path, Some(true));
        assert_eq!(r.initiation_site.unwrap().path_distance_um, 0.0);
    }

    #[test]
    fn insect_unipolar_typed_and_untyped() {
        // Cell body fibre (dendrite-typed) to a junction, then dendrite and axon.
        let typed = cell(vec![
            sec(BASAL, None, [0.0, 0.0, 0.0], [0.0, 40.0, 0.0]),
            sec(BASAL, Some(0), [0.0, 40.0, 0.0], [30.0, 60.0, 0.0]),
            sec(AXON, Some(0), [0.0, 40.0, 0.0], [-30.0, 200.0, 0.0]),
        ]);
        let r = infer(&typed, &TopologyHints::default());
        assert_eq!(r.class, NeuronTopology::Unipolar);
        assert_eq!(r.soma_on_path, Some(false));
        let s = r.initiation_site.unwrap();
        assert!((s.path_distance_um - 40.0).abs() < 1e-6, "{s:?}");
        // The same cell as an untyped skeleton (all basal).
        let untyped = cell(vec![
            sec(BASAL, None, [0.0, 0.0, 0.0], [0.0, 40.0, 0.0]),
            sec(BASAL, Some(0), [0.0, 40.0, 0.0], [30.0, 60.0, 0.0]),
            sec(BASAL, Some(0), [0.0, 40.0, 0.0], [-30.0, 200.0, 0.0]),
        ]);
        let r = infer(
            &untyped,
            &TopologyHints {
                model_template: Some("hoc:fly_ais_stub_d4".into()),
                ..Default::default()
            },
        );
        assert_eq!(r.class, NeuronTopology::Unipolar);
        assert!(!r.typed);
        assert!((r.initiation_site.unwrap().junction_distance_um - 40.0).abs() < 1e-6);
        assert!(
            r.evidence
                .iter()
                .any(|e| e.contains("simulator convention"))
        );
    }

    #[test]
    fn bipolar_pseudo_unipolar_anaxonal() {
        let bip = cell(vec![
            sec(AXON, None, [0.0, -5.0, 0.0], [0.0, -100.0, 0.0]),
            sec(BASAL, None, [0.0, 5.0, 0.0], [0.0, 100.0, 0.0]),
        ]);
        assert_eq!(
            infer(&bip, &TopologyHints::default()).class,
            NeuronTopology::Bipolar
        );
        let drg = cell(vec![
            sec(AXON, None, [0.0, 0.0, 0.0], [0.0, 20.0, 0.0]),
            sec(AXON, Some(0), [0.0, 20.0, 0.0], [500.0, 20.0, 0.0]),
            sec(AXON, Some(0), [0.0, 20.0, 0.0], [-500.0, 20.0, 0.0]),
        ]);
        let r = infer(&drg, &TopologyHints::default());
        assert_eq!(r.class, NeuronTopology::PseudoUnipolar);
        assert_eq!(r.soma_on_path, Some(false));
        let ama = cell(vec![
            sec(BASAL, None, [0.0, 0.0, 0.0], [0.0, 20.0, 0.0]),
            sec(BASAL, None, [0.0, 0.0, 0.0], [20.0, 0.0, 0.0]),
            sec(BASAL, None, [0.0, 0.0, 0.0], [-20.0, 0.0, 0.0]),
            sec(AXON, Some(0), [0.0, 20.0, 0.0], [0.0, 25.0, 0.0]),
        ]);
        // An axon on a dendrite: multipolar with the SIZ on that dendrite.
        let r = infer(&ama, &TopologyHints::default());
        assert_eq!(r.class, NeuronTopology::Multipolar);
        assert!(r.initiation_site.unwrap().path_distance_um > 19.0);
        let mut no_axon = ama.clone();
        no_axon.sections.pop();
        let r = infer(
            &no_axon,
            &TopologyHints {
                cell_type: Some("starburst amacrine".into()),
                ..Default::default()
            },
        );
        assert_eq!(r.class, NeuronTopology::Anaxonal);
        assert!(r.initiation_site.is_none());
    }
}
