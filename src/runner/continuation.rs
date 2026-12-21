// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What a snapshot leaves out and an exact continuation needs.
//!
//! A [`Snapshot`] restores a network that behaves like the one it was taken
//! from; it does not promise the same next step: release histories on the
//! way down the axons, the release phases of graded outputs, the smoothed
//! rates behind the neuromodulators and the position in the slow maintenance
//! interval start afresh on import. A [`Continuation`] is that remainder. A
//! run that stores both ([`Runner::export_network_to_path`] and
//! [`Runner::continuation`]) at a step boundary and restores both
//! ([`Runner::import_network_file`], then [`Runner::restore_continuation`])
//! goes on step for step as if it had not stopped (the tests compare spikes
//! and membranes bit for bit).

use super::*;
use crate::aarnn::neuromodulation::{ModulatorDrives, ModulatorLevels, NeuromodSample};

/// Schema name written into a [`Continuation`].
pub const CONTINUATION_SCHEMA: &str = "aarnn-runner-continuation-v1";

/// `f64` values as their bits: every value survives JSON, NaN included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
struct Bits(Vec<u64>);

impl Bits {
    fn of<'a>(values: impl IntoIterator<Item = &'a f64>) -> Self {
        Self(values.into_iter().map(|x| x.to_bits()).collect())
    }
    fn values(&self) -> Vec<f64> {
        self.0.iter().map(|b| f64::from_bits(*b)).collect()
    }
}

/// Runner state outside the snapshot; see the module documentation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Continuation {
    schema: String,
    /// Step the state belongs to: the snapshot restored before it must be
    /// of the same one.
    t: usize,
    rng_seed: u64,
    stp_rel_hist_s: Vec<Bits>,
    stp_rel_hist_h: Vec<Vec<Bits>>,
    graded_phase_o: Bits,
    gap_pending_o: Bits,
    /// Per site: presynaptic eligibility and dopamine trace per layer.
    dopamine_sites: Vec<(Vec<Bits>, Vec<Bits>)>,
    dopamine_site_stats: Vec<(u64, u64)>,
    neuromod_novelty_mean: u32,
    neuromod_scalars: Bits,
    neuromod_drive_cells: usize,
    neuromod_rate_ema: Bits,
    neuromod_inc_ema: ModulatorLevels,
    neuromod_drives: ModulatorDrives,
    neuromod_sample: NeuromodSample,
    neuromod_history: Vec<NeuromodSample>,
    slow_steps_since_pass: u32,
}

impl Continuation {
    /// The step this state belongs to ([`Runner::t`]).
    pub fn step(&self) -> usize {
        self.t
    }

    /// As JSON, checked to read back as itself (a value JSON cannot hold,
    /// such as a NaN in a neuromodulator sample, is an error here rather
    /// than at the restart).
    pub fn to_json(&self) -> anyhow::Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        let back: Self = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            serde_json::to_vec(&back)? == bytes,
            "the continuation state does not survive JSON"
        );
        Ok(bytes)
    }

    /// The inverse of [`Continuation::to_json`].
    pub fn from_json(bytes: &[u8]) -> anyhow::Result<Self> {
        let c: Self = serde_json::from_slice(bytes)?;
        anyhow::ensure!(
            c.schema == CONTINUATION_SCHEMA,
            "not a continuation state: schema '{}'",
            c.schema
        );
        Ok(c)
    }
}

impl Runner {
    /// The state a snapshot of this moment leaves out. Take both between
    /// two steps.
    pub fn continuation(&self) -> Continuation {
        let layers = |v: &[Vec<f64>]| v.iter().map(Bits::of).collect::<Vec<_>>();
        Continuation {
            schema: CONTINUATION_SCHEMA.to_string(),
            t: self.t,
            rng_seed: self.rng.get_seed(),
            stp_rel_hist_s: self.stp_rel_hist_s.iter().map(Bits::of).collect(),
            stp_rel_hist_h: self
                .stp_rel_hist_h
                .iter()
                .map(|dq| dq.iter().map(Bits::of).collect())
                .collect(),
            graded_phase_o: Bits::of(&self.graded_phase_o),
            gap_pending_o: Bits::of(&self.gap_pending_o),
            dopamine_sites: self
                .dopamine_site_state
                .iter()
                .map(|s| (layers(&s.pre_eligibility), layers(&s.dopamine_trace)))
                .collect(),
            dopamine_site_stats: self
                .dopamine_site_stats
                .iter()
                .map(|(n, x)| (*n, x.to_bits()))
                .collect(),
            neuromod_novelty_mean: self.neuromod_novelty_mean.to_bits(),
            neuromod_scalars: Bits::of(&[
                self.neuromod_release_factor,
                self.neuromod_drive_sum,
                self.neuromod_thermal_mean,
            ]),
            neuromod_drive_cells: self.neuromod_drive_cells,
            neuromod_rate_ema: Bits::of(&self.neuromod_rate_ema),
            neuromod_inc_ema: self.neuromod_inc_ema,
            neuromod_drives: self.neuromod_drives,
            neuromod_sample: self.neuromod_sample,
            neuromod_history: self.neuromod_history.iter().copied().collect(),
            slow_steps_since_pass: self.slow_maintenance.steps_since_pass,
        }
    }

    /// Put back what [`Runner::continuation`] took, after the snapshot of
    /// the same moment has been imported. Refused, leaving the runner as it
    /// is, when the two do not belong together.
    pub fn restore_continuation(&mut self, c: &Continuation) -> anyhow::Result<()> {
        anyhow::ensure!(
            c.t == self.t,
            "the continuation state is of step {}, the network is at step {}",
            c.t,
            self.t
        );
        anyhow::ensure!(
            c.rng_seed == self.rng.get_seed(),
            "the continuation state and the network have different random states"
        );
        let [release_factor, drive_sum, thermal_mean] = c.neuromod_scalars.values()[..] else {
            anyhow::bail!("the continuation state has no neuromodulator scalars");
        };
        let Ok(rate_ema) = <[f64; 11]>::try_from(c.neuromod_rate_ema.values()) else {
            anyhow::bail!("the continuation state has the wrong number of population rates");
        };
        anyhow::ensure!(
            c.stp_rel_hist_h.iter().enumerate().all(|(l, dq)| dq
                .iter()
                .all(|f| self.stp_u_h.get(l).is_some_and(|u| u.len() == f.0.len()))),
            "the continuation state's release histories do not fit the network"
        );
        let layers = |v: &[Bits]| v.iter().map(Bits::values).collect::<Vec<_>>();
        self.stp_rel_hist_s = c.stp_rel_hist_s.iter().map(Bits::values).collect();
        self.stp_rel_hist_h = c
            .stp_rel_hist_h
            .iter()
            .map(|dq| dq.iter().map(Bits::values).collect())
            .collect();
        self.graded_phase_o = c.graded_phase_o.values();
        self.gap_pending_o = c.gap_pending_o.values();
        self.dopamine_site_state = c
            .dopamine_sites
            .iter()
            .map(|(pre, da)| DopamineSiteState {
                pre_eligibility: layers(pre),
                dopamine_trace: layers(da),
            })
            .collect();
        self.dopamine_site_stats = c
            .dopamine_site_stats
            .iter()
            .map(|(n, x)| (*n, f64::from_bits(*x)))
            .collect();
        self.neuromod_novelty_mean = f32::from_bits(c.neuromod_novelty_mean);
        self.neuromod_release_factor = release_factor;
        self.neuromod_drive_sum = drive_sum;
        self.neuromod_thermal_mean = thermal_mean;
        self.neuromod_drive_cells = c.neuromod_drive_cells;
        self.neuromod_rate_ema = rate_ema;
        self.neuromod_inc_ema = c.neuromod_inc_ema;
        self.neuromod_drives = c.neuromod_drives;
        self.neuromod_sample = c.neuromod_sample;
        self.neuromod_history = c.neuromod_history.iter().copied().collect();
        self.slow_maintenance.steps_since_pass = c.slow_steps_since_pass;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SynapticIntegration, WeightStorage};

    /// A network with what the complete flies use: short-term plasticity,
    /// conduction delays, growth, plasticity, neuromodulation, graded cells
    /// and separate excitatory and inhibitory conductances.
    fn network(storage: WeightStorage, growth: bool, graded: bool) -> Runner {
        let mut net = NetworkConfig::default();
        net.num_sensory_neurons = 6;
        net.num_output_neurons = 4;
        net.num_hidden_layers = 2;
        net.max_layers = 2;
        net.num_hidden_per_layer_initial = 24;
        net.p_hidden = 0.3;
        net.use_morphology = false;
        net.morpho_growth_enabled = false;
        net.growth_enabled = growth;
        net.aarnn_layer_depth = 4;
        net.aarnn_synaptic_integration = SynapticIntegration::Separate;
        net.aarnn_bio.graded_enabled = graded;
        net.weight_storage = storage;
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.set_dt(1.0);
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        r.set_morpho_async(false);
        r.rng = fastrand::Rng::with_seed(0x5eed);
        r
    }

    fn input(t: usize) -> [i8; 6] {
        std::array::from_fn(|i| i8::from((t * (i + 3) + i * i) % 7 < 3))
    }

    fn state(r: &Runner) -> Vec<Vec<u64>> {
        let bits = |v: &Array1<f64>| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let spikes = |v: &Array1<i8>| v.iter().map(|x| *x as u64).collect::<Vec<_>>();
        let mut out = Vec::new();
        for l in 0..r.v_h.len() {
            out.push(bits(&r.v_h[l]));
            out.push(bits(&r.syn_ampa_h[l]));
            out.push(bits(&r.syn_gaba_h[l]));
            out.push(bits(&r.thr_offset_h[l]));
            out.push(bits(&r.stp_x_h[l]));
            out.push(spikes(&r.last_spk_h[l]));
        }
        out.push(bits(&r.v_o));
        out.push(spikes(&r.last_spk_o));
        out.push(vec![
            u64::from(r.neuromod_dopamine.to_bits()),
            u64::from(r.neuromod_serotonin.to_bits()),
            u64::from(r.neuromod_noradrenaline.to_bits()),
            r.rng.get_seed(),
        ]);
        out
    }

    /// Runs `warm` steps, stores and restores the network, and steps both
    /// `after` more: the restored one must follow the original bit for bit.
    fn compare(mut a: Runner, warm: usize, after: usize, what: &str) {
        for t in 0..warm {
            a.step(Some(&input(t)));
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aarnn-checkpoint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let (tmp, dir) = (dir.with_extension("tmp"), dir);
        let size = a.write_checkpoint(&tmp).expect("checkpoint");
        assert!(size.stored > 0 && size.stored < size.json, "{size:?}");
        publish_dir(&tmp, &dir).expect("publish");

        let mut b = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        b.set_morpho_async(false);
        b.read_checkpoint(&dir, 1.0).expect("restore");
        std::fs::remove_dir_all(&dir).expect("remove the checkpoint");
        assert_eq!(state(&a), state(&b), "{what}: restored state");
        for t in warm..warm + after {
            a.step(Some(&input(t)));
            b.step(Some(&input(t)));
            let (x, y) = (state(&a), state(&b));
            if let Some(k) = (0..x.len().max(y.len())).find(|k| x.get(*k) != y.get(*k)) {
                panic!(
                    "{what}: step {} after the restart differs in vector {k}: {:?} != {:?}",
                    t - warm,
                    x.get(k).map(|v| v.len()),
                    y.get(k).map(|v| v.len())
                );
            }
        }
    }

    #[test]
    fn a_restored_network_continues_bit_for_bit() {
        for graded in [false, true] {
            compare(
                network(WeightStorage::Dense, false, graded),
                137,
                200,
                &format!("dense, graded {graded}"),
            );
        }
    }

    #[test]
    fn a_restored_sparse_network_continues_bit_for_bit() {
        for graded in [false, true] {
            compare(
                network(WeightStorage::Sparse, false, graded),
                137,
                200,
                &format!("sparse, graded {graded}"),
            );
        }
    }

    #[test]
    fn a_restored_growing_network_continues_bit_for_bit() {
        compare(
            network(WeightStorage::Dense, true, true),
            137,
            200,
            "dense, growing",
        );
    }

    #[test]
    fn a_continuation_of_another_step_is_refused() {
        let mut a = network(WeightStorage::Dense, false, false);
        a.step(Some(&input(0)));
        let side = a.continuation();
        a.step(Some(&input(1)));
        assert!(a.restore_continuation(&side).is_err());
    }
}
