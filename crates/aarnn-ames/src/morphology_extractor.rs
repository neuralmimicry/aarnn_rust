// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Morphology extractor (AMES module `morphology-extractor`).
//!
//! Produces the dendritic compartment layout of a biological reference. Phase
//! 1 ships one real source, [`ProceduralLayout`], which builds a declared
//! layout (branch counts, compartments per branch) scaled by the AARNN
//! network's own trunk scales. It is labelled `procedural` everywhere, in the
//! same way the connectome explorer labels designed-circuit positions: it is
//! a modelling assumption, not measured anatomy.
//!
//! Measured morphology (SWC reconstructions, the engine's `morpho` arbor
//! snapshots) is scaffolded behind [`MorphologySource`] and returns
//! [`AmesError::NotYetSupported`] until implemented.

use serde::{Deserialize, Serialize};

use crate::error::{AmesError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum DendriteClass {
    Basal,
    Apical,
}

/// One unbranched dendritic branch, soma-side first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchLayout {
    pub class: DendriteClass,
    /// Number of compartments from the soma outwards.
    pub compartments: u32,
    /// Electrotonic length of each compartment in AARNN path units.
    pub compartment_length_units: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MorphologyLayout {
    pub branches: Vec<BranchLayout>,
    /// `procedural`, `measured` or `inferred`.
    pub kind: String,
    pub source: String,
}

impl MorphologyLayout {
    pub fn compartment_count(&self) -> usize {
        self.branches.iter().map(|b| b.compartments as usize).sum()
    }
}

/// A source of dendritic morphology for a biological reference.
pub trait MorphologySource {
    fn name(&self) -> &'static str;
    fn layout(&self) -> Result<MorphologyLayout>;
}

/// Declared layout scaled by the network's basal/apical trunk scales.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProceduralLayout {
    pub basal_branches: u32,
    pub apical_branches: u32,
    pub compartments_per_branch: u32,
    pub basal_trunk_scale: f64,
    pub apical_trunk_scale: f64,
}

impl MorphologySource for ProceduralLayout {
    fn name(&self) -> &'static str {
        "procedural"
    }

    fn layout(&self) -> Result<MorphologyLayout> {
        let n = self.basal_branches + self.apical_branches;
        if n == 0 || n > 16 {
            return Err(AmesError::Limit(format!(
                "procedural layout needs 1..=16 branches, got {n}"
            )));
        }
        if self.compartments_per_branch == 0 || self.compartments_per_branch > 8 {
            return Err(AmesError::Limit(format!(
                "procedural layout needs 1..=8 compartments per branch, got {}",
                self.compartments_per_branch
            )));
        }
        for (label, s) in [
            ("basal", self.basal_trunk_scale),
            ("apical", self.apical_trunk_scale),
        ] {
            if !(s.is_finite() && s > 0.0 && s <= 10.0) {
                return Err(AmesError::invalid(format!(
                    "{label} trunk scale must be in (0, 10], got {s}"
                )));
            }
        }
        let mut branches = Vec::new();
        for _ in 0..self.basal_branches {
            branches.push(BranchLayout {
                class: DendriteClass::Basal,
                compartments: self.compartments_per_branch,
                compartment_length_units: self.basal_trunk_scale,
            });
        }
        for _ in 0..self.apical_branches {
            branches.push(BranchLayout {
                class: DendriteClass::Apical,
                compartments: self.compartments_per_branch,
                compartment_length_units: self.apical_trunk_scale,
            });
        }
        Ok(MorphologyLayout {
            branches,
            kind: "procedural".into(),
            source: format!(
                "procedural layout: {} basal + {} apical branches x {} compartments, compartment length = AARNN trunk scale",
                self.basal_branches, self.apical_branches, self.compartments_per_branch
            ),
        })
    }
}

/// Measured reconstructions in SWC format. Scaffold only.
#[derive(Debug, Clone)]
pub struct SwcMorphology {
    pub path: std::path::PathBuf,
}

impl MorphologySource for SwcMorphology {
    fn name(&self) -> &'static str {
        "swc"
    }

    fn layout(&self) -> Result<MorphologyLayout> {
        Err(AmesError::unsupported(
            "morphology-extractor",
            format!(
                "SWC reconstruction import ({}) is not implemented: it needs an SWC parser, \
                 a compartmentalisation rule (e.g. lambda-rule segment lengths) and per-segment \
                 diameters mapped to axial/leak conductances",
                self.path.display()
            ),
        ))
    }
}

/// The engine's grown `morpho` arbors (feature `morpho`). Scaffold only.
#[derive(Debug, Clone)]
pub struct AarnnArborSnapshot {
    pub snapshot: std::path::PathBuf,
}

impl MorphologySource for AarnnArborSnapshot {
    fn name(&self) -> &'static str {
        "aarnn-morpho-snapshot"
    }

    fn layout(&self) -> Result<MorphologyLayout> {
        Err(AmesError::unsupported(
            "morphology-extractor",
            format!(
                "extracting compartments from grown AARNN arbors ({}) is not implemented: \
                 network JSON snapshots do not persist per-neuron dendrite segment geometry; \
                 it needs an exporter from the engine's morphology structures",
                self.snapshot.display()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_layout_validates() {
        let p = ProceduralLayout {
            basal_branches: 2,
            apical_branches: 2,
            compartments_per_branch: 3,
            basal_trunk_scale: 0.75,
            apical_trunk_scale: 1.35,
        };
        let l = p.layout().unwrap();
        assert_eq!(l.compartment_count(), 12);
        let bad = ProceduralLayout {
            compartments_per_branch: 0,
            ..p
        };
        assert!(bad.layout().is_err());
    }

    #[test]
    fn measured_sources_are_honest_scaffolds() {
        let e = SwcMorphology {
            path: "x.swc".into(),
        }
        .layout()
        .unwrap_err();
        assert!(matches!(e, AmesError::NotYetSupported { .. }));
    }
}
