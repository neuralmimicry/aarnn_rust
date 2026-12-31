// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Spikes that cross a one-to-one relay, and inhibition of the release (not
//! of the spike) at afferent terminals. Both are opt-in per cell type; a
//! network that sets neither runs exactly as without this module.
//!
//! An imported connectome represents two one-to-one links as a synapse onto
//! a second integrating cell: a sensory channel onto the afferent's own cell
//! (`w_in`), and a motor neuron onto its effector unit (`w_out`). In the
//! animal neither is an integrating synapse. The channel and the afferent
//! are one cell, and a leg motor neuron's spike evokes a junction potential
//! in its fibres each time. Run as synapses they lose spikes: the second
//! cell adapts, and the motor neuron's release depresses.
//! `AarnnBioParams::spike_relay` makes the receiving cell fire once for
//! every spike of its source.
//!
//! An afferent's inputs in the central nervous system sit on its axon
//! terminals. Primary afferent depolarisation there shunts the terminal and
//! lowers the transmitter released per spike; it does not stop spikes made
//! at the receptor. `AarnnBioParams::presynaptic_inhibition_max` takes the
//! inhibitory channel off the cell's membrane and applies it to its release.

use super::*;
use crate::aarnn::dynamics::SynapticChannels;

/// Accumulated share at which a relay fires: 1, less the rounding of a sum
/// of shares.
const RELAY_FIRES_AT: f64 = 1.0 - 1.0e-9;

/// A channel weaker than this fraction of an afferent's strongest channel is
/// not its receptor: a synapse grown onto the cell starts at about 1e-5 of
/// the link's weight.
const MIN_CHANNEL_FRACTION: f64 = 0.01;

/// Advance a relay cell's accumulator by `share`, the spikes its sources
/// deliver in this step: `(fires, new phase)`.
#[inline]
fn relay_step(phase: f64, share: f64) -> (bool, f64) {
    let x = phase + share;
    if x >= RELAY_FIRES_AT {
        (true, (x - 1.0).max(0.0))
    } else {
        (false, x)
    }
}

impl Runner {
    /// Whether any cell type (or the network default) is a spike relay.
    pub(super) fn spike_relay_configured(&self) -> bool {
        self.net.aarnn_bio.spike_relay
            || self
                .net
                .neuron_types
                .iter()
                .any(|t| t.bio_params.spike_relay)
    }

    /// Whether any cell type (or the network default) takes its inhibitory
    /// input at its terminals.
    pub(super) fn presynaptic_inhibition_configured(&self) -> bool {
        self.net.aarnn_bio.presynaptic_inhibition_max.is_some()
            || self
                .net
                .neuron_types
                .iter()
                .any(|t| t.bio_params.presynaptic_inhibition_max.is_some())
    }

    /// Whether the relay stage runs: the AARNN model with a relay type.
    fn spike_relay_runs(&self) -> bool {
        matches!(self.neuron_model, NeuronModel::Aarnn) && self.spike_relay_configured()
    }

    /// Replace the spikes of the relay cells of hidden layer 0 (the sensory
    /// ingress layer): each fires when its sensory channel fired in this
    /// step. A cell fed by several channels fires at the mean of their rates
    /// weighted by `w_in` (its receptor is not resolved between them): the
    /// weight share that spiked is accumulated, and the cell fires each time
    /// the sum reaches 1. A synapse grown beside the link is not a channel
    /// of the receptor ([`MIN_CHANNEL_FRACTION`]) and takes none of its
    /// spikes. A flagged cell without a channel is not a relay
    /// and keeps its own transition. The membrane of a relay still
    /// integrates (it is read by nothing that sets its spikes).
    pub(super) fn finish_relay_hidden(
        &mut self,
        sensory: &[i8],
        mut spikes: Array1<i8>,
    ) -> Array1<i8> {
        if !self.spike_relay_runs() {
            self.relay_phase_h.clear();
            return spikes;
        }
        let rows = self.neuron_shard_rows(spikes.len());
        let row0 = self.shard_row_offset(0);
        let old = std::mem::take(&mut self.relay_phase_h);
        let mut old = old.into_iter().peekable();
        let mut phases = Vec::new();
        for j in rows {
            if !self.hidden_bio_params(0, j).spike_relay {
                continue;
            }
            let jw = j - row0;
            let strongest = self
                .sensory_pre(jw, sensory.len())
                .map(|i| self.in_weight(jw, i))
                .fold(0.0, f64::max);
            let (mut total, mut fired) = (0.0, 0.0);
            for i in self.sensory_pre(jw, sensory.len()) {
                let w = self.in_weight(jw, i);
                if w > 0.0 && w >= MIN_CHANNEL_FRACTION * strongest {
                    total += w;
                    if sensory[i] != 0 {
                        fired += w;
                    }
                }
            }
            if total <= 0.0 {
                continue;
            }
            while old.next_if(|&(c, _)| c < j).is_some() {}
            let phase = old.next_if(|&(c, _)| c == j).map_or(0.0, |(_, x)| x);
            let (fires, phase) = relay_step(phase, fired / total);
            spikes[j] = i8::from(fires);
            if phase > 0.0 {
                phases.push((j, phase));
            }
        }
        self.relay_phase_h = phases;
        spikes
    }

    /// [`Self::finish_relay_hidden`] for the output cells: each relay unit
    /// fires when its motor neuron (`w_out`, read from hidden layer `out_l`)
    /// fired in this step, whatever that neuron's short-term plasticity.
    ///
    /// A second motor neuron on the unit (polyneuronal innervation, or a
    /// synapse grown onto it) adds its spikes, each counted as its weight
    /// over the strongest one's; it never takes spikes of the first away.
    pub(super) fn finish_relay_output(
        &mut self,
        out_l: usize,
        mut spikes: Array1<i8>,
    ) -> Array1<i8> {
        if !self.spike_relay_runs() {
            self.relay_phase_o.clear();
            return spikes;
        }
        let rows = self.neuron_shard_output_rows(spikes.len());
        let row0 = self.shard_output_row_offset();
        let old = std::mem::take(&mut self.relay_phase_o);
        let mut old = old.into_iter().peekable();
        let mut phases = Vec::new();
        for k in rows {
            if !self.output_bio_params(k).spike_relay {
                continue;
            }
            let Some(source) = self.last_spk_h.get(out_l) else {
                continue;
            };
            let kw = k - row0;
            let (mut strongest, mut fired) = (0.0f64, 0.0);
            for j in self.output_pre(kw, source.len()) {
                let w = self.out_weight(kw, j);
                if w > 0.0 {
                    strongest = strongest.max(w);
                    if source[j] != 0 {
                        fired += w;
                    }
                }
            }
            if strongest <= 0.0 {
                continue;
            }
            while old.next_if(|&(c, _)| c < k).is_some() {}
            let phase = old.next_if(|&(c, _)| c == k).map_or(0.0, |(_, x)| x);
            let (fires, phase) = relay_step(phase, fired / strongest);
            spikes[k] = i8::from(fires);
            if phase > 0.0 {
                phases.push((k, phase));
            }
        }
        self.relay_phase_o = phases;
        spikes
    }

    /// Take the inhibitory channel off the membrane of the cells whose
    /// inhibitory input sits on their terminals
    /// (`AarnnBioParams::presynaptic_inhibition_max`). Its state
    /// (`syn_gaba_h`) stays, and scales their release
    /// ([`Self::presynaptic_release_factor`]).
    pub(super) fn move_inhibition_to_release(&self, layer: usize, syn: &mut [SynapticChannels]) {
        if !matches!(self.neuron_model, NeuronModel::Aarnn)
            || !self.presynaptic_inhibition_configured()
        {
            return;
        }
        for (j, c) in syn.iter_mut().enumerate() {
            if self
                .hidden_bio_params(layer, j)
                .presynaptic_inhibition_max
                .is_some()
            {
                c.inh = 0.0;
            }
        }
    }

    /// Release per spike of hidden cell `j` under the inhibition of its own
    /// terminals, as a fraction of its release without it: `1 - m g / (g +
    /// g_rest)`, with `g` the cell's inhibitory conductance, `g_rest` its
    /// preset's input conductance at rest and `m`
    /// `AarnnBioParams::presynaptic_inhibition_max`. Never below `1 - m`; 1
    /// for a cell of a type without the key.
    pub fn presynaptic_release_factor(&self, layer: usize, j: usize) -> f64 {
        let bio = self.hidden_bio_params(layer, j);
        let Some(max) = bio.presynaptic_inhibition_max else {
            return 1.0;
        };
        let dt = self.lif.dt;
        let state = self
            .syn_gaba_h
            .get(layer)
            .and_then(|s| s.get(j))
            .copied()
            .unwrap_or(0.0);
        let drive = SynapticDriveParams::from_bio(bio, Self::get_decays_static(dt, bio));
        let channel = SynapticChannels {
            inh: state * drive.synaptic_gain * drive.neuromod_excitability_gain,
            ..SynapticChannels::default()
        };
        let params = crate::aarnn::dynamics::izh_params_for(bio, dt);
        let (g, _) = crate::neuron_kernels::izh_synaptic_conductance(channel, params);
        let rest = crate::neuron_kernels::izh_resting_conductance(params);
        if g > 0.0 {
            1.0 - max * g / (g + rest)
        } else {
            1.0
        }
    }

    /// Why this runner's spike relays cannot run as configured, if they
    /// cannot. A relay reads its source's spikes of the same step, so it is
    /// refused on a network with axonal delays or morphology routes; its
    /// channels must excite, and a hidden relay must be in the sensory
    /// ingress layer 0.
    pub(super) fn spike_relay_refusal(&self) -> Option<String> {
        if !self.spike_relay_configured() {
            return None;
        }
        if self.net.use_morphology || self.net.use_aarnn_delays {
            return Some(
                "spike_relay is set on a network with axonal delays (use_morphology or \
                 use_aarnn_delays): the relay carries a spike within the step and would drop \
                 the delay"
                    .to_string(),
            );
        }
        let (in_l, out_l) = self.get_io_layers();
        for (layer, v) in self.v_h.iter().enumerate() {
            for j in 0..v.len() {
                let bio = self.hidden_bio_params(layer, j);
                if !bio.spike_relay {
                    continue;
                }
                if bio.graded_enabled {
                    return Some(format!(
                        "spike_relay is set on graded (non-spiking) hidden cell {layer}/{j}"
                    ));
                }
                if layer != 0 || in_l != 0 {
                    return Some(format!(
                        "spike_relay is set on hidden cell {layer}/{j}: a hidden relay carries \
                         a sensory channel, so it must be in layer 0 and layer 0 the sensory \
                         ingress layer (it is {in_l})"
                    ));
                }
            }
        }
        for j in self.neuron_shard_rows(self.v_h.first().map_or(0, |v| v.len())) {
            if !self.hidden_bio_params(0, j).spike_relay {
                continue;
            }
            let jw = j - self.shard_row_offset(0);
            if let Some(i) = self
                .sensory_pre(jw, self.net.num_sensory_neurons)
                .find(|&i| self.in_weight(jw, i) < 0.0)
            {
                return Some(format!(
                    "spike_relay is set on hidden cell 0/{j}, whose sensory channel {i} inhibits"
                ));
            }
        }
        let sources = self.v_h.get(out_l).map_or(0, |v| v.len());
        for k in self.neuron_shard_output_rows(self.net.num_output_neurons) {
            let bio = self.output_bio_params(k);
            if !bio.spike_relay {
                continue;
            }
            if bio.graded_enabled {
                return Some(format!(
                    "spike_relay is set on graded (non-spiking) output cell {k}"
                ));
            }
            let kw = k - self.shard_output_row_offset();
            if let Some(j) = self
                .output_pre(kw, sources)
                .find(|&j| self.out_weight(kw, j) < 0.0)
            {
                return Some(format!(
                    "spike_relay is set on output cell {k}, which hidden cell {j} inhibits"
                ));
            }
        }
        None
    }

    /// Why inhibition of release cannot run as configured, if it cannot: a
    /// bound outside `[0, 1)`, a graded type, an output or sensory cell, or
    /// a network without a separate inhibitory channel or without
    /// short-term plasticity (the stage that holds each spike's release).
    pub(super) fn presynaptic_inhibition_refusal(&self) -> Option<String> {
        if !self.presynaptic_inhibition_configured() {
            return None;
        }
        let types = std::iter::once(("aarnn_bio (network default)", &self.net.aarnn_bio)).chain(
            self.net
                .neuron_types
                .iter()
                .map(|t| (t.name.as_str(), &t.bio_params)),
        );
        for (name, bio) in types {
            let Some(max) = bio.presynaptic_inhibition_max else {
                continue;
            };
            if !(0.0..1.0).contains(&max) {
                return Some(format!(
                    "type `{name}`: presynaptic_inhibition_max {max} is not in [0, 1): \
                     inhibition of the terminals lowers a spike's release and never blocks it"
                ));
            }
            if bio.graded_enabled {
                return Some(format!(
                    "type `{name}`: presynaptic_inhibition_max is set on a graded \
                     (non-spiking) type"
                ));
            }
        }
        if !self.synaptic_split() {
            return Some(
                "presynaptic_inhibition_max needs a separate inhibitory channel \
                 (aarnn_synaptic_integration = separate)"
                    .to_string(),
            );
        }
        if self.net.aarnn_layer_depth == 0 || !self.net.aarnn_bio.stp_enabled {
            return Some(
                "presynaptic_inhibition_max needs short-term plasticity (depth 1 or more and \
                 stp_enabled): it scales the release of each spike"
                    .to_string(),
            );
        }
        if let Some(k) = (0..self.net.num_output_neurons).find(|&k| {
            self.output_bio_params(k)
                .presynaptic_inhibition_max
                .is_some()
        }) {
            return Some(format!(
                "presynaptic_inhibition_max is set on output cell {k}, which releases onto \
                 nothing"
            ));
        }
        #[cfg(feature = "growth3d")]
        if let Some(i) = self
            .bio_s
            .iter()
            .position(|b| b.presynaptic_inhibition_max.is_some())
        {
            return Some(format!(
                "presynaptic_inhibition_max is set on sensory channel {i}, which has no \
                 synaptic input"
            ));
        }
        None
    }

    /// What the relays and the inhibition of release cover, for the import
    /// log: hidden relays with a channel, output relays with a source, and
    /// hidden cells whose terminals are inhibited.
    pub(super) fn spike_relay_counts(&self) -> (usize, usize, usize) {
        let (_, out_l) = self.get_io_layers();
        let relays = self.spike_relay_configured();
        let hidden = if relays {
            self.neuron_shard_rows(self.v_h.first().map_or(0, |v| v.len()))
                .filter(|&j| {
                    let jw = j - self.shard_row_offset(0);
                    self.hidden_bio_params(0, j).spike_relay
                        && self
                            .sensory_pre(jw, self.net.num_sensory_neurons)
                            .any(|i| self.in_weight(jw, i) > 0.0)
                })
                .count()
        } else {
            0
        };
        let sources = self.v_h.get(out_l).map_or(0, |v| v.len());
        let output = if relays {
            self.neuron_shard_output_rows(self.net.num_output_neurons)
                .filter(|&k| {
                    let kw = k - self.shard_output_row_offset();
                    self.output_bio_params(k).spike_relay
                        && self
                            .output_pre(kw, sources)
                            .any(|j| self.out_weight(kw, j) > 0.0)
                })
                .count()
        } else {
            0
        };
        let inhibited = if self.presynaptic_inhibition_configured() {
            self.v_h
                .iter()
                .enumerate()
                .map(|(layer, v)| {
                    (0..v.len())
                        .filter(|&j| {
                            self.hidden_bio_params(layer, j)
                                .presynaptic_inhibition_max
                                .is_some()
                        })
                        .count()
                })
                .sum()
        } else {
            0
        };
        (hidden, output, inhibited)
    }

    /// The relay accumulator of a removed hidden cell goes; later cells move
    /// down one.
    #[cfg(feature = "growth3d")]
    pub(super) fn relay_phase_remove_cell(&mut self, layer: usize, j: usize) {
        if layer != 0 {
            return;
        }
        self.relay_phase_h.retain(|&(c, _)| c != j);
        for (c, _) in self.relay_phase_h.iter_mut() {
            if *c > j {
                *c -= 1;
            }
        }
    }
}
