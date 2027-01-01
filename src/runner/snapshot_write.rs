// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Snapshot JSON written straight to its destination.
//!
//! [`Runner::write_network_json`] serialises the runner's own state through
//! a [`SnapshotView`] of references: no copy of the state ([`Runner::snapshot`]
//! clones the morphology and the weights, 276-288 bytes per synapse) and no
//! text in memory (a complete fly connectome's morphology alone is 22-42 GiB
//! of pretty JSON). The bytes are those of `Runner::snapshot()` serialised
//! by `serde_json`, pretty or compact: every view field writes what the
//! owned field it stands for writes, in the same order, under the same
//! `skip_serializing_if` rules (pinned by the tests in
//! `snapshot_write_tests.rs`).
//!
//! What the view still computes: the presence counters with their pending
//! steps (`effective_presence_counters`, CSR for a sparse matrix: 8 bytes a
//! synapse) and the electrical-synapse matrices rebuilt from their routes;
//! both are derived state that the runner does not hold in snapshot form.

use super::*;
use crate::aarnn::sparse::SparseRows;
use serde::ser::{SerializeStruct, Serializer};
use std::io::Write;

/// How a snapshot's JSON is laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapshotJsonStyle {
    /// `serde_json::to_writer_pretty`: what `export_network_json` and the
    /// saved network files have always used.
    #[default]
    Pretty,
    /// `serde_json::to_writer`: several times fewer bytes for the same
    /// value (central owner backups ask for it).
    Compact,
}

impl SnapshotJsonStyle {
    /// [`Self::Compact`] when `compact`, else [`Self::Pretty`].
    pub fn compact_if(compact: bool) -> Self {
        if compact { Self::Compact } else { Self::Pretty }
    }
}

/// Write `value` as JSON in `style` into `out` (unbuffered: give a
/// buffered writer).
pub fn write_json_value<W: Write, T: Serialize + ?Sized>(
    out: W,
    value: &T,
    style: SnapshotJsonStyle,
) -> serde_json::Result<()> {
    match style {
        SnapshotJsonStyle::Pretty => serde_json::to_writer_pretty(out, value),
        SnapshotJsonStyle::Compact => serde_json::to_writer(out, value),
    }
}

/// Write an owned (captured) snapshot as JSON in `style` into `out`: the
/// bytes `serde_json::to_string_pretty` (or `to_string`) gives, without
/// the text in memory.
pub fn write_snapshot_json<W: Write>(
    out: W,
    snapshot: &Snapshot,
    style: SnapshotJsonStyle,
) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::with_capacity(SNAPSHOT_WRITE_BUFFER, out);
    write_json_value(&mut out, snapshot, style)?;
    out.flush()
}

/// [`write_snapshot_json`] to `path`, atomically
/// ([`crate::shared_fs::atomic_write_streamed`]). Returns the bytes written.
pub fn write_snapshot_file(
    path: &std::path::Path,
    snapshot: &Snapshot,
    style: SnapshotJsonStyle,
) -> anyhow::Result<u64> {
    crate::shared_fs::atomic_write_streamed(path, |out| {
        write_json_value(out, snapshot, style)?;
        Ok(())
    })
}

/// Buffer between the serialiser and the destination.
pub(crate) const SNAPSHOT_WRITE_BUFFER: usize = 1 << 20;

impl Runner {
    /// The snapshot of the current state as JSON in `style`, written into
    /// `out` as it is serialised: byte for byte what
    /// `serde_json::to_string_pretty(&self.snapshot())` (or `to_string`)
    /// gives, without copying the state or holding the text. `out` is
    /// buffered here and flushed at the end.
    pub fn write_network_json<W: Write>(
        &self,
        out: W,
        style: SnapshotJsonStyle,
    ) -> anyhow::Result<()> {
        let mut out = std::io::BufWriter::with_capacity(SNAPSHOT_WRITE_BUFFER, out);
        write_json_value(&mut out, &self.snapshot_view(), style)?;
        out.flush()?;
        Ok(())
    }

    /// [`Runner::write_network_json`] to `path`, atomically: a temporary
    /// file in the same directory, flushed and fsynced, then renamed over
    /// `path` (and the directory fsynced), so a crash or an error never
    /// leaves a truncated snapshot there. Returns the bytes written.
    pub fn export_network_to_path(
        &self,
        path: &std::path::Path,
        style: SnapshotJsonStyle,
    ) -> anyhow::Result<u64> {
        let view = self.snapshot_view();
        crate::shared_fs::atomic_write_streamed(path, |out| {
            write_json_value(out, &view, style)?;
            Ok(())
        })
    }

    /// Import the snapshot file at `path`, read through a buffered reader
    /// (the metadata pass, then the streaming decode), never into one
    /// string: [`Runner::import_network_reader`].
    pub fn import_network_file(&mut self, path: &std::path::Path) -> anyhow::Result<()> {
        self.import_network_file_with(path, &ImportControl::default())
    }

    /// [`Runner::import_network_file`] with progress and cancellation.
    pub fn import_network_file_with(
        &mut self,
        path: &std::path::Path,
        control: &ImportControl,
    ) -> anyhow::Result<()> {
        let file = std::fs::File::open(path)
            .map_err(|e| anyhow::anyhow!("cannot open snapshot {}: {e}", path.display()))?;
        let mut reader = std::io::BufReader::with_capacity(SNAPSHOT_WRITE_BUFFER, file);
        self.import_network_reader_with(&mut reader, control)
    }

    /// The state as a [`SnapshotView`]: what [`Runner::snapshot`] copies,
    /// borrowed.
    pub(crate) fn snapshot_view(&self) -> SnapshotView<'_> {
        let presence = self.snapshot_presence();
        let (w_gap, w_gap_sparse) = self.gap_layers_for_snapshot(GAP_DENSE_MAX_CELLS);
        let mut view = SnapshotView {
            net: &self.net,
            t: self.t,
            t_ms: self.t_ms,
            rng_seed: Some(self.rng.get_seed()),
            reset_lineage_ms: self.reset_lineage_ms,
            #[cfg(feature = "growth3d")]
            topo: Some(&self.topo),
            #[cfg(feature = "growth3d")]
            procedural_reconstruction: self.procedural_reconstruction.as_ref(),
            #[cfg(feature = "growth3d")]
            procedural_reconstruction_error: self.procedural_reconstruction_error.as_deref(),
            #[cfg(feature = "growth3d")]
            procedural_reconstruction_budget: self.procedural_reconstruction_budget,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            skull_membrane: if self.net.use_morphology {
                self.morph.skull_membrane
            } else {
                None
            },
            w_in: match &self.sparse_in {
                Some(m) => MatrixView::Sparse(m),
                None => MatrixView::Dense(&self.w_in),
            },
            w_hh_fwd: self.w_hh_fwd.iter().map(MatrixView::Dense).collect(),
            w_hh_bwd: self.w_hh_bwd.iter().map(MatrixView::Dense).collect(),
            w_hh_rec: (0..self.w_hh_rec.len())
                .map(|l| match self.rec_sparse(l) {
                    Some(m) => MatrixView::Sparse(m),
                    None => MatrixView::Dense(&self.w_hh_rec[l]),
                })
                .collect(),
            w_out: match &self.sparse_out {
                Some(m) => MatrixView::Sparse(m),
                None => MatrixView::Dense(&self.w_out),
            },
            w_gap,
            w_gap_out: self.gap_out_matrices_for_snapshot(),
            w_gap_sparse,
            p_in: Some(presence.p_in),
            p_fwd: Some(presence.p_fwd),
            p_bwd: Some(presence.p_bwd),
            p_rec: Some(presence.p_rec),
            p_out: Some(presence.p_out),
            layer_range: self.layer_range.as_ref().map(|r| (r.start, r.end)),
            runtime_state: Some(self.snapshot_runtime_state_view()),
            connectome_labels: self.connectome_labels.as_ref(),
            format_version: 0,
            present_synapses: None,
        };
        view.format_version = view.format();
        view.present_synapses = Some(view.present_synapses_counted());
        view
    }

    /// [`Runner::snapshot_runtime_state`], borrowed.
    fn snapshot_runtime_state_view(&self) -> SnapshotRuntimeStateView<'_> {
        SnapshotRuntimeStateView {
            v_h: Layers(&self.v_h),
            u_h: self.u_h.as_deref().map(Layers),
            v_o: Seq(&self.v_o),
            u_o: self.u_o.as_ref().map(Seq),
            refr_h: self.refr_h.as_deref().map(Layers),
            refr_o: self.refr_o.as_ref().map(Seq),
            izh_refr_h: self.izh_refr_h.as_deref().map(Layers),
            izh_refr_o: self.izh_refr_o.as_ref().map(Seq),
            syn_ampa_h: Layers(&self.syn_ampa_h),
            syn_nmda_h: Layers(&self.syn_nmda_h),
            syn_gaba_h: Layers(&self.syn_gaba_h),
            syn_ampa_o: Seq(&self.syn_ampa_o),
            syn_nmda_o: Seq(&self.syn_nmda_o),
            syn_gaba_o: Seq(&self.syn_gaba_o),
            thr_offset_h: Layers(&self.thr_offset_h),
            thr_offset_o: Seq(&self.thr_offset_o),
            rate_ema_h: Layers(&self.rate_ema_h),
            rate_ema_o: Seq(&self.rate_ema_o),
            rate_homeostat: Some(&self.rate_homeostat),
            modulator_level: self.modulator_level,
            stp_u_s: Seq(&self.stp_u_s),
            stp_x_s: Seq(&self.stp_x_s),
            stp_u_h: Layers(&self.stp_u_h),
            stp_x_h: Layers(&self.stp_x_h),
            dend_ca_h: Layers(&self.dend_ca_h),
            dend_plateau_h: Layers(&self.dend_plateau_h),
            neurite_i_h: (!self.neurite_i_h.iter().all(Vec::is_empty))
                .then_some(&self.neurite_i_h[..]),
            relay_phase_h: &self.relay_phase_h,
            relay_phase_o: &self.relay_phase_o,
            x_pre_in: Seq(&self.x_pre_in),
            pred_s: Seq(&self.pred_s),
            x_post_h: Layers(&self.x_post_h),
            x_pre_h: Layers(&self.x_pre_h),
            x_post_o: Seq(&self.x_post_o),
            last_spk_h: Layers(&self.last_spk_h),
            last_spk_o: Seq(&self.last_spk_o),
            spk_hist_o: Frames(&self.spk_hist_o),
            theta_phase: self.theta_phase,
            thalamic_gate_phase: self.thalamic_gate_phase,
            neuromod_dopamine: self.neuromod_dopamine,
            neuromod_ach: self.neuromod_ach,
            neuromod_serotonin: self.neuromod_serotonin,
            neuromod_noradrenaline: Some(self.neuromod_noradrenaline),
            resonance_level: self.resonance_level,
            external_reward: self.external_reward,
            ambient_field_drive: self.ambient_field_drive,
            layer_rhythms: &self.layer_rhythms,
            perceptual_field_drive: self.perceptual_field_drive,
            perceptual_mean_error: self.perceptual_mean_error,
            sleep_active: self.sleep_active,
            world_model_state: &self.world_model_state,
            world_model_proj: self.world_model_proj.as_ref().map(MatrixView::Dense),
            world_model_input_dim: self.world_model_input_dim,
            world_model_prev_state: &self.world_model_prev_state,
            feedback_enabled: self.feedback_enabled,
            feedback_map: &self.feedback_map,
            #[cfg(feature = "growth3d")]
            rate_h: Layers(&self.rate_h),
            #[cfg(feature = "growth3d")]
            since_growth_ms: Layers(&self.since_growth_ms),
            #[cfg(feature = "growth3d")]
            since_last_bouton_ms: Layers(&self.since_last_bouton_ms),
            #[cfg(feature = "growth3d")]
            growth_queue: &self.growth_queue,
            #[cfg(feature = "growth3d")]
            last_global_growth_ms: self.last_global_growth_ms,
            #[cfg(feature = "growth3d")]
            growth_accumulated_dt: self.growth_accumulated_dt,
            #[cfg(feature = "growth3d")]
            last_sensory_formation_ms: self.last_sensory_formation_ms,
            #[cfg(feature = "growth3d")]
            last_output_formation_ms: self.last_output_formation_ms,
            #[cfg(feature = "growth3d")]
            pruning_accumulated_dt: self.pruning_accumulated_dt,
            #[cfg(feature = "growth3d")]
            early_cell_next_id: self.early_cell_next_id,
            #[cfg(feature = "growth3d")]
            target_num_sensory: self.target_num_sensory,
            #[cfg(feature = "growth3d")]
            target_num_output: self.target_num_output,
            #[cfg(feature = "growth3d")]
            spawn_energy_depletion_zones: &self.spawn_energy_depletion_zones,
            #[cfg(feature = "growth3d")]
            biological_neuron_ids: &self.biological_neuron_ids,
            #[cfg(feature = "growth3d")]
            biological_ownership: self.biological_ownership.as_ref(),
            #[cfg(feature = "growth3d")]
            biological_growth_space: self.biological_growth_space.as_ref(),
            #[cfg(feature = "growth3d")]
            biological_pressure_samples: &self.biological_pressure_samples,
            spk_hist_h: FrameLayers(&self.spk_hist_h),
            spk_hist_s: Frames(&self.spk_hist_s),
            hist_len: self.hist_len,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morph: Some(&self.morph),
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_ax_len: &self.syn_ax_len,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_den_len: &self.syn_den_len,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_path_len_scale: self.syn_path_len_scale,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_myelin: &self.syn_myelin,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morph_format: MORPH_SNAPSHOT_FORMAT,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            myelin_onset_done: self.myelin_onset_done,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_ax_steps: Steps(&self.syn_ax_steps),
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            bouton_latency_steps: self.bouton_latency_steps,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            bouton_jitter_steps: self.bouton_jitter_steps,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_accumulated_dt: self.morpho_accumulated_dt,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            metabolic_accumulated_dt: self.metabolic_accumulated_dt,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_async_seq: self.morpho_async_seq,
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_evolve: self.morpho_evolve.for_snapshot(),
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            released_events: &self.released_events,
            #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_h0: self.last_i_h0.as_ref().map(Seq),
            #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_f: Layers(&self.last_i_f),
            #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_o: self.last_i_o.as_ref().map(Seq),
        }
    }
}

// ------------------------------------------------------------------ view

/// [`Snapshot`] of borrowed runner state ([`Runner::snapshot_view`]).
/// Field for field (names, order, `skip_serializing_if`) the owned struct:
/// keep the two in step. Adding a field to `Snapshot` fails to compile in
/// [`snapshot_fields_are_viewed`] until it is looked at here.
#[derive(Serialize)]
pub(crate) struct SnapshotView<'a> {
    net: &'a crate::config::NetworkConfig,
    t: usize,
    t_ms: f64,
    rng_seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_lineage_ms: Option<u64>,
    #[cfg(feature = "growth3d")]
    topo: Option<&'a crate::topology::Topology3D>,
    #[cfg(feature = "growth3d")]
    procedural_reconstruction: Option<&'a crate::morphology_contract::PointOnlyReconstruction>,
    #[cfg(feature = "growth3d")]
    procedural_reconstruction_error: Option<&'a str>,
    #[cfg(feature = "growth3d")]
    #[serde(skip_serializing_if = "Option::is_none")]
    procedural_reconstruction_budget: Option<PointReconstructionBudget>,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    skull_membrane: Option<crate::morphology::SkullMembrane>,
    w_in: MatrixView<'a>,
    w_hh_fwd: Vec<MatrixView<'a>>,
    w_hh_bwd: Vec<MatrixView<'a>>,
    w_hh_rec: Vec<MatrixView<'a>>,
    w_out: MatrixView<'a>,
    w_gap: Vec<Matrix2>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    w_gap_out: Vec<Matrix2>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    w_gap_sparse: Vec<SparseGapLayer>,
    p_in: Option<Matrix2U32>,
    p_fwd: Option<Vec<Matrix2U32>>,
    p_bwd: Option<Vec<Matrix2U32>>,
    p_rec: Option<Vec<Matrix2U32>>,
    p_out: Option<Matrix2U32>,
    layer_range: Option<(usize, usize)>,
    runtime_state: Option<SnapshotRuntimeStateView<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connectome_labels: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "sparse::is_unversioned_format")]
    format_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    present_synapses: Option<PresentSynapses>,
}

impl SnapshotView<'_> {
    /// [`PresentSynapses::of_snapshot`] of the snapshot this view writes.
    fn present_synapses_counted(&self) -> PresentSynapses {
        let each = |ms: &[MatrixView<'_>]| ms.iter().map(MatrixView::present_synapses).collect();
        PresentSynapses {
            w_in: self.w_in.present_synapses(),
            w_hh_fwd: each(&self.w_hh_fwd),
            w_hh_bwd: each(&self.w_hh_bwd),
            w_hh_rec: each(&self.w_hh_rec),
            w_out: self.w_out.present_synapses(),
        }
    }

    /// `sparse::snapshot_format_of` of the snapshot this view writes.
    fn format(&self) -> u32 {
        let weights = std::iter::once(&self.w_in)
            .chain(&self.w_hh_fwd)
            .chain(&self.w_hh_bwd)
            .chain(&self.w_hh_rec)
            .chain(std::iter::once(&self.w_out))
            .any(MatrixView::is_csr)
            || self.w_gap.iter().any(|m| m.csr.is_some());
        let p = |m: &Matrix2U32| m.csr.is_some();
        let presence = self.p_in.iter().any(p)
            || self.p_out.iter().any(p)
            || [&self.p_fwd, &self.p_bwd, &self.p_rec]
                .into_iter()
                .flatten()
                .any(|ms| ms.iter().any(p));
        if weights || presence {
            sparse::SNAPSHOT_FORMAT_CSR
        } else {
            0
        }
    }
}

/// [`SnapshotRuntimeState`] of borrowed runner state; see [`SnapshotView`].
#[derive(Serialize)]
struct SnapshotRuntimeStateView<'a> {
    v_h: Layers<'a, f64>,
    u_h: Option<Layers<'a, f64>>,
    v_o: Seq<'a, f64>,
    u_o: Option<Seq<'a, f64>>,
    refr_h: Option<Layers<'a, i32>>,
    refr_o: Option<Seq<'a, i32>>,
    izh_refr_h: Option<Layers<'a, i32>>,
    izh_refr_o: Option<Seq<'a, i32>>,
    syn_ampa_h: Layers<'a, f64>,
    syn_nmda_h: Layers<'a, f64>,
    syn_gaba_h: Layers<'a, f64>,
    syn_ampa_o: Seq<'a, f64>,
    syn_nmda_o: Seq<'a, f64>,
    syn_gaba_o: Seq<'a, f64>,
    thr_offset_h: Layers<'a, f64>,
    thr_offset_o: Seq<'a, f64>,
    rate_ema_h: Layers<'a, f64>,
    rate_ema_o: Seq<'a, f64>,
    rate_homeostat: Option<&'a RateHomeostat>,
    modulator_level: f64,
    stp_u_s: Seq<'a, f64>,
    stp_x_s: Seq<'a, f64>,
    stp_u_h: Layers<'a, f64>,
    stp_x_h: Layers<'a, f64>,
    dend_ca_h: Layers<'a, f64>,
    dend_plateau_h: Layers<'a, f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    neurite_i_h: Option<&'a [Vec<(usize, f64)>]>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    relay_phase_h: &'a [(usize, f64)],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    relay_phase_o: &'a [(usize, f64)],
    x_pre_in: Seq<'a, f64>,
    pred_s: Seq<'a, f64>,
    x_post_h: Layers<'a, f64>,
    x_pre_h: Layers<'a, f64>,
    x_post_o: Seq<'a, f64>,
    last_spk_h: Layers<'a, i8>,
    last_spk_o: Seq<'a, i8>,
    spk_hist_o: Frames<'a>,
    theta_phase: f32,
    thalamic_gate_phase: f32,
    neuromod_dopamine: f32,
    neuromod_ach: f32,
    neuromod_serotonin: f32,
    neuromod_noradrenaline: Option<f32>,
    resonance_level: f32,
    external_reward: f32,
    ambient_field_drive: f32,
    layer_rhythms: &'a [LayerRhythm],
    perceptual_field_drive: f64,
    perceptual_mean_error: f64,
    sleep_active: bool,
    world_model_state: &'a [f64],
    world_model_proj: Option<MatrixView<'a>>,
    world_model_input_dim: usize,
    world_model_prev_state: &'a [f64],
    feedback_enabled: bool,
    feedback_map: &'a [i32],
    #[cfg(feature = "growth3d")]
    rate_h: Layers<'a, f32>,
    #[cfg(feature = "growth3d")]
    since_growth_ms: Layers<'a, f32>,
    #[cfg(feature = "growth3d")]
    since_last_bouton_ms: Layers<'a, f32>,
    #[cfg(feature = "growth3d")]
    growth_queue: &'a [GrowthAction],
    #[cfg(feature = "growth3d")]
    last_global_growth_ms: f32,
    #[cfg(feature = "growth3d")]
    growth_accumulated_dt: f32,
    #[cfg(feature = "growth3d")]
    last_sensory_formation_ms: f64,
    #[cfg(feature = "growth3d")]
    last_output_formation_ms: f64,
    #[cfg(feature = "growth3d")]
    pruning_accumulated_dt: f32,
    #[cfg(feature = "growth3d")]
    early_cell_next_id: u64,
    #[cfg(feature = "growth3d")]
    target_num_sensory: usize,
    #[cfg(feature = "growth3d")]
    target_num_output: usize,
    #[cfg(feature = "growth3d")]
    spawn_energy_depletion_zones: &'a [SpawnEnergyDepletionZone],
    #[cfg(feature = "growth3d")]
    biological_neuron_ids: &'a [Vec<NeuronId>],
    #[cfg(feature = "growth3d")]
    biological_ownership: Option<&'a BiologicalOwnershipMap>,
    #[cfg(feature = "growth3d")]
    biological_growth_space: Option<&'a BiologicalGrowthSpace>,
    #[cfg(feature = "growth3d")]
    biological_pressure_samples: &'a BTreeMap<u64, u32>,
    spk_hist_h: FrameLayers<'a>,
    spk_hist_s: Frames<'a>,
    hist_len: usize,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    morph: Option<&'a crate::morphology::Morphology>,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    syn_ax_len: &'a [f32],
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    syn_den_len: &'a [f32],
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    syn_path_len_scale: f32,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[serde(skip_serializing_if = "slice_is_empty")]
    syn_myelin: &'a [f32],
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    morph_format: u32,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    myelin_onset_done: bool,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    syn_ax_steps: Steps<'a>,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    bouton_latency_steps: usize,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    bouton_jitter_steps: usize,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    morpho_accumulated_dt: f32,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    metabolic_accumulated_dt: f32,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    morpho_async_seq: u64,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[serde(skip_serializing_if = "crate::morphology::EvolveState::is_initial")]
    morpho_evolve: crate::morphology::EvolveState,
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    released_events: &'a [crate::morphology::ReleasedEvent],
    #[cfg(any(feature = "ui", feature = "growth3d"))]
    last_i_h0: Option<Seq<'a, f64>>,
    #[cfg(any(feature = "ui", feature = "growth3d"))]
    last_i_f: Layers<'a, f64>,
    #[cfg(any(feature = "ui", feature = "growth3d"))]
    last_i_o: Option<Seq<'a, f64>>,
}

/// `skip_serializing_if` of a borrowed `Vec::is_empty` field.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn slice_is_empty<T>(values: &&[T]) -> bool {
    values.is_empty()
}

/// Compile-time reminder: every field of [`Snapshot`] and
/// [`SnapshotRuntimeState`] must have its counterpart in [`SnapshotView`]
/// and [`SnapshotRuntimeStateView`]. A new field breaks these patterns;
/// add it to both views (and to their tests), then here.
#[allow(dead_code)]
fn snapshot_fields_are_viewed(snapshot: Snapshot, state: SnapshotRuntimeState) {
    let Snapshot {
        net: _,
        t: _,
        t_ms: _,
        rng_seed: _,
        reset_lineage_ms: _,
        #[cfg(feature = "growth3d")]
            topo: _,
        #[cfg(feature = "growth3d")]
            procedural_reconstruction: _,
        #[cfg(feature = "growth3d")]
            procedural_reconstruction_error: _,
        #[cfg(feature = "growth3d")]
            procedural_reconstruction_budget: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            skull_membrane: _,
        w_in: _,
        w_hh_fwd: _,
        w_hh_bwd: _,
        w_hh_rec: _,
        w_out: _,
        w_gap: _,
        w_gap_out: _,
        w_gap_sparse: _,
        p_in: _,
        p_fwd: _,
        p_bwd: _,
        p_rec: _,
        p_out: _,
        layer_range: _,
        runtime_state: _,
        connectome_labels: _,
        format_version: _,
        present_synapses: _,
    } = snapshot;
    let SnapshotRuntimeState {
        v_h: _,
        u_h: _,
        v_o: _,
        u_o: _,
        refr_h: _,
        refr_o: _,
        izh_refr_h: _,
        izh_refr_o: _,
        syn_ampa_h: _,
        syn_nmda_h: _,
        syn_gaba_h: _,
        syn_ampa_o: _,
        syn_nmda_o: _,
        syn_gaba_o: _,
        thr_offset_h: _,
        thr_offset_o: _,
        rate_ema_h: _,
        rate_ema_o: _,
        rate_homeostat: _,
        modulator_level: _,
        stp_u_s: _,
        stp_x_s: _,
        stp_u_h: _,
        stp_x_h: _,
        dend_ca_h: _,
        dend_plateau_h: _,
        neurite_i_h: _,
        relay_phase_h: _,
        relay_phase_o: _,
        x_pre_in: _,
        pred_s: _,
        x_post_h: _,
        x_pre_h: _,
        x_post_o: _,
        last_spk_h: _,
        last_spk_o: _,
        spk_hist_o: _,
        theta_phase: _,
        thalamic_gate_phase: _,
        neuromod_dopamine: _,
        neuromod_ach: _,
        neuromod_serotonin: _,
        neuromod_noradrenaline: _,
        resonance_level: _,
        external_reward: _,
        ambient_field_drive: _,
        layer_rhythms: _,
        perceptual_field_drive: _,
        perceptual_mean_error: _,
        sleep_active: _,
        world_model_state: _,
        world_model_proj: _,
        world_model_input_dim: _,
        world_model_prev_state: _,
        feedback_enabled: _,
        feedback_map: _,
        #[cfg(feature = "growth3d")]
            rate_h: _,
        #[cfg(feature = "growth3d")]
            since_growth_ms: _,
        #[cfg(feature = "growth3d")]
            since_last_bouton_ms: _,
        #[cfg(feature = "growth3d")]
            growth_queue: _,
        #[cfg(feature = "growth3d")]
            last_global_growth_ms: _,
        #[cfg(feature = "growth3d")]
            growth_accumulated_dt: _,
        #[cfg(feature = "growth3d")]
            last_sensory_formation_ms: _,
        #[cfg(feature = "growth3d")]
            last_output_formation_ms: _,
        #[cfg(feature = "growth3d")]
            pruning_accumulated_dt: _,
        #[cfg(feature = "growth3d")]
            early_cell_next_id: _,
        #[cfg(feature = "growth3d")]
            target_num_sensory: _,
        #[cfg(feature = "growth3d")]
            target_num_output: _,
        #[cfg(feature = "growth3d")]
            spawn_energy_depletion_zones: _,
        #[cfg(feature = "growth3d")]
            biological_neuron_ids: _,
        #[cfg(feature = "growth3d")]
            biological_ownership: _,
        #[cfg(feature = "growth3d")]
            biological_growth_space: _,
        #[cfg(feature = "growth3d")]
            biological_pressure_samples: _,
        spk_hist_h: _,
        spk_hist_s: _,
        hist_len: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morph: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_ax_len: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_den_len: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_path_len_scale: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_myelin: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morph_format: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            myelin_onset_done: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            syn_ax_steps: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            bouton_latency_steps: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            bouton_jitter_steps: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_accumulated_dt: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            metabolic_accumulated_dt: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_async_seq: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            morpho_evolve: _,
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
            released_events: _,
        #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_h0: _,
        #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_f: _,
        #[cfg(any(feature = "ui", feature = "growth3d"))]
            last_i_o: _,
    } = state;
}

// ------------------------------------------------------- field wrappers

/// An `Array1` written as the `Vec` collected from it.
struct Seq<'a, T>(&'a Array1<T>);

impl<T: Serialize> Serialize for Seq<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter())
    }
}

/// Per-layer `Array1`s written as `Vec<Vec<T>>`.
struct Layers<'a, T>(&'a [Array1<T>]);

impl<T: Serialize> Serialize for Layers<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(Seq))
    }
}

/// A spike history written as `vec_from_history_frames` collects it.
struct Frames<'a>(&'a VecDeque<Array1<i8>>);

impl Serialize for Frames<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(Seq))
    }
}

/// Per-layer spike histories.
struct FrameLayers<'a>(&'a [VecDeque<Array1<i8>>]);

impl Serialize for FrameLayers<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(Frames))
    }
}

/// Route steps written as `RouteSteps::to_vec` gives them.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
struct Steps<'a>(&'a RouteSteps);

#[cfg(all(feature = "morpho", feature = "growth3d"))]
impl Serialize for Steps<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq((0..self.0.len()).map(|si| self.0.at(si)))
    }
}

/// A weight matrix written as its snapshot [`Matrix2`]: `mat_from_nd` of
/// a dense matrix, `sparse::snapshot_matrix_of_sparse` of a sparse one.
#[derive(Clone, Copy)]
enum MatrixView<'a> {
    Dense(&'a Array2<f64>),
    Sparse(&'a SparseRows),
}

impl MatrixView<'_> {
    fn is_csr(&self) -> bool {
        matches!(self, Self::Sparse(_))
    }

    /// [`Matrix2::present_synapses`] of the matrix it writes: a dense
    /// matrix's values other than zero, a sparse one's CSR entries.
    fn present_synapses(&self) -> u64 {
        match *self {
            Self::Dense(a) => a.iter().filter(|&&w| w != 0.0).count() as u64,
            Self::Sparse(m) => m.rows.iter().map(|row| row.iter().count() as u64).sum(),
        }
    }
}

impl Serialize for MatrixView<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // `sparse::serialize_matrix`: rows, cols, then `data` (dense) or
        // `csr` (sparse, its empty `data` left out).
        let mut st = s.serialize_struct("Matrix2", 3)?;
        match *self {
            Self::Dense(a) => {
                st.serialize_field("rows", &a.nrows())?;
                st.serialize_field("cols", &a.ncols())?;
                st.serialize_field("data", &Values(a))?;
                st.skip_field("csr")?;
            }
            Self::Sparse(m) => {
                st.serialize_field("rows", &m.nrows())?;
                st.serialize_field("cols", &m.ncols())?;
                st.skip_field("data")?;
                st.serialize_field("csr", &CsrView(m))?;
            }
        }
        st.end()
    }
}

/// A dense matrix's values in logical (row-major) order.
struct Values<'a>(&'a Array2<f64>);

impl Serialize for Values<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter())
    }
}

/// `SparseRows::to_csr` (explicit zeros dropped), written as the derived
/// `Csr` serialises: `indptr`, `indices`, `values`.
struct CsrView<'a>(&'a SparseRows);

impl Serialize for CsrView<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let rows = &self.0.rows;
        let indptr = std::iter::once(0u64).chain(rows.iter().scan(0u64, |n, row| {
            *n += row.iter().count() as u64;
            Some(*n)
        }));
        let indices = rows
            .iter()
            .flat_map(|row| row.iter().map(|(c, _)| c as u32));
        let values = rows.iter().flat_map(|row| row.iter().map(|(_, w)| w));
        let mut st = s.serialize_struct("Csr", 3)?;
        st.serialize_field("indptr", &IterSeq::new(indptr))?;
        st.serialize_field("indices", &IterSeq::new(indices))?;
        st.serialize_field("values", &IterSeq::new(values))?;
        st.end()
    }
}

/// A sequence written from an iterator, once.
struct IterSeq<I>(std::cell::Cell<Option<I>>);

impl<I> IterSeq<I> {
    fn new(iter: I) -> Self {
        Self(std::cell::Cell::new(Some(iter)))
    }
}

impl<I> Serialize for IterSeq<I>
where
    I: Iterator,
    I::Item: Serialize,
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.take() {
            Some(iter) => s.collect_seq(iter),
            None => Err(serde::ser::Error::custom("sequence serialised twice")),
        }
    }
}
