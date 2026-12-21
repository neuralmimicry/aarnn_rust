// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hidden-layer sharding of the legacy [`Runner`] kernel.
//!
//! A distributed worker owns a contiguous range of whole hidden layers
//! (`Runner::layer_range`, assigned by the orchestrator's `LoadNetwork`
//! command) plus the output stage when it owns the output source layer (or,
//! with biological I/O, the extra execution layer `num_hidden_layers`).
//! Layers are never split, so recurrent drive and electrical synapses
//! (`w_gap`) are always shard-local. Across a shard boundary the kernel reads
//! the boundary layer's spikes (feed-forward: the current step of `l - 1`;
//! feedback: the previous step of `l + 1`), its delay history and STP/trace
//! state derived from those spikes and, for graded cells, its membrane
//! voltage. [`Runner::stage_remote_layer`] admits that state at the point of
//! the step where the single-node kernel computes the remote layer.
//!
//! [`LayerShardGroup`] is the in-process lock-step reference: it steps the
//! shards in ascending layer order and hands each one every remote layer's
//! newest committed state (and the output owner's previous-step output),
//! which reproduces single-node execution. The free functions below are the
//! wire helpers used by the gRPC transport in `distributed.rs`.

use crate::runner::{Runner, StepOut};
use std::ops::Range;

/// How boundary state crosses shards in [`LayerShardGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryExchange {
    /// Stage spikes (plus membrane voltages of layers with graded cells) and
    /// the output owner's previous output; admitted by the kernel at the
    /// single-node evaluation point. This is the distributed transport.
    Staged,
    /// The transport before staged admission: overwrite each remote layer's
    /// `last_spk_h` with the owner's spikes before the step. No voltages,
    /// delay history, STP/trace replay or output state cross the boundary.
    /// Kept to quantify that behaviour against single-node execution.
    LegacySpikeOverwrite,
    /// No boundary exchange: remote layers stay at their initial state.
    /// Shows that a network's shards depend on the boundary at all.
    Isolated,
    /// [`BoundaryExchange::Staged`] limited to what each shard reads
    /// ([`LayerReadModel::reads`]): layers it does not read are not staged,
    /// and membrane voltages only where it reads them. This is routed spike
    /// delivery (`NM_SPIKE_ROUTING=consumers` in `distributed.rs`).
    Routed,
    /// Only the synaptic boundary ([`LayerReadModel::synaptic_reads`]),
    /// ignoring brain-wide reductions. Not a transport: it shows which
    /// brain-wide reads a network depends on.
    SynapticOnly,
}

/// What a layer shard reads of a hidden layer another shard computes.
/// Ordered by content: each level includes the one before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RemoteLayerRead {
    /// Not read: admitting the layer changes only this shard's copy of it,
    /// which nothing this shard computes reads.
    #[default]
    None,
    /// The spike vector and the state the kernel derives from it on
    /// admission (delay history, STP release frame, plasticity traces).
    Spikes,
    /// Spikes plus membrane voltages (graded release and graded traces).
    SpikesAndMembrane,
}

/// Per hidden layer, whether it holds cells that a brain-wide reduction of
/// the kernel reads ([`Runner::layer_shard_cell_roles`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerShardCellRoles {
    /// A cell of a modulatory pool (environmental neuromodulator drive).
    pub modulatory_pool: Vec<bool>,
    /// A neuromodulatory-type cell (volume transmission source).
    pub neuromod_type: Vec<bool>,
    /// A cell of the modulatory-cell mask (plasticity gate).
    pub modulatory_mask: Vec<bool>,
}

/// Which state of each hidden layer a layer shard of one network reads,
/// derived from the network's configuration and topology.
///
/// A shard computing the execution layers `range` (see [`LayerShardGroup`])
/// reads, of the layers outside it:
/// - the synaptic boundary: the layer before `range.start` (feed-forward
///   synapses and their delay history, STP and traces) and the layer at
///   `range.end` (feedback synapses), with membrane voltages for graded
///   release. Recurrent synapses and gap junctions are intra-layer, and no
///   synapse joins non-adjacent layers (the weight store has no such
///   matrix), so growth cannot add another boundary;
/// - the output source layer: all of it when the shard computes the
///   output stage, and otherwise what drives the shard's local copy of the
///   output stage ([`Runner::layer_shard_output_stage_input`]);
/// - every layer a brain-wide reduction reads
///   ([`Runner::layer_shard_brain_wide_reads`]), on every shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerReadModel {
    pub num_hidden_layers: usize,
    /// Execution layer whose shard computes the output stage: the output
    /// source layer, or `num_hidden_layers` with biological I/O.
    pub output_stage_layer: usize,
    /// Hidden layer the output stage reads.
    pub output_source_layer: usize,
    /// What a shard that does not compute the output stage reads of the
    /// output source layer ([`Runner::layer_shard_output_stage_input`]).
    pub local_output_stage_input: RemoteLayerRead,
    /// When set, the model cannot bound the reads of this configuration
    /// ([`Runner::layer_shard_routing_blocker`]): every shard reads every
    /// layer in full, as with broadcast delivery.
    pub broadcast_reason: Option<&'static str>,
    /// Per hidden layer, read by every shard.
    pub brain_wide: Vec<RemoteLayerRead>,
    /// Why `brain_wide` reads anything (for logs).
    pub brain_wide_reasons: Vec<&'static str>,
}

impl LayerReadModel {
    /// Derive the model from the runner's configuration and topology as its
    /// next step will read them. Costs one pass over the cells (two while
    /// volume transmission is on, as the kernel's own step does).
    pub fn from_runner(runner: &Runner) -> Self {
        let cells = runner.layer_shard_cell_roles();
        let num_hidden_layers = runner.net.num_hidden_layers;
        let (_, output_source_layer) = runner.get_io_layers();
        let output_stage_layer = if runner.net.io_channels_are_biological {
            num_hidden_layers
        } else {
            output_source_layer
        };
        let (brain_wide, brain_wide_reasons) = runner.layer_shard_brain_wide_reads(&cells);
        Self {
            num_hidden_layers,
            output_stage_layer,
            output_source_layer,
            local_output_stage_input: runner.layer_shard_output_stage_input(),
            broadcast_reason: runner.layer_shard_routing_blocker(),
            brain_wide,
            brain_wide_reasons,
        }
    }

    /// What a shard computing `range` reads of each hidden layer; `None`
    /// for the layers it computes.
    pub fn reads(&self, range: &Range<usize>) -> Vec<RemoteLayerRead> {
        if self.broadcast_reason.is_some() {
            return (0..self.num_hidden_layers)
                .map(|layer| {
                    if range.contains(&layer) {
                        RemoteLayerRead::None
                    } else {
                        RemoteLayerRead::SpikesAndMembrane
                    }
                })
                .collect();
        }
        let mut reads = self.synaptic_reads(range);
        for (layer, read) in reads.iter_mut().enumerate() {
            if !range.contains(&layer) {
                *read = (*read).max(self.brain_wide.get(layer).copied().unwrap_or_default());
            }
        }
        reads
    }

    /// The synaptic part of [`LayerReadModel::reads`].
    pub fn synaptic_reads(&self, range: &Range<usize>) -> Vec<RemoteLayerRead> {
        let hidden = self.num_hidden_layers;
        let mut reads = vec![RemoteLayerRead::None; hidden];
        let mut boundary = |layer: usize, level: RemoteLayerRead| {
            if layer < hidden && !range.contains(&layer) {
                reads[layer] = reads[layer].max(level);
            }
        };
        if range.is_empty() {
            return reads;
        }
        if let Some(upstream) = range.start.checked_sub(1) {
            boundary(upstream, RemoteLayerRead::SpikesAndMembrane);
        }
        boundary(range.end, RemoteLayerRead::SpikesAndMembrane);
        let output_input = if range.contains(&self.output_stage_layer) {
            RemoteLayerRead::SpikesAndMembrane
        } else {
            self.local_output_stage_input
        };
        boundary(self.output_source_layer, output_input);
        reads
    }

    /// Whether any shard's reads depend on more than the synaptic boundary.
    pub fn has_brain_wide_reads(&self) -> bool {
        self.brain_wide
            .iter()
            .any(|read| *read != RemoteLayerRead::None)
    }
}

/// Execution layers of a network: hidden layers plus the separate output
/// stage of a biological-I/O profile (as planned by the orchestrator).
pub fn execution_layer_count(runner: &Runner) -> usize {
    runner.net.num_hidden_layers + usize::from(runner.net.io_channels_are_biological)
}

/// Split `0..layers` into `shards` contiguous, non-empty ranges of near-equal
/// size (earlier ranges take the remainder).
pub fn even_layer_ranges(layers: usize, shards: usize) -> Vec<Range<usize>> {
    let shards = shards.clamp(1, layers.max(1));
    let base = layers / shards;
    let extra = layers % shards;
    let mut start = 0;
    (0..shards)
        .map(|i| {
            let len = base + usize::from(i < extra);
            let range = start..start + len;
            start += len;
            range
        })
        .collect()
}

/// Lock-step execution of one network split into hidden-layer shards.
pub struct LayerShardGroup {
    shards: Vec<Runner>,
    ranges: Vec<Range<usize>>,
    output_owner: usize,
    exchange: BoundaryExchange,
    /// Remote layer frames a routed exchange did not stage.
    skipped_frames: u64,
    /// Membrane payloads a routed exchange dropped (spikes still staged).
    stripped_membranes: u64,
}

impl LayerShardGroup {
    /// Bind identical runners (same snapshot) to contiguous layer ranges
    /// that cover every execution layer in ascending order.
    pub fn new(
        mut shards: Vec<Runner>,
        ranges: Vec<Range<usize>>,
        exchange: BoundaryExchange,
    ) -> Result<Self, String> {
        if shards.is_empty() || shards.len() != ranges.len() {
            return Err(format!(
                "{} runners for {} layer ranges",
                shards.len(),
                ranges.len()
            ));
        }
        let layers = execution_layer_count(&shards[0]);
        let mut next = 0;
        for range in &ranges {
            if range.start != next || range.end <= range.start {
                return Err(format!(
                    "layer ranges must be contiguous and non-empty: {ranges:?}"
                ));
            }
            next = range.end;
        }
        if next != layers {
            return Err(format!(
                "layer ranges {ranges:?} do not cover {layers} execution layers"
            ));
        }
        for (runner, range) in shards.iter_mut().zip(&ranges) {
            runner.layer_range = Some(range.clone());
            if let Some(split) = runner.output_junction_split() {
                return Err(split);
            }
        }
        let owners: Vec<usize> = (0..shards.len())
            .filter(|&i| shards[i].owns_output_stage())
            .collect();
        let [output_owner] = owners[..] else {
            return Err(format!("output stage owned by shards {owners:?}"));
        };
        Ok(Self {
            shards,
            ranges,
            output_owner,
            exchange,
            skipped_frames: 0,
            stripped_membranes: 0,
        })
    }

    /// Remote layer frames not staged and membrane payloads dropped by a
    /// routed exchange so far.
    pub fn routed_savings(&self) -> (u64, u64) {
        (self.skipped_frames, self.stripped_membranes)
    }

    pub fn shards(&self) -> &[Runner] {
        &self.shards
    }

    pub fn ranges(&self) -> &[Range<usize>] {
        &self.ranges
    }

    /// Index of the shard that owns hidden `layer`.
    pub fn layer_owner(&self, layer: usize) -> usize {
        self.ranges
            .iter()
            .position(|r| r.contains(&layer))
            .unwrap_or(0)
    }

    /// The shard that computes the output stage (and the embodiment output).
    pub fn output_runner(&self) -> &Runner {
        &self.shards[self.output_owner]
    }

    /// Advance the whole network by one step. Every shard receives the same
    /// sensory frame; only the owner of the sensory target layer uses it for
    /// drive. Returns the output owner's step result.
    pub fn step(&mut self, sensory: Option<&[i8]>) -> StepOut {
        let previous_output = self.shards[self.output_owner].last_spk_o.to_vec();
        let mut output = None;
        for i in 0..self.shards.len() {
            // Shards before `i` have committed this step, shards after it the
            // previous one: exactly the state the single-node kernel sees.
            let frames = if self.exchange == BoundaryExchange::Isolated {
                Vec::new()
            } else {
                self.remote_frames(i)
            };
            let reads = match self.exchange {
                BoundaryExchange::Routed => {
                    LayerReadModel::from_runner(&self.shards[i]).reads(&self.ranges[i])
                }
                BoundaryExchange::SynapticOnly => {
                    LayerReadModel::from_runner(&self.shards[i]).synaptic_reads(&self.ranges[i])
                }
                _ => Vec::new(),
            };
            let shard = &mut self.shards[i];
            match self.exchange {
                BoundaryExchange::Staged => {
                    for (layer, spikes, membrane_v) in &frames {
                        shard.stage_remote_layer(*layer, spikes, membrane_v.as_deref());
                    }
                    shard.stage_remote_output(&previous_output);
                }
                BoundaryExchange::Routed | BoundaryExchange::SynapticOnly => {
                    for (layer, spikes, membrane_v) in &frames {
                        match reads.get(*layer).copied().unwrap_or_default() {
                            RemoteLayerRead::None => self.skipped_frames += 1,
                            RemoteLayerRead::Spikes => {
                                if membrane_v.is_some() {
                                    self.stripped_membranes += 1;
                                }
                                shard.stage_remote_layer(*layer, spikes, None);
                            }
                            RemoteLayerRead::SpikesAndMembrane => {
                                shard.stage_remote_layer(*layer, spikes, membrane_v.as_deref())
                            }
                        }
                    }
                    shard.stage_remote_output(&previous_output);
                }
                BoundaryExchange::LegacySpikeOverwrite => {
                    for (layer, spikes, _) in &frames {
                        if let Some(dst) = shard.last_spk_h[*layer].as_slice_mut()
                            && dst.len() == spikes.len()
                        {
                            dst.copy_from_slice(spikes);
                        }
                    }
                }
                BoundaryExchange::Isolated => {}
            }
            let out = shard.step(sensory);
            if i == self.output_owner {
                output = Some(out);
            }
        }
        output.expect("output owner stepped")
    }

    /// Newest committed state of every hidden layer not owned by shard `i`.
    #[allow(clippy::type_complexity)]
    fn remote_frames(&self, i: usize) -> Vec<(usize, Vec<i8>, Option<Vec<f64>>)> {
        let hidden = self.shards[i].net.num_hidden_layers;
        let mut frames = Vec::new();
        for (j, owner) in self.shards.iter().enumerate() {
            if j == i {
                continue;
            }
            for layer in self.ranges[j].clone().filter(|l| *l < hidden) {
                let spikes = owner.last_spk_h[layer].to_vec();
                let membrane_v = owner
                    .layer_boundary_carries_membrane(layer)
                    .then(|| owner.v_h[layer].to_vec());
                frames.push((layer, spikes, membrane_v));
            }
        }
        frames
    }
}

/// Little-endian `f64` wire form of a boundary layer's membrane voltages.
pub fn encode_membrane_v(v: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 8);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// Decode [`encode_membrane_v`]; `None` when empty or not `width` values.
pub fn decode_membrane_v(bytes: &[u8], width: usize) -> Option<Vec<f64>> {
    if bytes.is_empty() || bytes.len() != width.checked_mul(8)? {
        return None;
    }
    Some(
        bytes
            .chunks_exact(8)
            .map(|c| f64::from_le_bytes(c.try_into().expect("8-byte chunk")))
            .collect(),
    )
}

/// Lock-step admission rule for a layer shard about to run the step that
/// starts at tick `t` (`Runner::t`) and publishes `step_index = t + 1`.
///
/// Every remote hidden layer must have delivered the state the single-node
/// kernel would read: an upstream layer (`< range.start`) its step `t + 1`,
/// a downstream layer (`>= range.end`) its step `t`, which at the shared
/// starting tick `origin` is the common initial state. `received(layer)` is
/// the newest step index received for that layer.
pub fn lockstep_boundary_ready(
    range: &Range<usize>,
    num_hidden_layers: usize,
    t: i64,
    origin: i64,
    received: impl Fn(usize) -> Option<i64>,
) -> bool {
    lockstep_boundary_ready_for(range, num_hidden_layers, t, origin, |_| true, received)
}

/// [`lockstep_boundary_ready`] over the remote layers for which `needed`
/// holds. Under routed delivery a shard waits only for the layers it reads
/// ([`LayerReadModel::reads`]): it never receives the others.
pub fn lockstep_boundary_ready_for(
    range: &Range<usize>,
    num_hidden_layers: usize,
    t: i64,
    origin: i64,
    needed: impl Fn(usize) -> bool,
    received: impl Fn(usize) -> Option<i64>,
) -> bool {
    (0..num_hidden_layers)
        .filter(|layer| !range.contains(layer) && needed(*layer))
        .all(|layer| {
            let have = received(layer);
            if layer < range.start {
                have.is_some_and(|s| s > t)
            } else {
                t <= origin || have.is_some_and(|s| s >= t)
            }
        })
}

#[cfg(all(test, feature = "growth3d"))]
pub(crate) mod tests {
    use super::*;
    use crate::config::{ClumpingDesign, LIFParams, NetworkConfig, NeuronTypeConfig, STDPParams};
    use crate::sim::{Learning, NeuronModel};

    /// Deterministic pseudo-random sequence in [-1, 1).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Features {
        pub(crate) graded: bool,
        pub(crate) tonic: bool,
        pub(crate) gap: bool,
        pub(crate) graded_output: bool,
        pub(crate) biological_io: bool,
        pub(crate) delays: bool,
        pub(crate) stochastic: bool,
    }

    pub(crate) const PLAIN: Features = Features {
        graded: false,
        tonic: false,
        gap: false,
        graded_output: false,
        biological_io: false,
        delays: false,
        stochastic: false,
    };

    const LAYERS: usize = 4;
    const WIDTH: usize = 8;
    const SENSORY: usize = 6;
    const OUTPUTS: usize = 5;
    const SPIKING_BIAS: f64 = 5.0;

    /// A frozen, deterministic multi-layer network exercising the requested
    /// features at every shard boundary, exported as a snapshot.
    fn snapshot(f: Features, depth: usize) -> String {
        snapshot_with_layers(f, depth, LAYERS)
    }

    /// [`snapshot`] with `layers` hidden layers.
    pub(crate) fn snapshot_with_layers(f: Features, depth: usize, layers: usize) -> String {
        snapshot_with_shape(f, depth, layers, WIDTH)
    }

    /// [`snapshot_with_layers`] with `width` cells per hidden layer.
    pub(crate) fn snapshot_with_shape(
        f: Features,
        depth: usize,
        layers: usize,
        width: usize,
    ) -> String {
        let mut net = NetworkConfig::default();
        net.clumping_design = ClumpingDesign::None;
        net.brain_regions = Vec::new();
        net.num_sensory_neurons = SENSORY;
        net.num_hidden_layers = layers;
        net.num_hidden_per_layer_initial = width;
        net.num_output_neurons = OUTPUTS;
        // A frozen circuit, as written by `scripts/aarnn_circuit.py` and the
        // connectome importers: no growth, morphology evolution or learning.
        net.growth_enabled = false;
        net.morpho_growth_enabled = false;
        net.use_morphology = f.delays;
        net.use_aarnn_delays = f.delays;
        net.thalamic_gating_enabled = false;
        net.aarnn_synaptic_energy_randomness = 0.0;
        net.perceptual_loop_enabled = false;
        net.aarnn_resonance_gain = 0.0;
        net.aarnn_ambient_energy_level = 0.0;
        net.theta_rhythm_enabled = false;
        net.aarnn_layer_depth = depth;
        net.sensory_target_layer = Some(0);
        net.output_source_layer = Some(layers - 1);
        net.io_channels_are_biological = f.biological_io;
        if f.stochastic {
            // Brain-wide stochastic and output-feedback drives.
            net.aarnn_synaptic_energy_randomness = 0.02;
            net.aarnn_resonance_gain = 0.2;
            net.thalamic_gating_enabled = true;
            net.perceptual_loop_enabled = true;
        }
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.set_dt(1.0);
        r.stdp.eta = 0.0;
        r.net.aarnn_plasticity_enabled = false;
        let mut spiking = r.net.aarnn_bio.clone();
        let mut graded = spiking.clone();
        // A sub-threshold bias keeps spiking cells near threshold at depth
        // >= 1 (adaptation and kinetic synapses) so spikes cross every
        // boundary; graded cells take theirs from `graded_tonic`.
        if depth > 0 {
            spiking.tonic_current = SPIKING_BIAS;
        }
        graded.graded_enabled = true;
        graded.graded_release_max_hz = 500.0;
        let mut tonic = spiking.clone();
        tonic.tonic_current = 12.0;
        let mut inhibited = spiking.clone();
        inhibited.tonic_current = -20.0;
        let mut graded_tonic = graded.clone();
        graded_tonic.tonic_current = 1.5;
        r.net.neuron_types = vec![
            NeuronTypeConfig {
                name: "Spiking".into(),
                bio_params: spiking,
            },
            NeuronTypeConfig {
                name: "Graded".into(),
                bio_params: graded.clone(),
            },
            NeuronTypeConfig {
                name: "Tonic".into(),
                bio_params: tonic,
            },
            NeuronTypeConfig {
                name: "GradedTonic".into(),
                bio_params: graded_tonic,
            },
            NeuronTypeConfig {
                name: "Inhibited".into(),
                bio_params: inhibited,
            },
        ];
        for (l, layer) in r.topo.layers.iter_mut().enumerate() {
            for (j, node) in layer.iter_mut().enumerate() {
                let kind = match (j % 4, f.graded, f.tonic) {
                    (0, true, true) => "GradedTonic",
                    (0 | 1, true, _) => "Graded",
                    (2, _, true) => "Tonic",
                    (3, _, true) => "Inhibited",
                    _ => "Spiking",
                };
                // Keep one purely spiking cell per layer.
                node.type_name = Some(if j == width - 1 { "Spiking" } else { kind }.into());
                let _ = l;
            }
        }
        for node in r.topo.output_nodes.iter_mut() {
            node.type_name = Some(
                if f.graded_output {
                    "GradedTonic"
                } else {
                    "Spiking"
                }
                .into(),
            );
        }
        let mut rng = Lcg(0x5eed_0000 + depth as u64);
        // Kinetic synapses (depth >= 1) deliver less charge per spike.
        let k = if depth == 0 { 1.0 } else { 15.0 };
        let mut fill = |m: &mut ndarray::Array2<f64>, density: f64, gain: f64| {
            for w in m.iter_mut() {
                let keep = rng.next().abs() < density;
                let value = rng.next();
                *w = if keep {
                    gain * (0.25 + value.abs()) * value.signum()
                } else {
                    0.0
                };
            }
        };
        fill(&mut r.w_in, 0.7, 9.0 * k);
        for m in r.w_hh_fwd.iter_mut() {
            fill(m, 0.6, 8.0 * k);
        }
        for m in r.w_hh_bwd.iter_mut() {
            fill(m, 0.4, 3.0 * k);
        }
        for m in r.w_hh_rec.iter_mut() {
            fill(m, 0.3, 3.0 * k);
        }
        fill(&mut r.w_out, 0.7, 8.0 * k);
        // Excitatory-biased so activity crosses every boundary.
        for m in r.w_hh_fwd.iter_mut() {
            m.mapv_inplace(|w| if w < 0.0 { 0.3 * w } else { w });
        }
        r.w_in.mapv_inplace(f64::abs);
        if f.gap {
            r.w_gap = (0..layers)
                .map(|_| {
                    let mut g = ndarray::Array2::<f64>::zeros((width, width));
                    for j in 0..width {
                        let k = (j + 1) % width;
                        g[(j, k)] = 0.4;
                        g[(k, j)] = 0.4;
                    }
                    g
                })
                .collect();
        }
        r.sync_bio_from_topo();
        r.export_network_json().expect("export test network")
    }

    pub(crate) fn runner_from(json: &str) -> Runner {
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.import_network_json(json).expect("import test network");
        r.set_dt(1.0);
        r.stdp.eta = 0.0;
        r
    }

    /// Output-cell junctions couple the readout layer and the output stage
    /// in one implicit solve: a layer split that separates them is refused
    /// (group bind and import), never run with the junctions switched off.
    #[test]
    fn output_junctions_refuse_a_split_output_stage() {
        let bio = Features {
            biological_io: true,
            ..PLAIN
        };
        let plain = snapshot_with_layers(bio, 0, 1);
        let mut snap: serde_json::Value = serde_json::from_str(&plain).unwrap();
        let (o, h) = (
            snap["w_out"]["rows"].as_u64().unwrap() as usize,
            snap["w_out"]["cols"].as_u64().unwrap() as usize,
        );
        let mut ho = vec![0.0; o * h];
        ho[0] = 0.4;
        snap["w_gap_out"] = serde_json::json!([{"rows": o, "cols": h, "data": ho}]);
        let json = snap.to_string();
        let probe = runner_from(&json);
        // One hidden layer and the biological output stage.
        assert_eq!(execution_layer_count(&probe), 2);
        assert!(probe.output_junction_split().is_none(), "unsliced");
        let split = LayerShardGroup::new(
            vec![runner_from(&json), runner_from(&json)],
            vec![0..1, 1..2],
            BoundaryExchange::Staged,
        );
        let error = split.err().expect("a split output stage is refused");
        assert!(error.contains("w_gap_out"), "{error}");
        assert!(
            LayerShardGroup::new(
                vec![runner_from(&json)],
                vec![0..2],
                BoundaryExchange::Staged
            )
            .is_ok()
        );
        let mut sliced = snap.clone();
        sliced["layer_range"] = serde_json::json!([0, 1]);
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        assert!(r.import_network_json(&sliced.to_string()).is_err());
        // Without output junctions the same split stays valid.
        assert!(
            LayerShardGroup::new(
                vec![runner_from(&plain), runner_from(&plain)],
                vec![0..1, 1..2],
                BoundaryExchange::Staged,
            )
            .is_ok()
        );
    }

    pub(crate) fn sensory_frame(step: usize) -> Vec<i8> {
        (0..SENSORY)
            .map(|i| i8::from((step * 7 + i * 3) % 5 < 2 || (step / 40 + i) % 6 == 0))
            .collect()
    }

    #[derive(Debug, Default)]
    struct Divergence {
        history_frames: usize,
        first_spike_mismatch: Option<usize>,
        spike_mismatches: usize,
        output_mismatches: usize,
        max_v_error: f64,
        max_v_o_error: f64,
        hidden_spikes: Vec<usize>,
        output_events: usize,
        graded_release: Vec<f64>,
        /// Frames not staged and membranes dropped by a routed exchange.
        routed_savings: (u64, u64),
    }

    impl Divergence {
        /// Every hidden layer spiked or released transmitter.
        fn all_layers_active(&self) -> bool {
            self.hidden_spikes
                .iter()
                .zip(&self.graded_release)
                .all(|(s, r)| *s > 0 || *r > 0.0)
        }

        fn exact(&self) -> bool {
            self.spike_mismatches == 0
                && self.output_mismatches == 0
                && self.max_v_error == 0.0
                && self.max_v_o_error == 0.0
        }
    }

    fn compare(
        f: Features,
        depth: usize,
        shards: usize,
        exchange: BoundaryExchange,
        steps: usize,
    ) -> Divergence {
        compare_layers(f, depth, LAYERS, shards, exchange, steps)
    }

    fn compare_layers(
        f: Features,
        depth: usize,
        layers: usize,
        shards: usize,
        exchange: BoundaryExchange,
        steps: usize,
    ) -> Divergence {
        compare_json(
            &snapshot_with_layers(f, depth, layers),
            shards,
            exchange,
            steps,
        )
    }

    /// The test network `json` with separate excitatory / inhibitory
    /// synaptic integration (`aarnn_synaptic_integration = separate`).
    pub(crate) fn separate_integration(json: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(json).expect("snapshot json");
        v["net"]["aarnn_synaptic_integration"] = serde_json::Value::from("separate");
        serde_json::to_string(&v).expect("snapshot json")
    }

    fn compare_json(
        json: &str,
        shards: usize,
        exchange: BoundaryExchange,
        steps: usize,
    ) -> Divergence {
        let json = json.to_string();
        let mut single = runner_from(&json);
        let layers = execution_layer_count(&single);
        let ranges = even_layer_ranges(layers, shards);
        let runners = ranges.iter().map(|_| runner_from(&json)).collect();
        let mut group = LayerShardGroup::new(runners, ranges, exchange).expect("valid shards");
        let hidden = single.net.num_hidden_layers;
        let mut d = Divergence {
            hidden_spikes: vec![0; hidden],
            graded_release: vec![0.0; hidden],
            ..Default::default()
        };
        for step in 0..steps {
            let s = sensory_frame(step);
            let a = single.step(Some(&s));
            let b = group.step(Some(&s));
            let mut mismatch = a.spk_o != b.spk_o;
            if mismatch {
                d.output_mismatches += 1;
            }
            d.output_events += a.spk_o.iter().filter(|x| **x != 0).count();
            for l in 0..single.net.num_hidden_layers {
                let owner = &group.shards()[group.layer_owner(l)];
                if single.last_spk_h[l] != owner.last_spk_h[l] {
                    d.spike_mismatches += 1;
                    mismatch = true;
                }
                d.hidden_spikes[l] += single.last_spk_h[l].iter().filter(|x| **x != 0).count();
                for (x, y) in single.v_h[l].iter().zip(owner.v_h[l].iter()) {
                    d.max_v_error = d.max_v_error.max((x - y).abs());
                }
                d.graded_release[l] += single
                    .graded_release_h(l)
                    .into_iter()
                    .flatten()
                    .sum::<f64>();
            }
            for (x, y) in single.v_o.iter().zip(group.output_runner().v_o.iter()) {
                d.max_v_o_error = d.max_v_o_error.max((x - y).abs());
            }
            if mismatch && d.first_spike_mismatch.is_none() {
                d.first_spike_mismatch = Some(step);
            }
        }
        assert_eq!(
            single.output_code(),
            group.output_runner().output_code(),
            "output code"
        );
        d.history_frames = single.hist_len;
        d.routed_savings = group.routed_savings();
        d
    }

    pub(crate) const CASES: [(&str, Features); 8] = [
        ("plain spiking", PLAIN),
        (
            "graded cells across boundaries",
            Features {
                graded: true,
                ..PLAIN
            },
        ),
        (
            "tonic currents",
            Features {
                tonic: true,
                ..PLAIN
            },
        ),
        (
            "gap junctions at boundary layers",
            Features { gap: true, ..PLAIN },
        ),
        (
            "graded pulse-density output",
            Features {
                graded: true,
                tonic: true,
                graded_output: true,
                ..PLAIN
            },
        ),
        (
            "biological I/O output-stage shard",
            Features {
                graded: true,
                biological_io: true,
                ..PLAIN
            },
        ),
        (
            "morphology axonal delays",
            Features {
                delays: true,
                graded: true,
                ..PLAIN
            },
        ),
        (
            "stochastic drives and perceptual output feedback",
            Features {
                stochastic: true,
                graded: true,
                ..PLAIN
            },
        ),
    ];

    /// Staged boundary admission reproduces single-node execution exactly
    /// (bit-identical spikes and membranes) for two, three and one-per-layer
    /// shards with graded cells, tonic currents, gap junctions, axonal
    /// delays, stochastic drives, a pulse-density output code and a
    /// biological-I/O output stage. Each case is active in every layer and
    /// diverges without the boundary.
    fn assert_staged_equivalence(depth: usize) {
        for (name, f) in CASES {
            let layers = LAYERS + usize::from(f.biological_io);
            for shards in [2usize, 3, layers] {
                let d = compare(f, depth, shards, BoundaryExchange::Staged, 200);
                assert!(
                    d.exact(),
                    "{name}, depth {depth}, {shards} shards diverged: {d:?}"
                );
                assert!(
                    d.all_layers_active(),
                    "{name}, depth {depth}: a layer is silent, test is vacuous: {d:?}"
                );
                assert!(
                    !f.delays || d.history_frames > 1,
                    "{name}: no axonal delay history, test is vacuous: {d:?}"
                );
            }
            let isolated = compare(f, depth, 2, BoundaryExchange::Isolated, 200);
            assert!(
                !isolated.exact(),
                "{name}, depth {depth}: shards do not depend on the boundary"
            );
        }
    }

    /// Instantaneous synaptic charge (depth 0).
    #[test]
    fn layer_shards_reproduce_single_node_execution_depth0() {
        assert_staged_equivalence(0);
    }

    /// Kinetic synapses, STP, adaptive thresholds and homeostasis (depth 3,
    /// the depth of the designed reflex circuits).
    #[test]
    fn layer_shards_reproduce_single_node_execution_depth3() {
        assert_staged_equivalence(3);
    }

    const ROUTED_LAYERS: usize = 6;

    /// Routed delivery stages on each shard only the layers its kernel reads
    /// (and membrane voltages only where it reads them), and still
    /// reproduces single-node execution exactly in every case. With six
    /// hidden layers a one-layer shard skips most of the network.
    fn assert_routed_equivalence(depth: usize) {
        let mut skipped_total = 0;
        for (name, f) in CASES {
            let json = snapshot_with_layers(f, depth, ROUTED_LAYERS);
            let model = LayerReadModel::from_runner(&runner_from(&json));
            let layers = ROUTED_LAYERS + usize::from(f.biological_io);
            for shards in [2usize, 3, layers] {
                let d = compare_layers(
                    f,
                    depth,
                    ROUTED_LAYERS,
                    shards,
                    BoundaryExchange::Routed,
                    200,
                );
                assert!(
                    d.exact(),
                    "{name}, depth {depth}, {shards} routed shards diverged: {d:?}"
                );
                if !model.has_brain_wide_reads() && shards >= 3 {
                    assert!(
                        d.routed_savings.0 > 0,
                        "{name}, depth {depth}, {shards} shards: routing skipped nothing: {d:?}"
                    );
                }
                skipped_total += d.routed_savings.0;
            }
        }
        assert!(skipped_total > 0, "routing never skipped a frame");
    }

    /// Separate excitatory / inhibitory synaptic integration across layer
    /// shards: staged and routed delivery reproduce single-node execution
    /// exactly at depths 0 and 3, and the mode changes the run (the
    /// networks carry signed weights), so the check is not vacuous.
    #[test]
    fn layer_shards_reproduce_separate_synaptic_integration() {
        for depth in [0usize, 3] {
            for (name, f) in CASES {
                let net_json = snapshot_with_layers(f, depth, LAYERS);
                let json = separate_integration(&net_json);
                let layers = LAYERS + usize::from(f.biological_io);
                for (shards, exchange) in [
                    (2usize, BoundaryExchange::Staged),
                    (layers, BoundaryExchange::Staged),
                    (3, BoundaryExchange::Routed),
                ] {
                    let d = compare_json(&json, shards, exchange, 150);
                    assert!(
                        d.exact(),
                        "{name}, depth {depth}, {shards} shards ({exchange:?}) diverged: {d:?}"
                    );
                }
                let (mut a, mut b) = (runner_from(&net_json), runner_from(&json));
                let mut differs = false;
                for step in 0..150 {
                    a.step(Some(&sensory_frame(step)));
                    b.step(Some(&sensory_frame(step)));
                    differs |= a.v_h != b.v_h || a.v_o != b.v_o;
                }
                assert!(
                    differs,
                    "{name}, depth {depth}: separate integration changed nothing"
                );
            }
        }
    }

    #[test]
    fn routed_layer_shards_reproduce_single_node_execution_depth0() {
        assert_routed_equivalence(0);
    }

    #[test]
    fn routed_layer_shards_reproduce_single_node_execution_depth3() {
        assert_routed_equivalence(3);
    }

    #[test]
    fn read_model_follows_the_synaptic_boundary() {
        let json = snapshot_with_layers(PLAIN, 3, ROUTED_LAYERS);
        let mut r = runner_from(&json);
        // Without the output gain floor a spiking source layer does not
        // drive the local output stage of other shards.
        r.net.aarnn_output_gain_floor_enabled = false;
        let model = LayerReadModel::from_runner(&r);
        assert!(!model.has_brain_wide_reads(), "{model:?}");
        use RemoteLayerRead::{None as N, Spikes as S, SpikesAndMembrane as M};
        assert_eq!(model.local_output_stage_input, N);
        // Middle layer: the layer before (feed-forward) and after (feedback).
        assert_eq!(model.reads(&(2..3)), vec![N, M, N, M, N, N]);
        // First layer: feedback only.
        assert_eq!(model.reads(&(0..1)), vec![N, M, N, N, N, N]);
        // The output owner (last layer) reads its feed-forward input.
        assert_eq!(model.reads(&(5..6)), vec![N, N, N, N, M, N]);
        // A two-layer range reads only around itself.
        assert_eq!(model.reads(&(1..3)), vec![M, N, N, M, N, N]);
        // A biological output stage (execution layer 6) fed by layer 2 reads
        // that source layer as well as the layer before it.
        r.net.io_channels_are_biological = true;
        r.net.output_source_layer = Some(2);
        let model = LayerReadModel::from_runner(&r);
        assert_eq!(model.output_stage_layer, 6);
        assert_eq!(model.reads(&(6..7)), vec![N, N, M, N, N, M]);
        assert_eq!(model.reads(&(5..7)), vec![N, N, M, N, M, N]);
        assert_eq!(model.reads(&(4..5)), vec![N, N, N, M, N, M]);

        // With the gain floor (the AARNN default) every shard's local output
        // stage counts the source layer's spikes.
        let r = runner_from(&json);
        assert!(r.net.aarnn_output_gain_floor_enabled);
        let model = LayerReadModel::from_runner(&r);
        assert_eq!(model.local_output_stage_input, S);
        assert_eq!(model.reads(&(0..1)), vec![N, M, N, N, N, S]);
        assert_eq!(model.reads(&(5..6)), vec![N, N, N, N, M, N]);
        // Graded cells in the source layer drive it by membrane voltage.
        let graded = snapshot_with_layers(
            Features {
                graded: true,
                ..PLAIN
            },
            3,
            ROUTED_LAYERS,
        );
        let model = LayerReadModel::from_runner(&runner_from(&graded));
        assert_eq!(model.local_output_stage_input, M);
        assert_eq!(model.reads(&(0..1)), vec![N, M, N, N, N, M]);
    }

    /// Structural plasticity couples every shard to its copy of every
    /// layer, so the model falls back to delivering every layer.
    #[test]
    fn read_model_falls_back_to_broadcast_with_structural_plasticity() {
        let json = snapshot_with_layers(PLAIN, 3, ROUTED_LAYERS);
        let frozen = LayerReadModel::from_runner(&runner_from(&json));
        assert_eq!(frozen.broadcast_reason, None);
        use RemoteLayerRead::{None as N, SpikesAndMembrane as M};
        for grow in [
            (|r: &mut Runner| r.net.growth_enabled = true) as fn(&mut Runner),
            |r: &mut Runner| r.net.morpho_growth_enabled = true,
        ] {
            let mut r = runner_from(&json);
            grow(&mut r);
            let model = LayerReadModel::from_runner(&r);
            assert!(model.broadcast_reason.is_some(), "{model:?}");
            assert_eq!(model.reads(&(2..3)), vec![M, M, N, M, M, M]);
        }
    }

    /// Per-shard owned state that must not depend on the exchange: the
    /// hidden layers a shard computes (spikes, membranes, plasticity
    /// traces), the output stage it owns, its copy of the brain-wide
    /// neuromodulator and world-model state and the weights onto its cells.
    fn owned_state_differs(a: &LayerShardGroup, b: &LayerShardGroup, weights: bool) -> bool {
        for (i, (x, y)) in a.shards().iter().zip(b.shards()).enumerate() {
            let range = a.ranges()[i].clone();
            let hidden = x.net.num_hidden_layers;
            for l in range.clone().filter(|l| *l < hidden) {
                if x.last_spk_h[l] != y.last_spk_h[l]
                    || x.v_h[l] != y.v_h[l]
                    || x.x_pre_h[l] != y.x_pre_h[l]
                    || x.x_post_h[l] != y.x_post_h[l]
                {
                    return true;
                }
                if weights
                    && (x.w_hh_rec.get(l) != y.w_hh_rec.get(l)
                        || x.w_hh_bwd.get(l) != y.w_hh_bwd.get(l)
                        || l.checked_sub(1)
                            .is_some_and(|p| x.w_hh_fwd.get(p) != y.w_hh_fwd.get(p)))
                {
                    return true;
                }
            }
            if x.owns_output_stage()
                && (x.last_spk_o != y.last_spk_o
                    || x.v_o != y.v_o
                    || (weights && x.w_out != y.w_out))
            {
                return true;
            }
            if weights && range.contains(&x.get_io_layers().0) && x.w_in != y.w_in {
                return true;
            }
            if x.neuromod_dopamine.to_bits() != y.neuromod_dopamine.to_bits()
                || x.neuromod_ach.to_bits() != y.neuromod_ach.to_bits()
                || x.neuromod_serotonin.to_bits() != y.neuromod_serotonin.to_bits()
                || x.neuromod_noradrenaline.to_bits() != y.neuromod_noradrenaline.to_bits()
                || x.modulator_level.to_bits() != y.modulator_level.to_bits()
                || x.world_model_state != y.world_model_state
            {
                return true;
            }
        }
        false
    }

    /// First step at which the owned state of two exchanges differs (`steps`
    /// when only the final weights do), and whether the plasticity under test
    /// changed any weight.
    fn first_owned_difference(
        json: &str,
        mutate: &dyn Fn(&mut Runner),
        shards: usize,
        a: BoundaryExchange,
        b: BoundaryExchange,
        steps: usize,
    ) -> (Option<usize>, bool) {
        let build = |exchange| {
            let probe = runner_from(json);
            let ranges = even_layer_ranges(execution_layer_count(&probe), shards);
            let runners = ranges
                .iter()
                .map(|_| {
                    let mut r = runner_from(json);
                    mutate(&mut r);
                    r
                })
                .collect();
            LayerShardGroup::new(runners, ranges, exchange).expect("valid shards")
        };
        let mut ga = build(a);
        let mut gb = build(b);
        let initial = build(a);
        let mut first = None;
        for step in 0..steps {
            let s = sensory_frame(step);
            ga.step(Some(&s));
            gb.step(Some(&s));
            if first.is_none() && owned_state_differs(&ga, &gb, false) {
                first = Some(step);
            }
        }
        if first.is_none() && owned_state_differs(&ga, &gb, true) {
            first = Some(steps);
        }
        let learned = ga.shards().iter().zip(initial.shards()).any(|(x, y)| {
            x.w_hh_fwd != y.w_hh_fwd || x.w_hh_bwd != y.w_hh_bwd || x.w_hh_rec != y.w_hh_rec
        });
        (first, learned)
    }

    /// Full biology: plasticity, rate homeostasis, graded plasticity, and
    /// each brain-wide reduction the read model knows. Routed delivery must
    /// leave every shard's owned state (including its brain-wide
    /// neuromodulator, world-model and gate state, and the weights onto its
    /// cells) exactly as with every layer delivered. Delivering only the
    /// synaptic boundary must break exactly the brain-wide cases, which
    /// shows each of them is a real read and not a conservative guess.
    #[test]
    fn routed_delivery_keeps_brain_wide_biology_identical() {
        let base = Features {
            graded: true,
            tonic: true,
            ..PLAIN
        };
        let json = snapshot_with_layers(base, 3, ROUTED_LAYERS);
        let plastic = |r: &mut Runner| {
            r.net.aarnn_plasticity_enabled = true;
            r.net.aarnn_plasticity_eta = 0.02;
            r.stdp.eta = 0.02;
            r.net.aarnn_triplet_ltp_gain = 0.0;
            r.net.aarnn_triplet_ltd_gain = 0.0;
        };
        let neuromodulated = |r: &mut Runner| {
            for t in r.net.neuron_types.iter_mut() {
                t.bio_params.neuromodulation_enabled = true;
            }
            r.net.aarnn_bio.neuromodulation_enabled = true;
            r.sync_bio_from_topo();
        };
        type Scenario = (&'static str, Box<dyn Fn(&mut Runner)>, bool);
        let scenarios: Vec<Scenario> = vec![
            (
                "pair plasticity, rate homeostasis",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    r.net.aarnn_rate_homeostasis_gain = 0.5;
                    r.net.aarnn_rate_homeostasis_warmup_ms = 0.0;
                    r.net.aarnn_rate_homeostasis_target_hz = 20.0;
                }),
                false,
            ),
            (
                "graded plasticity",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    r.net.aarnn_graded_plasticity_enabled = true;
                }),
                false,
            ),
            (
                "triplet plasticity",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    r.net.aarnn_triplet_ltp_gain = 0.25;
                    r.net.aarnn_triplet_ltd_gain = 0.15;
                }),
                true,
            ),
            (
                "triplet plasticity with graded traces",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    r.net.aarnn_graded_plasticity_enabled = true;
                    r.net.aarnn_triplet_ltp_gain = 0.25;
                    r.net.aarnn_triplet_ltd_gain = 0.15;
                }),
                true,
            ),
            (
                "hidden-rate neuromodulator signal",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    neuromodulated(r);
                    r.net.aarnn_neuromod_dopamine_signal =
                        crate::config::NeuromodSignal::HiddenSpikes;
                    r.net.aarnn_neuromod_ach_signal = crate::config::NeuromodSignal::HiddenSpikes;
                    r.net.aarnn_neuromod_error_gain = 1.0;
                    r.net.aarnn_neuromod_activity_gain = 1.0;
                }),
                true,
            ),
            (
                "environmental drive from a dopaminergic cell",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    neuromodulated(r);
                    r.net.aarnn_neuromod_env_enabled = true;
                    // A tonically spiking cell (graded cells never spike).
                    r.topo.layers[2][2].region_name = Some("VTA dopamine".into());
                }),
                true,
            ),
            (
                "volume transmission from a neuromodulatory cell",
                Box::new(move |r: &mut Runner| {
                    // A tonically spiking source (only active cells release).
                    let mut t = r.net.neuron_types[2].clone();
                    t.name = "TonicNeuromod".into();
                    r.net.neuron_types.push(t);
                    r.topo.layers[3][2].type_name = Some("TonicNeuromod".into());
                    neuromodulated(r);
                    r.net.volume_transmission_enabled = true;
                    r.net.volume_transmission_radius = 2.0;
                    r.net.volume_transmission_strength = 0.5;
                }),
                true,
            ),
            (
                "world model",
                Box::new(move |r: &mut Runner| {
                    r.net.world_model_enabled = true;
                    r.net.world_model_dim = 4;
                    // With homeostasis the world model reads rate EMAs,
                    // which remote admission never updates (so no exchange
                    // reaches it); without, it reads every layer's spikes.
                    r.net.aarnn_bio.homeostasis_gain = 0.0;
                    for t in r.net.neuron_types.iter_mut() {
                        t.bio_params.homeostasis_gain = 0.0;
                    }
                    r.sync_bio_from_topo();
                }),
                true,
            ),
            (
                "modulatory-cell plasticity gate",
                Box::new(move |r: &mut Runner| {
                    plastic(r);
                    let mut hidden = vec![Vec::new(); ROUTED_LAYERS];
                    // A tonically spiking cell (graded cells only count
                    // with graded plasticity).
                    hidden[4] = vec![false, false, true];
                    r.net.aarnn_modulatory_cells = crate::config::PlasticCellMask {
                        enabled: true,
                        hidden,
                        ..Default::default()
                    };
                }),
                true,
            ),
        ];
        let mut report = Vec::new();
        for (name, mutate, brain_wide) in &scenarios {
            let mut probe = runner_from(&json);
            mutate(&mut probe);
            let model = LayerReadModel::from_runner(&probe);
            assert_eq!(
                model.has_brain_wide_reads(),
                *brain_wide,
                "{name}: read model {model:?}"
            );
            for shards in [3usize, ROUTED_LAYERS] {
                let (routed, learned) = first_owned_difference(
                    &json,
                    mutate.as_ref(),
                    shards,
                    BoundaryExchange::Staged,
                    BoundaryExchange::Routed,
                    200,
                );
                assert_eq!(
                    routed, None,
                    "{name}, {shards} shards: routed delivery changed owned state"
                );
                let (synaptic, _) = first_owned_difference(
                    &json,
                    mutate.as_ref(),
                    shards,
                    BoundaryExchange::Staged,
                    BoundaryExchange::SynapticOnly,
                    200,
                );
                report.push(format!(
                    "{name} x{shards}: learned={learned} synaptic-only first difference={synaptic:?} reasons={:?}",
                    model.brain_wide_reasons
                ));
                if *brain_wide {
                    assert!(
                        synaptic.is_some(),
                        "{name}, {shards} shards: the brain-wide read is not needed"
                    );
                }
            }
        }
        eprintln!("brain-wide reads:\n  {}", report.join("\n  "));
    }

    /// Quantify the transport before staged admission (spikes overwritten,
    /// no voltages/history/output state) against single-node execution.
    /// Graded release cannot cross that boundary, so those networks diverge.
    #[test]
    fn legacy_spike_overwrite_loses_graded_boundary_state() {
        let mut report = Vec::new();
        for (name, f) in CASES {
            for shards in [2usize, 3] {
                let d = compare(f, 3, shards, BoundaryExchange::LegacySpikeOverwrite, 200);
                report.push(format!(
                    "{name} x{shards}: exact={} first_mismatch={:?} hidden_mismatch_steps={} output_mismatch_steps={} max|dv|={:.3e} max|dv_o|={:.3e}",
                    d.exact(),
                    d.first_spike_mismatch,
                    d.spike_mismatches,
                    d.output_mismatches,
                    d.max_v_error,
                    d.max_v_o_error
                ));
                if f.graded {
                    assert!(!d.exact(), "{name}: graded boundary unexpectedly exact");
                }
            }
        }
        eprintln!("legacy boundary exchange:\n  {}", report.join("\n  "));
    }

    #[test]
    fn staged_output_code_matches_single_node() {
        let f = Features {
            graded: true,
            graded_output: true,
            ..PLAIN
        };
        let json = snapshot(f, 3);
        let single = runner_from(&json);
        assert_eq!(single.output_code(), Some("pulse_density"));
        let ranges = even_layer_ranges(LAYERS, 2);
        let runners = ranges.iter().map(|_| runner_from(&json)).collect();
        let group = LayerShardGroup::new(runners, ranges, BoundaryExchange::Staged).unwrap();
        for shard in group.shards() {
            assert_eq!(shard.output_code(), Some("pulse_density"));
        }
        assert!(group.output_runner().owns_output_stage());
    }

    #[test]
    fn even_ranges_are_contiguous() {
        assert_eq!(even_layer_ranges(4, 3), vec![0..2, 2..3, 3..4]);
        assert_eq!(even_layer_ranges(1, 3), vec![0..1]);
        assert_eq!(even_layer_ranges(5, 5).len(), 5);
    }

    #[test]
    fn membrane_wire_round_trip() {
        let v = [-70.0, -55.25, f64::MIN_POSITIVE, 12.5];
        assert_eq!(decode_membrane_v(&encode_membrane_v(&v), 4).unwrap(), v);
        assert!(decode_membrane_v(&encode_membrane_v(&v), 3).is_none());
        assert!(decode_membrane_v(&[], 0).is_none());
    }

    #[test]
    fn lockstep_rule_orders_upstream_and_downstream() {
        let steps = |table: &'static [(usize, i64)]| {
            move |layer: usize| table.iter().find(|(l, _)| *l == layer).map(|(_, s)| *s)
        };
        // Middle shard owning layer 1 of 0..3, about to run tick 5.
        let range = 1..2;
        assert!(!lockstep_boundary_ready(
            &range,
            3,
            5,
            0,
            steps(&[(0, 5), (2, 5)])
        ));
        assert!(lockstep_boundary_ready(
            &range,
            3,
            5,
            0,
            steps(&[(0, 6), (2, 5)])
        ));
        assert!(!lockstep_boundary_ready(
            &range,
            3,
            5,
            0,
            steps(&[(0, 6), (2, 4)])
        ));
        // At the shared origin a downstream layer needs nothing yet.
        assert!(lockstep_boundary_ready(&range, 3, 0, 0, steps(&[(0, 1)])));
        assert!(!lockstep_boundary_ready(&range, 3, 0, 0, steps(&[])));
        // The first shard only waits on downstream layers.
        assert!(lockstep_boundary_ready(&(0..1), 3, 0, 0, steps(&[])));
        assert!(!lockstep_boundary_ready(&(0..1), 3, 1, 0, steps(&[(2, 1)])));
        assert!(lockstep_boundary_ready(
            &(0..1),
            3,
            1,
            0,
            steps(&[(1, 1), (2, 1)])
        ));
    }
}
