// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # 3D Topology and Spatial Layout Scaffolding
//!
//! This module provides the data structures for managing the spatial 3D layout
//! of neurons in the network. It is used primarily when the `growth3d` feature
//! is enabled to track the physical positions of somas across hidden, sensory,
//! and output layers.
//!
//! ## Key Structures:
//! - `Node3D`: Represents a single neuron's position and its layer assignment.
//! - `Topology3D`: A container that organizes nodes by their respective layers.
//!
//! This spatial information is essential for calculating distance-dependent
//! connection probabilities and for rendering the network in the 3D UI.

#![cfg(feature = "growth3d")]

#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    derive(serde::Serialize, serde::Deserialize)
)]
#[derive(Clone, Debug, Default)]
pub struct Node3D {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub layer: usize,
    pub region_name: Option<String>,
    pub type_name: Option<String>,
}

#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    serde(rename_all = "snake_case")
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EarlyCellPhase {
    #[default]
    Specification,
    Migration,
    Differentiation,
}

#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    derive(serde::Serialize, serde::Deserialize)
)]
#[derive(Clone, Debug, Default)]
pub struct EarlyCell3D {
    pub id: u64,
    pub source_layer: usize,
    pub source_parent: usize,
    pub target_layer: usize,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub start_x: f32,
    pub start_y: f32,
    pub start_z: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub target_z: f32,
    pub age_ms: f32,
    pub maturation_ms: f32,
    pub phase: EarlyCellPhase,
    pub region_name: Option<String>,
    pub target_type_name: Option<String>,
}

#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
#[derive(Clone, Debug, Default)]
pub struct Topology3D {
    pub layers: Vec<Vec<Node3D>>, // hidden layers only
    pub sensory_nodes: Vec<Node3D>,
    pub output_nodes: Vec<Node3D>,
    pub early_cells: Vec<EarlyCell3D>,
    /// Physical scale of the coordinates, when the importer recorded one
    /// (absent for designed and legacy networks, and then not written).
    #[cfg_attr(
        any(feature = "ui", feature = "growth3d"),
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub coordinate_frame: Option<CoordinateFrame>,
}

/// How a network's stored coordinates map to physical space.
///
/// For every stored position `p` (hidden, sensory and output nodes, early
/// cells, brain-region centres) the physical position in the source's own
/// space is `origin_um + um_per_unit * p`, in micrometres; a length scales
/// by `um_per_unit` alone. The importer that placed the cells records the
/// frame and it is stored, never recomputed: the physical size of a
/// normalised network cannot be recovered from its positions.
///
/// A network without a frame (designed circuits, legacy files) is in
/// normalised scene units of no stated physical size, and its spatial
/// parameters (`volume_transmission_radius`, `spawn_radius`, the conduction
/// velocities, ...) keep their meaning in those units. The runtime does not
/// read the frame yet; it is carried through load and save.
#[cfg_attr(
    any(feature = "ui", feature = "growth3d"),
    derive(serde::Serialize, serde::Deserialize)
)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoordinateFrame {
    /// Unit of the stored coordinates: `normalised` (scaled from the
    /// source), `um` or `nm`.
    pub units: String,
    /// Physical length of one stored unit, in micrometres.
    pub um_per_unit: f64,
    /// Physical position (source space, micrometres) of the stored origin.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub origin_um: [f64; 3],
    /// Size of the bounding box of the placed cells, micrometres.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub extent_um: [f64; 3],
    /// The source space, e.g. BANC `position` (4 x 4 x 45 nm voxels).
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub source_space: String,
    /// How the stored coordinates were derived from the source.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub method: String,
    /// Cells placed at a measured position.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub measured_cells: u64,
    /// Cells without a measured position, placed by `imputation`.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub imputed_cells: u64,
    /// How the cells without a measured position were placed.
    #[cfg_attr(any(feature = "ui", feature = "growth3d"), serde(default))]
    pub imputation: String,
    /// Cells whose source position lay outside the plausible envelope and
    /// counted as missing (imputed, or left without a position).
    #[cfg_attr(
        any(feature = "ui", feature = "growth3d"),
        serde(default, skip_serializing_if = "is_zero")
    )]
    pub out_of_bounds_cells: u64,
}

#[cfg(any(feature = "ui", feature = "growth3d"))]
fn is_zero(x: &u64) -> bool {
    *x == 0
}

impl CoordinateFrame {
    /// Physical position (source space, micrometres) of a stored position.
    pub fn to_um(&self, p: [f64; 3]) -> [f64; 3] {
        [
            self.origin_um[0] + self.um_per_unit * p[0],
            self.origin_um[1] + self.um_per_unit * p[1],
            self.origin_um[2] + self.um_per_unit * p[2],
        ]
    }

    /// A physical length (micrometres) in stored units.
    pub fn units_from_um(&self, len_um: f64) -> f64 {
        len_um / self.um_per_unit
    }
}

impl Topology3D {
    pub fn new() -> Self {
        Self {
            layers: Vec::new(),
            sensory_nodes: Vec::new(),
            output_nodes: Vec::new(),
            early_cells: Vec::new(),
            coordinate_frame: None,
        }
    }
    pub fn add_layer(&mut self) {
        self.layers.push(Vec::new());
    }
    pub fn add_neuron(&mut self, layer: usize, node: Node3D) {
        if layer >= self.layers.len() {
            self.layers.resize_with(layer + 1, Vec::new);
        }
        self.layers[layer].push(Node3D { layer, ..node });
    }
    pub fn add_early_cell(&mut self, cell: EarlyCell3D) {
        self.early_cells.push(cell);
    }
    #[allow(dead_code)]
    pub fn len(&self, layer: usize) -> usize {
        self.layers.get(layer).map(|v| v.len()).unwrap_or(0)
    }
}

// Simple orthographic projection helper (no rotation), with basic depth cue:
#[allow(dead_code)]
pub fn project_ortho(normalized_x: f32, normalized_y: f32, normalized_z: f32) -> (f32, f32, f32) {
    // Input coords assumed roughly in [-1, 1]. Return (x, y, depth_factor)
    let depth = (1.0 - (normalized_z + 1.0) * 0.5).clamp(0.0, 1.0); // near z=1 -> small; far z=-1 -> big
    (normalized_x, normalized_y, depth)
}
