// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What an executor reports about a network and about itself, and how
//! neuron sets resolve against a network's layout.

use crate::rng::Rng;
use crate::spec::{
    EmbodimentEngine, NeuronProperty, NeuronSet, PopulationKind, Recording, SetOperation, Stimulus,
    SynapticManipulation, TopologyClass,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One neuron: its population and index. Hidden indices count across all
/// hidden layers in order.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct NeuronAddress {
    pub population: PopulationKind,
    pub index: u32,
}

impl NeuronAddress {
    pub const fn new(population: PopulationKind, index: u32) -> Self {
        Self { population, index }
    }
}

/// Sizes and summary of a network, enough to validate and estimate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkDescriptor {
    pub id: String,
    pub name: String,
    /// Biomimicry profile (`human`, `celegans`, `drosophila`, `hexapod`,
    /// `zebrafish`), when known.
    pub species: Option<String>,
    /// Neuron model (`aarnn`, `izh`, `lif`).
    pub neuron_model: String,
    /// AARNN depth tier of the network.
    pub aarnn_depth: u8,
    pub dt_ms: f64,
    pub sensory: u32,
    pub hidden_layers: Vec<u32>,
    pub output: u32,
    pub synapses: u64,
    /// Growth and pruning are on (they always are for AARNN networks).
    pub growth_enabled: bool,
    /// Labels available for property sets, with neuron counts.
    pub labels: BTreeMap<String, BTreeMap<String, u32>>,
    /// Named node sets the network defines, with neuron counts.
    pub node_sets: BTreeMap<String, u32>,
    /// SHA-256 of the network's canonical snapshot, when known.
    pub digest: Option<String>,
}

impl NetworkDescriptor {
    pub fn hidden(&self) -> u64 {
        self.hidden_layers.iter().map(|&n| n as u64).sum()
    }

    pub fn neurons(&self) -> u64 {
        self.sensory as u64 + self.hidden() + self.output as u64
    }

    /// Neurons with a membrane model (hidden and output).
    pub fn membrane_neurons(&self) -> u64 {
        self.hidden() + self.output as u64
    }
}

/// Labels of every neuron, for resolving property and predefined sets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NeuronLayout {
    pub sensory: u32,
    pub hidden_layers: Vec<u32>,
    pub output: u32,
    /// `(property, lower-cased label) -> neurons`.
    pub labels: BTreeMap<(NeuronProperty, String), Vec<NeuronAddress>>,
    pub node_sets: BTreeMap<String, Vec<NeuronAddress>>,
    /// Neurons by topology class. Neurons with no entry take
    /// `default_topology`.
    pub topology: BTreeMap<TopologyClass, Vec<NeuronAddress>>,
    pub default_topology: Option<TopologyClass>,
}

impl NeuronLayout {
    pub fn from_descriptor(descriptor: &NetworkDescriptor) -> Self {
        Self {
            sensory: descriptor.sensory,
            hidden_layers: descriptor.hidden_layers.clone(),
            output: descriptor.output,
            ..Self::default()
        }
    }

    pub fn population_len(&self, population: PopulationKind) -> u32 {
        match population {
            PopulationKind::Sensory => self.sensory,
            PopulationKind::Hidden => self.hidden_layers.iter().sum(),
            PopulationKind::Output => self.output,
        }
    }

    /// Global hidden index range of one layer.
    pub fn layer_range(&self, layer: u32) -> Option<std::ops::Range<u32>> {
        let layer = layer as usize;
        if layer >= self.hidden_layers.len() {
            return None;
        }
        let start: u32 = self.hidden_layers[..layer].iter().sum();
        Some(start..start + self.hidden_layers[layer])
    }

    /// Hidden layer and index within it of a global hidden index.
    pub fn split_hidden(&self, index: u32) -> Option<(usize, usize)> {
        let mut rest = index;
        for (layer, &size) in self.hidden_layers.iter().enumerate() {
            if rest < size {
                return Some((layer, rest as usize));
            }
            rest -= size;
        }
        None
    }

    fn all(&self) -> Vec<NeuronAddress> {
        let mut out = Vec::new();
        for population in [
            PopulationKind::Sensory,
            PopulationKind::Hidden,
            PopulationKind::Output,
        ] {
            out.extend(
                (0..self.population_len(population)).map(|i| NeuronAddress::new(population, i)),
            );
        }
        out
    }
}

/// Why a neuron set did not resolve.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ResolveError {
    #[error("neuron set `{set}` refers to unknown set `{missing}`")]
    UnknownSet { set: String, missing: String },
    #[error("neuron set `{set}` is part of a reference cycle")]
    Cycle { set: String },
    #[error("neuron set `{set}`: hidden layer {layer} does not exist")]
    NoSuchLayer { set: String, layer: u32 },
    #[error("neuron set `{set}`: index {index} is outside the {population:?} population of {len}")]
    IndexOutOfRange {
        set: String,
        population: PopulationKind,
        index: u32,
        len: u32,
    },
    #[error("neuron set `{set}`: the network has no node set `{node_set}`")]
    NoSuchNodeSet { set: String, node_set: String },
}

/// Resolves every set to a sorted, de-duplicated list of neurons.
pub fn resolve_sets(
    sets: &BTreeMap<String, NeuronSet>,
    layout: &NeuronLayout,
) -> Result<BTreeMap<String, Vec<NeuronAddress>>, ResolveError> {
    let mut done = BTreeMap::new();
    for name in sets.keys() {
        let mut visiting = BTreeSet::new();
        resolve_one(name, sets, layout, &mut done, &mut visiting)?;
    }
    Ok(done)
}

fn sample(mut neurons: Vec<NeuronAddress>, sampling: &crate::spec::Sampling) -> Vec<NeuronAddress> {
    let Some(percentage) = sampling.sample_percentage.as_ref().map(|p| p.get()) else {
        return neurons;
    };
    let keep = ((neurons.len() as f64) * percentage / 100.0).round() as usize;
    let mut rng = Rng::new(sampling.sample_seed.unwrap_or(0), 0x5a3d_1e5e);
    // Partial Fisher-Yates: the first `keep` entries are a uniform sample.
    for i in 0..keep.min(neurons.len()) {
        let j = i + rng.below((neurons.len() - i) as u64) as usize;
        neurons.swap(i, j);
    }
    neurons.truncate(keep);
    neurons.sort_unstable();
    neurons
}

fn resolve_one(
    name: &str,
    sets: &BTreeMap<String, NeuronSet>,
    layout: &NeuronLayout,
    done: &mut BTreeMap<String, Vec<NeuronAddress>>,
    visiting: &mut BTreeSet<String>,
) -> Result<Vec<NeuronAddress>, ResolveError> {
    if let Some(found) = done.get(name) {
        return Ok(found.clone());
    }
    let set = name.to_string();
    if !visiting.insert(set.clone()) {
        return Err(ResolveError::Cycle { set });
    }
    let Some(definition) = sets.get(name) else {
        return Err(ResolveError::UnknownSet {
            set: set.clone(),
            missing: set,
        });
    };
    let mut neurons =
        match definition {
            NeuronSet::All(all) => sample(layout.all(), &all.sampling),
            NeuronSet::Population(population) => {
                let neurons = match (population.population, population.layer) {
                    (PopulationKind::Hidden, Some(layer)) => layout
                        .layer_range(layer)
                        .ok_or(ResolveError::NoSuchLayer {
                            set: set.clone(),
                            layer,
                        })?
                        .map(|i| NeuronAddress::new(PopulationKind::Hidden, i))
                        .collect(),
                    (kind, _) => (0..layout.population_len(kind))
                        .map(|i| NeuronAddress::new(kind, i))
                        .collect(),
                };
                sample(neurons, &population.sampling)
            }
            NeuronSet::Ids(ids) => {
                let (offset, len) = match (ids.population, ids.layer) {
                    (PopulationKind::Hidden, Some(layer)) => {
                        let range = layout.layer_range(layer).ok_or(ResolveError::NoSuchLayer {
                            set: set.clone(),
                            layer,
                        })?;
                        (range.start, range.end - range.start)
                    }
                    (kind, _) => (0, layout.population_len(kind)),
                };
                let mut out = Vec::with_capacity(ids.ids.len());
                for &index in &ids.ids {
                    if index >= len {
                        return Err(ResolveError::IndexOutOfRange {
                            set: set.clone(),
                            population: ids.population,
                            index,
                            len,
                        });
                    }
                    out.push(NeuronAddress::new(ids.population, offset + index));
                }
                out
            }
            NeuronSet::Property(property) => {
                let mut out = Vec::new();
                for value in &property.values {
                    if let Some(found) = layout
                        .labels
                        .get(&(property.property, value.to_lowercase()))
                    {
                        out.extend_from_slice(found);
                    }
                }
                out.sort_unstable();
                out.dedup();
                sample(out, &property.sampling)
            }
            NeuronSet::TopologyClass(topology) => {
                let mut out = Vec::new();
                let listed: BTreeSet<NeuronAddress> =
                    layout.topology.values().flatten().copied().collect();
                for class in &topology.classes {
                    if let Some(found) = layout.topology.get(class) {
                        out.extend_from_slice(found);
                    }
                    if layout.default_topology == Some(*class) {
                        out.extend(layout.all().into_iter().filter(|n| !listed.contains(n)));
                    }
                }
                out.sort_unstable();
                out.dedup();
                sample(out, &topology.sampling)
            }
            NeuronSet::Predefined(predefined) => {
                let found = layout.node_sets.get(&predefined.node_set).ok_or(
                    ResolveError::NoSuchNodeSet {
                        set: set.clone(),
                        node_set: predefined.node_set.clone(),
                    },
                )?;
                sample(found.clone(), &predefined.sampling)
            }
            NeuronSet::Combined(combined) => {
                let mut members = Vec::with_capacity(combined.sets.len());
                for member in &combined.sets {
                    if !sets.contains_key(member) {
                        return Err(ResolveError::UnknownSet {
                            set: set.clone(),
                            missing: member.clone(),
                        });
                    }
                    members.push(
                        resolve_one(member, sets, layout, done, visiting)?
                            .into_iter()
                            .collect::<BTreeSet<_>>(),
                    );
                }
                let mut iter = members.into_iter();
                let first = iter.next().unwrap_or_default();
                let joined = iter.fold(first, |acc, next| match combined.operation {
                    SetOperation::Union => acc.union(&next).copied().collect(),
                    SetOperation::Intersection => acc.intersection(&next).copied().collect(),
                    SetOperation::Difference => acc.difference(&next).copied().collect(),
                });
                joined.into_iter().collect()
            }
        };
    neurons.sort_unstable();
    neurons.dedup();
    visiting.remove(name);
    done.insert(set, neurons.clone());
    Ok(neurons)
}

/// What an executor can run. Validation reports anything outside this as
/// `unsupported`, so a draft can still be written, checked and estimated.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EngineCapabilities {
    /// Executor name, e.g. `aarnn-local` or `mock`.
    pub executor: String,
    /// Stimulus `type` tags it supports.
    pub stimuli: BTreeSet<String>,
    /// Recording `type` tags it supports.
    pub recordings: BTreeSet<String>,
    /// Synaptic manipulation `type` tags it supports.
    pub synaptic_manipulations: BTreeSet<String>,
    /// Neuronal manipulation `type` tags it supports.
    pub neuronal_manipulations: BTreeSet<String>,
    /// Embodiment engines it can drive.
    pub embodiment_engines: BTreeSet<String>,
    /// Labels (cell type, region, modality) are available.
    pub labels: bool,
    /// A GPU is present and certified kernels are available.
    pub gpu: bool,
    /// Runs it can execute at once.
    pub parallel_runs: u32,
    /// Cores each run's step uses.
    pub cores_per_run: u32,
    /// Node class for cost accounting (e.g. `cpu`, `gpu`, `laptop`).
    pub node_class: String,
}

impl EngineCapabilities {
    pub fn supports_stimulus(&self, stimulus: &Stimulus) -> bool {
        self.stimuli.contains(stimulus.kind())
    }

    pub fn supports_recording(&self, recording: &Recording) -> bool {
        self.recordings.contains(recording.kind())
    }

    pub fn supports_synaptic(&self, manipulation: &SynapticManipulation) -> bool {
        let kind = match manipulation {
            SynapticManipulation::ScaleWeights(_) => "scale_weights",
            SynapticManipulation::Disconnect(_) => "disconnect",
            SynapticManipulation::ReceptorBlock(_) => "receptor_block",
        };
        self.synaptic_manipulations.contains(kind)
    }

    pub fn supports_engine(&self, engine: EmbodimentEngine) -> bool {
        self.embodiment_engines.contains(engine.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::*;

    fn layout() -> NeuronLayout {
        let mut layout = NeuronLayout {
            sensory: 4,
            hidden_layers: vec![3, 5],
            output: 2,
            ..NeuronLayout::default()
        };
        layout.labels.insert(
            (NeuronProperty::CellType, "mn9".into()),
            vec![NeuronAddress::new(PopulationKind::Output, 1)],
        );
        layout
    }

    #[test]
    fn sets_resolve_and_combine() {
        let mut sets = BTreeMap::new();
        sets.insert(
            "layer1".into(),
            NeuronSet::Population(PopulationSet {
                population: PopulationKind::Hidden,
                layer: Some(1),
                sampling: Sampling::default(),
            }),
        );
        sets.insert(
            "first".into(),
            NeuronSet::Ids(IdSet {
                population: PopulationKind::Hidden,
                layer: Some(1),
                ids: vec![0, 1],
            }),
        );
        sets.insert(
            "rest".into(),
            NeuronSet::Combined(CombinedSet {
                operation: SetOperation::Difference,
                sets: vec!["layer1".into(), "first".into()],
            }),
        );
        sets.insert(
            "mn9".into(),
            NeuronSet::Property(PropertySet {
                property: NeuronProperty::CellType,
                values: vec!["MN9".into()],
                sampling: Sampling::default(),
            }),
        );
        let resolved = resolve_sets(&sets, &layout()).unwrap();
        assert_eq!(resolved["layer1"].len(), 5);
        assert_eq!(
            resolved["first"][0],
            NeuronAddress::new(PopulationKind::Hidden, 3)
        );
        assert_eq!(resolved["rest"].len(), 3);
        assert_eq!(
            resolved["mn9"],
            vec![NeuronAddress::new(PopulationKind::Output, 1)]
        );
    }

    #[test]
    fn cycles_and_bad_indices_are_errors() {
        let mut sets = BTreeMap::new();
        sets.insert(
            "a".into(),
            NeuronSet::Combined(CombinedSet {
                operation: SetOperation::Union,
                sets: vec!["b".into()],
            }),
        );
        sets.insert(
            "b".into(),
            NeuronSet::Combined(CombinedSet {
                operation: SetOperation::Union,
                sets: vec!["a".into()],
            }),
        );
        assert!(matches!(
            resolve_sets(&sets, &layout()),
            Err(ResolveError::Cycle { .. })
        ));
        let mut sets = BTreeMap::new();
        sets.insert(
            "x".into(),
            NeuronSet::Ids(IdSet {
                population: PopulationKind::Output,
                layer: None,
                ids: vec![2],
            }),
        );
        assert!(matches!(
            resolve_sets(&sets, &layout()),
            Err(ResolveError::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn sampling_is_seeded_and_sized() {
        let sampling = Sampling {
            sample_percentage: Some(crate::scan::Scan::One(50.0)),
            sample_seed: Some(7),
        };
        let all = layout().all();
        let a = sample(all.clone(), &sampling);
        let b = sample(all, &sampling);
        assert_eq!(a, b);
        assert_eq!(a.len(), 7);
    }
}
