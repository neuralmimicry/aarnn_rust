// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Weight storage: the default (dense) runtime is unchanged, and sparse
//! storage (recurrent layers, `w_in`, `w_out`) gives the dense results.

use super::*;

/// FNV-1a over every weight's bits, the morphology synapse count and the
/// neuron count (the plasticity-branch regression hash).
#[cfg(all(feature = "growth3d", feature = "morpho"))]
fn legacy_weights_hash(r: &Runner) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |x: u64| {
        for b in x.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mats = std::iter::once(&r.w_in)
        .chain(r.w_hh_fwd.iter())
        .chain(r.w_hh_bwd.iter())
        .chain(r.w_hh_rec.iter())
        .chain(std::iter::once(&r.w_out));
    for m in mats {
        eat(m.nrows() as u64);
        eat(m.ncols() as u64);
        for w in m.iter() {
            eat(w.to_bits());
        }
    }
    eat(r.morph.synapses.len() as u64);
    eat(r.total_neurons() as u64);
    h
}

#[cfg(all(feature = "growth3d", feature = "morpho"))]
mod default_storage_regression {
    use super::*;
    use crate::runner::ownership_tests::{drive, growth_heavy_snapshot, runner_from_snapshot};

    /// Hash of the growth-heavy network (growth, morphology, pruning,
    /// plasticity, homeostat, neuromodulation) after 400 steps on main,
    /// which has no weight storage, measured there with this test's run
    /// (its own morphology evolve state). It is pinned per build because a
    /// direct `Runner::step` of a `superdense_executor` build admits the
    /// configured ambient drive as a field event (#188).
    ///
    /// Without `superdense_executor` (`--features growth3d,morpho`):
    /// measured on `origin/main` d068d34b, 3e63242b, edc4014c, 403713ef and
    /// a69011dc, and on 403713ef with #188. Main's own changes since 5680885e moved
    /// it from 0x2c2b_4b64_f137_136f (not bisected; #166 neuron topologies
    /// and #177 route lengths both change this morphology network), and
    /// synapse elimination on an hours time constant, after the refinement
    /// stage, keeping the last afferent contact and the weights on contacts
    /// moved it from 0x4097_b4b5_9b6b_4bff.
    #[cfg(not(feature = "superdense_executor"))]
    const MAIN_GROWTH_HEAVY_HASH: u64 = 0xde93_312a_81d0_2abd;

    /// With `superdense_executor` (`--features
    /// growth3d,morpho,superdense_executor`): measured on 403713ef with
    /// #188 (tree 0ff5fc0b) and on a69011dc. Before #188 it was 0x7645_b326_da02_75fb
    /// (edc4014c). The synapse-elimination change moved it from
    /// 0xe35c_f0b5_d08e_a53f.
    #[cfg(feature = "superdense_executor")]
    const MAIN_GROWTH_HEAVY_HASH: u64 = 0x51b6_6cbb_9621_3c87;

    /// The default storage ("dense") runs the code it ran before sparse
    /// storage existed: the weights after 400 steps are bit-identical. The
    /// run has its own morphology evolve state, fresh as at process start
    /// ([`crate::morphology::with_private_evolve_state`]), so the tests
    /// running alongside do not adapt its contact search.
    #[test]
    fn default_storage_is_bit_identical_to_main() {
        let hash = crate::morphology::with_private_evolve_state(|| {
            let json = growth_heavy_snapshot();
            let mut r = runner_from_snapshot(&json, None);
            for step in 0..400 {
                r.step(Some(&drive(step, 6)));
            }
            legacy_weights_hash(&r)
        });
        eprintln!("[regression] growth-heavy 400-step weights hash {hash:#018x}");
        assert_eq!(hash, MAIN_GROWTH_HEAVY_HASH);
    }
}

// ---------------------------------------------------------------- parity

use crate::aarnn::sparse::{RowView, RowsRef, SparseRows};
use crate::config::WeightStorage;

/// Canonical bits of a weight: an absent synapse reads `+0.0` whatever
/// the sign of a dense zero (both are "no synapse" to every kernel).
fn bits(w: f64) -> u64 {
    if w == 0.0 { 0 } else { w.to_bits() }
}

/// Every weight matrix in dense form (`rows`, `cols`, canonical bits).
fn all_weights(r: &Runner) -> Vec<(usize, usize, Vec<u64>)> {
    let dense = |m: &Array2<f64>| (m.nrows(), m.ncols(), m.iter().map(|&w| bits(w)).collect());
    let either = |m: &Array2<f64>, sparse: Option<&SparseRows>| match sparse {
        Some(sm) => dense(&sm.to_dense()),
        None => dense(m),
    };
    let mut out = vec![either(&r.w_in, r.sparse_in.as_ref())];
    out.extend(r.w_hh_fwd.iter().map(dense));
    out.extend(r.w_hh_bwd.iter().map(dense));
    for l in 0..r.w_hh_rec.len() {
        out.push(either(&r.w_hh_rec[l], r.rec_sparse(l)));
    }
    out.push(either(&r.w_out, r.sparse_out.as_ref()));
    out
}

/// Which matrices are sparse: (`w_in`, recurrent layers, `w_out`).
fn storage_of(r: &Runner) -> (bool, Vec<bool>, bool) {
    (
        r.sparse_in.is_some(),
        (0..r.w_hh_rec.len()).map(|l| r.rec_is_sparse(l)).collect(),
        r.sparse_out.is_some(),
    )
}

/// Spikes of every population after a step.
fn spikes(r: &Runner) -> (Vec<Vec<i8>>, Vec<i8>) {
    (
        r.last_spk_h.iter().map(|a| a.to_vec()).collect(),
        r.last_spk_o.to_vec(),
    )
}

/// Membrane voltages (bits), to see drive differences below threshold.
fn voltages(r: &Runner) -> Vec<Vec<u64>> {
    r.v_h
        .iter()
        .map(|v| v.iter().map(|x| x.to_bits()).collect())
        .collect()
}

/// A runner restored from `json` with every recurrent layer stored as
/// `storage`.
fn twin(json: &str, storage: WeightStorage) -> Runner {
    let mut v: serde_json::Value = serde_json::from_str(json).expect("snapshot json");
    v["net"]["weight_storage"] = serde_json::to_value(storage).expect("storage");
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.import_network_json(&v.to_string()).expect("import twin");
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    r.set_morpho_async(false);
    r
}

fn input(step: usize, n: usize) -> Vec<i8> {
    (0..n)
        .map(|i| i8::from((step * 7 + i * 3) % 5 < 2))
        .collect()
}

/// Step a dense and a sparse twin of `json` in lock-step, asserting the
/// same spikes, voltages and neuron count every step and the same weights
/// every `weights_every` steps and at the end. Returns the steps on which
/// the network changed size (growth or removal happened).
fn assert_parity(json: &str, steps: usize, weights_every: usize) -> usize {
    let d = twin(json, WeightStorage::Dense);
    let s = twin(json, WeightStorage::Sparse);
    assert!(
        s.sparse_in.is_some() && s.sparse_out.is_some(),
        "the sparse twin stores w_in and w_out sparse"
    );
    assert_runners_match(d, s, steps, weights_every)
}

/// [`assert_parity`] for a dense runner `d` and a sparse runner `s`.
fn assert_runners_match(mut d: Runner, mut s: Runner, steps: usize, weights_every: usize) -> usize {
    assert!(!d.any_sparse_weights());
    assert!(
        s.any_sparse_weights(),
        "the sparse twin stores something sparse"
    );
    let storage = storage_of(&s);
    assert_eq!(all_weights(&d), all_weights(&s), "imported weights");
    let n_in = d.net.num_sensory_neurons;
    let mut size_changes = 0;
    let mut last_size = d.total_neurons();
    for step in 0..steps {
        let x = input(step, n_in);
        d.step(Some(&x));
        s.step(Some(&x));
        assert_eq!(spikes(&d), spikes(&s), "spikes at step {step}");
        assert_eq!(voltages(&d), voltages(&s), "voltages at step {step}");
        assert_eq!(d.total_neurons(), s.total_neurons(), "size at step {step}");
        if d.total_neurons() != last_size {
            size_changes += 1;
            last_size = d.total_neurons();
        }
        if step % weights_every == 0 || step + 1 == steps {
            assert_eq!(all_weights(&d), all_weights(&s), "weights at step {step}");
        }
        assert_eq!(storage_of(&s).0, storage.0, "w_in keeps its storage");
        assert_eq!(storage_of(&s).2, storage.2, "w_out keeps its storage");
        assert!(
            storage
                .1
                .iter()
                .zip(&storage_of(&s).1)
                .all(|(a, b)| !a || *b),
            "sparse layers stay sparse"
        );
    }
    assert_eq!(
        d.calculate_longterm_connections(),
        s.calculate_longterm_connections()
    );
    assert_eq!(d.connection_counts(), s.connection_counts());
    size_changes
}

/// A small AARNN network: dense enough recurrence, neuromodulated
/// transmission, `layers` hidden layers.
fn small_network(layers: usize, growth: bool, plasticity: bool, graded: bool) -> String {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = layers;
    net.max_layers = layers;
    net.num_hidden_per_layer_initial = 24;
    net.p_hidden = 0.3;
    net.use_morphology = false;
    net.morpho_growth_enabled = false;
    net.growth_enabled = growth;
    net.aarnn_plasticity_enabled = plasticity;
    net.aarnn_neuromod_transmission_enabled = true;
    net.aarnn_neuromod_env_enabled = true;
    net.aarnn_bio.graded_enabled = graded;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.rng = fastrand::Rng::with_seed(0x5eed);
    serde_json::to_string(&r.snapshot()).expect("snapshot")
}

/// Phase 1: load, step and snapshot. A sparse twin gives the dense
/// spikes, voltages and weights (one and two hidden layers).
#[test]
fn sparse_layers_step_like_dense_ones() {
    for layers in [1, 2] {
        let json = small_network(layers, false, false, false);
        assert_parity(&json, 120, 20);
    }
}

/// Graded (non-spiking) presynaptic cells drive a sparse layer as they
/// drive the dense one.
#[test]
fn graded_drive_of_a_sparse_layer_matches_dense() {
    let json = small_network(1, false, false, true);
    let d = twin(&json, WeightStorage::Dense);
    let s = twin(&json, WeightStorage::Sparse);
    let gd = d.graded_drive_hidden(0);
    let gs = s.graded_drive_hidden(0);
    assert_eq!(
        gd.as_ref()
            .map(|a| a.iter().map(|x| x.to_bits()).collect::<Vec<_>>()),
        gs.as_ref()
            .map(|a| a.iter().map(|x| x.to_bits()).collect::<Vec<_>>())
    );
    assert_parity(&json, 60, 20);
}

/// Dopamine above baseline scales transmission onto a sparse layer as it
/// does onto the dense one, and the modulation is real (the drive
/// changes).
#[test]
fn neuromodulation_scales_sparse_transmission() {
    let json = small_network(1, false, false, false);
    let run = |storage: WeightStorage, dopamine: Option<f32>| {
        let mut r = twin(&json, storage);
        let mut trace = Vec::new();
        for step in 0..60 {
            if let Some(da) = dopamine {
                r.neuromod_dopamine = da;
            }
            r.step(Some(&input(step, 6)));
            trace.push(voltages(&r));
        }
        trace
    };
    let dense_da = run(WeightStorage::Dense, Some(2.5));
    let sparse_da = run(WeightStorage::Sparse, Some(2.5));
    let sparse_base = run(WeightStorage::Sparse, None);
    assert_eq!(dense_da, sparse_da, "dopamine-modulated drive");
    assert_ne!(
        sparse_da, sparse_base,
        "dopamine modulates the sparse layer"
    );
}

/// Snapshots of a sparse layer are CSR (no dense data) and lose nothing a
/// dense snapshot keeps: the CSR snapshot of a sparse runner restores the
/// same weights and presence as the dense snapshot of its dense twin, in
/// either storage, and the restored runners step alike. (JSON itself does
/// not round-trip every `f64`, in either form; both read the same
/// decimal strings.)
#[test]
fn sparse_snapshot_round_trip_is_bit_identical() {
    let json = small_network(1, false, false, false);
    let mut s = twin(&json, WeightStorage::Sparse);
    let mut d = twin(&json, WeightStorage::Dense);
    for step in 0..30 {
        s.step(Some(&input(step, 6)));
        d.step(Some(&input(step, 6)));
    }
    let snap = s.snapshot();
    for m in [&snap.w_in, &snap.w_hh_rec[0], &snap.w_out] {
        assert!(m.data.is_empty() && m.csr.is_some(), "weights as CSR");
    }
    let p_rec = snap.p_rec.as_ref().expect("presence")[0].clone();
    let p_in = snap.p_in.clone().expect("input presence");
    let p_out = snap.p_out.clone().expect("output presence");
    for p in [p_in, p_rec, p_out] {
        assert!(p.data.is_empty() && p.csr.is_some(), "presence as CSR");
    }
    let text = serde_json::to_string(&snap).expect("snapshot json");
    let text_dense = serde_json::to_string(&d.snapshot()).expect("snapshot json");
    assert!(!text_dense.contains("\"csr\""));
    let mut back = twin(&text, WeightStorage::Auto);
    let mut back_dense = twin(&text_dense, WeightStorage::Auto);
    let csr_as_dense = twin(&text, WeightStorage::Dense);
    assert!(back.rec_is_sparse(0), "auto keeps a CSR matrix sparse");
    assert!(back.sparse_in.is_some() && back.sparse_out.is_some());
    assert!(!back_dense.any_sparse_weights() && !csr_as_dense.any_sparse_weights());
    assert_eq!(all_weights(&back), all_weights(&back_dense));
    assert_eq!(all_weights(&csr_as_dense), all_weights(&back_dense));
    assert_eq!(
        back.calculate_longterm_connections(),
        back_dense.calculate_longterm_connections()
    );
    for step in 30..60 {
        back.step(Some(&input(step, 6)));
        back_dense.step(Some(&input(step, 6)));
        assert_eq!(
            spikes(&back),
            spikes(&back_dense),
            "restored run, step {step}"
        );
        assert_eq!(
            voltages(&back),
            voltages(&back_dense),
            "restored run, step {step}"
        );
    }
    assert_eq!(all_weights(&back), all_weights(&back_dense));
}

/// The import agent's parity pair (a real BANC subset written once dense
/// and once as CSR, growth and plasticity on): the CSR file loads sparse
/// and runs exactly as the dense file. Set `NM_SPARSE_PARITY_DIR` to the
/// directory holding `parity_dense.snapshot.json` and
/// `parity_csr.snapshot.json`; skipped (with a note) when unset.
/// `NM_SPARSE_PARITY_STEPS` sets the steps (default 300). The pair's
/// 43,690 connections are under the point-only reconstruction budget, whose
/// serial pass alone takes over 20 min in release; run it in release with
/// `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1` so both twins skip it alike.
#[test]
fn imported_parity_pair_runs_identically() {
    let Some(dir) = std::env::var_os("NM_SPARSE_PARITY_DIR") else {
        eprintln!("[sparse] NM_SPARSE_PARITY_DIR unset: parity-pair check skipped");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).expect("parity file");
    let load = |text: &str| {
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.import_network_json(text).expect("import parity file");
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        r.set_morpho_async(false);
        r
    };
    let d = load(&read("parity_dense.snapshot.json"));
    let s = load(&read("parity_csr.snapshot.json"));
    assert!(d.net.growth_enabled && d.net.aarnn_plasticity_enabled);
    let steps = std::env::var("NM_SPARSE_PARITY_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let changes = assert_runners_match(d, s, steps, 25);
    eprintln!("[sparse] parity pair: {steps} steps bit-identical, {changes} size changes");
}

/// The importer contract: a CSR matrix with a bad invariant is refused at
/// import, and a sparse network with routed morphology is refused.
#[test]
fn bad_csr_and_sparse_morphology_are_refused() {
    let json = small_network(1, false, false, false);
    let s = twin(&json, WeightStorage::Sparse);
    let mut snap = s.snapshot();
    if let Some(csr) = snap.w_hh_rec[0].csr.as_mut() {
        csr.indices.reverse();
    }
    let text = serde_json::to_string(&snap).unwrap();
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    assert!(
        r.import_network_json(&text).is_err(),
        "unsorted CSR refused"
    );
    let mut snap = s.snapshot();
    snap.net.use_morphology = true;
    let text = serde_json::to_string(&snap).unwrap();
    assert!(
        r.import_network_json(&text).is_err(),
        "sparse + morphology refused"
    );
}

/// The dense default: a network that asks for nothing is dense, and its
/// snapshot does not mention weight storage.
#[test]
fn dense_is_the_default_and_is_not_written() {
    let json = small_network(1, false, false, false);
    let d = twin(&json, WeightStorage::Dense);
    assert!(!d.any_sparse_weights());
    let text = serde_json::to_string(&d.snapshot()).unwrap();
    assert!(!text.contains("weight_storage"));
    assert!(!text.contains("\"csr\""));
}

/// The row API reads both storages alike.
#[test]
fn row_api_reads_both_storages_alike() {
    let json = small_network(1, false, false, false);
    let d = twin(&json, WeightStorage::Dense);
    let s = twin(&json, WeightStorage::Sparse);
    assert_eq!(d.rec_dim(0), s.rec_dim(0));
    let n = d.rec_dim(0).0;
    for post in 0..n {
        let a: Vec<_> = d.rec_row(0, post).iter().collect();
        let b: Vec<_> = s.rec_row(0, post).iter().collect();
        assert_eq!(a, b, "row {post}");
        for pre in 0..n {
            assert_eq!(d.rec_weight(0, post, pre), s.rec_weight(0, post, pre));
        }
    }
    let sums = |r: &Runner| {
        let out = std::sync::Mutex::new(vec![0.0f64; n]);
        r.for_each_rec_row(0, true, |post, row: RowView<'_>| {
            out.lock().unwrap()[post] = row.iter().map(|(_, w)| w).sum();
        });
        out.into_inner().unwrap()
    };
    assert_eq!(sums(&d), sums(&s));
    assert!(SparseRows::from_dense(&d.w_hh_rec[0]) == *s.rec_sparse(0).unwrap());
}

/// A morphology synapse has no weight of its own (the matrices are the only
/// copy): `synapse_weight` reads sparse `w_in`, `w_hh_rec` and `w_out` rows
/// as the dense matrices, for every synapse kind.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[test]
fn synapse_weight_reads_both_storages_alike() {
    let json = small_network(2, false, false, false);
    let d = twin(&json, WeightStorage::Dense);
    let s = twin(&json, WeightStorage::Sparse);
    assert!(s.sparse_in.is_some() && s.rec_is_sparse(0) && s.sparse_out.is_some());
    assert!(!d.morph.synapses.is_empty(), "a morphology");
    assert_eq!(d.morph.synapses.len(), s.morph.synapses.len());
    let mut kinds = std::collections::BTreeSet::new();
    for (a, b) in d.morph.synapses.iter().zip(&s.morph.synapses) {
        let ends = |x: &crate::morphology::Synapse| {
            (x.pre_layer(), x.pre_id(), x.post_layer(), x.post_id())
        };
        assert_eq!(ends(a), ends(b));
        let w = d.synapse_weight(a);
        assert_eq!(w.to_bits(), s.synapse_weight(b).to_bits(), "{:?}", ends(a));
        if w != 0.0 {
            kinds.insert((a.pre_layer(), a.post_layer()));
        }
    }
    // Input, recurrent and output synapses (the sparse kinds) all carried
    // a weight.
    let (in_l, out_l) = d.get_io_layers();
    let layers = d.net.num_hidden_layers as isize;
    assert!(kinds.contains(&(-1, in_l as isize)), "{kinds:?}");
    assert!(
        kinds.contains(&(0, 0)) && kinds.contains(&(1, 1)),
        "{kinds:?}"
    );
    assert!(kinds.contains(&(out_l as isize, layers)), "{kinds:?}");
}

/// The row pull keeps excitation and inhibition apart in the same pass
/// when asked (`SplitDrive`), and the net mode is the plain sum.
#[test]
fn sparse_row_pull_splits_excitation_and_inhibition() {
    use crate::aarnn::sparse::SplitDrive;
    let json = small_network(1, false, false, false);
    let mut s = twin(&json, WeightStorage::Sparse);
    let n = s.rec_dim(0).0;
    s.last_spk_h[0] = Array1::from_elem(n, 1i8);
    // Make every third synapse inhibitory.
    for row in &mut s.rec_sparse_mut(0).unwrap().rows {
        row.with_weights_mut(|_, w| {
            for w in w.iter_mut().step_by(3) {
                *w = -*w;
            }
        });
    }
    let mut checked = 0;
    for j in 0..n {
        let net: f64 = s.sparse_rec_drive(0, j, 0.0f64, false, &[]).unwrap();
        let split: SplitDrive = s
            .sparse_rec_drive(0, j, SplitDrive::default(), false, &[])
            .unwrap();
        let (mut exc, mut inh, mut sum) = (0.0f64, 0.0f64, 0.0f64);
        for (_, w) in s.rec_row(0, j).iter() {
            sum += w;
            if w < 0.0 { inh += w } else { exc += w }
        }
        assert_eq!(net.to_bits(), sum.to_bits(), "net row {j}");
        assert_eq!(
            (split.exc.to_bits(), split.inh.to_bits()),
            (exc.to_bits(), inh.to_bits())
        );
        checked += usize::from(exc > 0.0 && inh < 0.0);
    }
    assert!(checked > 0, "some rows mix excitation and inhibition");
}

/// Graded drive of a sparse matrix can route inhibitory contributions to a
/// separate vector; without it the net drive is unchanged.
#[test]
fn sparse_graded_drive_splits_inhibition_on_request() {
    let mut w = SparseRows::zeros(2, 3);
    w.set(0, 0, 0.5);
    w.set(0, 1, -0.25);
    w.set(1, 1, -1.0);
    w.set(1, 2, 3.0);
    let events = [(0usize, 2.0f64), (1, 4.0)];
    let mut net = Array1::zeros(2);
    assert!(super::sparse::add_graded_drive_sparse(
        &w, None, &events, &mut net, None
    ));
    assert_eq!(net.to_vec(), vec![0.0, -4.0]);
    let (mut exc, mut inh) = (Array1::zeros(2), Array1::zeros(2));
    assert!(super::sparse::add_graded_drive_sparse(
        &w,
        None,
        &events,
        &mut exc,
        Some(&mut inh)
    ));
    assert_eq!(exc.to_vec(), vec![1.0, 0.0]);
    assert_eq!(inh.to_vec(), vec![-1.0, -4.0]);
}

/// Phase 4: `w_in` and `w_out` read alike in both storages, by row and
/// by weight, and the graded sensory entry (`add_graded_drive_in`, the
/// path of graded afferents such as fly photoreceptors) gives the dense
/// drive bit for bit.
#[test]
fn io_rows_and_graded_sensory_drive_read_both_storages_alike() {
    let json = small_network(1, false, false, false);
    let d = twin(&json, WeightStorage::Dense);
    let s = twin(&json, WeightStorage::Sparse);
    assert!(s.sparse_in.is_some() && s.sparse_out.is_some());
    assert_eq!(d.in_dim(), s.in_dim());
    assert_eq!(d.out_dim(), s.out_dim());
    let entries = |r: RowsRef<'_>| r.entries().collect::<Vec<_>>();
    assert_eq!(entries(d.in_rows()), entries(s.in_rows()));
    assert_eq!(entries(d.out_rows()), entries(s.out_rows()));
    let (h, n_s) = d.in_dim();
    for j in 0..h {
        for i in 0..=n_s {
            assert_eq!(bits(d.in_weight(j, i)), bits(s.in_weight(j, i)));
        }
    }
    let (o, h_out) = d.out_dim();
    for k in 0..o {
        for j in 0..=h_out {
            assert_eq!(bits(d.out_weight(k, j)), bits(s.out_weight(k, j)));
        }
    }
    let events: Vec<(usize, f64)> = (0..n_s).map(|i| (i, 0.0354 * (i + 1) as f64)).collect();
    let (mut a, mut b) = (Array1::zeros(h), Array1::zeros(h));
    let any = d.add_graded_drive_in(None, &events, &mut a);
    assert!(any, "the sensory channels reach the ingress layer");
    assert_eq!(any, s.add_graded_drive_in(None, &events, &mut b));
    assert_eq!(
        a.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
        b.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
    );
}

/// Phase 4: seeded resizes of the sensory and output populations (up and
/// down) leave sparse `w_in` and `w_out` equal to the dense matrices, and
/// the resized twins step alike.
#[cfg(feature = "growth3d")]
#[test]
fn sensory_and_output_resizes_match_dense() {
    let json = small_network(1, false, false, false);
    let mut d = twin(&json, WeightStorage::Dense);
    let mut s = twin(&json, WeightStorage::Sparse);
    for (n_s, n_o, seed) in [(9, 7, 7u64), (5, 3, 11)] {
        for r in [&mut d, &mut s] {
            r.resize_sensory_seeded(n_s, seed);
            r.resize_output_seeded(n_o, seed + 1);
        }
        assert_eq!(all_weights(&d), all_weights(&s), "resized to {n_s} x {n_o}");
        assert_eq!((s.in_dim().1, s.out_dim().0), (n_s, n_o));
        assert!(s.sparse_in.is_some() && s.sparse_out.is_some());
    }
    for step in 0..40 {
        let x = input(step, 5);
        d.step(Some(&x));
        s.step(Some(&x));
        assert_eq!(spikes(&d), spikes(&s), "spikes at step {step}");
        assert_eq!(voltages(&d), voltages(&s), "voltages at step {step}");
    }
    assert_eq!(all_weights(&d), all_weights(&s));
}

/// Phase 2: growth (new cells and their synapses), removal and plasticity
/// on a sparse layer give the dense results, step for step.
#[cfg(all(feature = "growth3d", feature = "morpho"))]
mod growth_parity {
    use super::*;

    /// The growth-heavy fixture (growth, pruning, plasticity, homeostat,
    /// neuromodulation) without routed morphology, as connectome imports
    /// run: newborns carry no morphology, so pruning removes them again,
    /// and the network grows and shrinks all run.
    fn growth_heavy_without_morphology() -> String {
        let json = crate::runner::ownership_tests::growth_heavy_snapshot();
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["net"]["use_morphology"] = false.into();
        v["net"]["morpho_growth_enabled"] = false.into();
        v["net"]["use_aarnn_delays"] = false.into();
        v.to_string()
    }

    #[test]
    fn growth_removal_and_plasticity_match_dense() {
        let json = growth_heavy_without_morphology();
        let changes = assert_parity(&json, 400, 25);
        assert!(
            changes >= 2,
            "the network grew and shrank ({changes} size changes)"
        );
    }

    /// A single-layer network that grows quickly in layer 0.
    fn fast_growing_layer_zero() -> String {
        let json = small_network(1, true, true, false);
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["net"]["saturation_threshold"] = 0.01.into();
        v["net"]["saturation_window_ms"] = 10.0.into();
        v["net"]["growth_cooldown_ms"] = 0.0.into();
        v["net"]["global_growth_cooldown_ms"] = 0.0.into();
        v["net"]["spontaneous_neuron_interval_ms"] = 15.0.into();
        v.to_string()
    }

    /// A single-layer network growing in layer 0 (the connectome case):
    /// newborns get `w_in` rows and `w_out` columns as well as recurrent
    /// synapses.
    #[test]
    fn layer_zero_growth_matches_dense() {
        let changes = assert_parity(&fast_growing_layer_zero(), 300, 25);
        assert!(changes >= 1, "layer 0 grew ({changes} size changes)");
    }

    /// Each matrix keeps its own storage: sparse recurrence with dense
    /// I/O, and dense recurrence with sparse I/O, grow and learn as the
    /// dense network does.
    #[test]
    fn mixed_storage_grows_like_dense() {
        let json = fast_growing_layer_zero();
        // The conversions restart the presence ledger; so does the
        // reference's, so both count presence from the same point.
        let reference = || {
            let mut d = twin(&json, WeightStorage::Dense);
            d.flush_connection_presence();
            d.reset_presence_ledger();
            d
        };
        let mut rec_only = twin(&json, WeightStorage::Dense);
        rec_only.rec_to_sparse(0);
        assert_eq!(storage_of(&rec_only), (false, vec![true], false));
        let changes = assert_runners_match(reference(), rec_only, 200, 25);
        assert!(changes >= 1, "sparse recurrence, dense I/O: grew");
        let mut io_only = twin(&json, WeightStorage::Dense);
        io_only.io_to_sparse();
        assert_eq!(storage_of(&io_only), (true, vec![false], true));
        let changes = assert_runners_match(reference(), io_only, 200, 25);
        assert!(changes >= 1, "dense recurrence, sparse I/O: grew");
    }

    /// M7.2b: dense-stored networks whose matrices load sparse by their
    /// density grow, prune and learn exactly as their dense forms, step
    /// for step (spikes, voltages, sizes, weights, presence, long-term
    /// connections).
    #[test]
    fn matrices_sparse_by_density_grow_and_learn_like_dense() {
        for (name, json, steps) in [
            ("layer 0 growth", fast_growing_layer_zero(), 300),
            ("growth and removal", growth_heavy_without_morphology(), 400),
        ] {
            let d = density_twin(&json, 0.0, 0);
            let s = density_twin(&json, EVERY_MATRIX, 0);
            assert!(
                s.net.weight_storage.is_dense(),
                "{name}: the setting is kept"
            );
            // Every matrix with cells: an empty one (no sensory channels,
            // no outputs) has no density and keeps its storage.
            let layers = s.w_hh_rec.len();
            let (rows_in, cols_in) = s.in_dim();
            let (rows_out, cols_out) = s.out_dim();
            let expected = (
                rows_in * cols_in > 0,
                vec![true; layers],
                rows_out * cols_out > 0,
            );
            assert_eq!(storage_of(&s), expected, "{name}");
            let changes = assert_runners_match(d, s, steps, 25);
            assert!(
                changes >= 1,
                "{name}: the network grew ({changes} size changes)"
            );
        }
    }
}

// ------------------------------------------------- storage by density (M7.2b)

/// A density threshold above any matrix's (fewer non-zero cells than 101 %
/// of its cells): every `w_in`, recurrent and `w_out` matrix loads sparse.
const EVERY_MATRIX: f64 = 1.01;

/// `json` restored under dense storage with the density rule at `max` (0:
/// off) from `min_bytes` dense.
fn density_twin(json: &str, max: f64, min_bytes: u64) -> Runner {
    let mut v: serde_json::Value = serde_json::from_str(json).expect("snapshot json");
    v["net"]["weight_storage"] = serde_json::to_value(WeightStorage::Dense).expect("storage");
    v["net"]["weight_storage_sparse_density_max"] = max.into();
    v["net"]["weight_storage_density_min_bytes"] = min_bytes.into();
    reimport(&v.to_string())
}

/// A runner restored from `text` (as `twin`, keeping its storage).
fn reimport(text: &str) -> Runner {
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.import_network_json(text).expect("import");
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    r.set_morpho_async(false);
    r
}

/// M7.2b: a dense-stored network whose matrices load sparse by their
/// density runs exactly as its dense form, step for step (one and two
/// hidden layers, plasticity on, graded transmission). Growth: see
/// `growth_parity::matrices_sparse_by_density_grow_and_learn_like_dense`.
#[test]
fn a_layer_sparse_by_density_steps_like_its_dense_form() {
    for (layers, graded) in [(1, false), (2, false), (1, true)] {
        let json = small_network(layers, false, true, graded);
        let d = density_twin(&json, 0.0, 0);
        let s = density_twin(&json, EVERY_MATRIX, 0);
        assert!(
            !d.any_sparse_weights(),
            "the rule off keeps every matrix dense"
        );
        assert!(s.net.weight_storage.is_dense(), "the setting is kept");
        // Every recurrent matrix the network stores (a network without
        // growth keeps its profile's layers).
        let stored = s.w_hh_rec.len();
        assert_eq!(storage_of(&s), (true, vec![true; stored], true));
        assert_runners_match(d, s, 120, 20);
    }
}

/// With the defaults (5 %, from 64 MiB) BANC v888's recurrent matrix
/// (18,189 x 18,189, no synapse) loads sparse, and so does one at 4 %; one
/// at 6 %, one of unknown synapses, one under 64 MiB and any under routed
/// morphology keep their storage.
#[test]
fn the_default_density_rule_takes_large_nearly_empty_matrices_only() {
    let mut net = NetworkConfig::default();
    net.use_morphology = false;
    let banc = (18_189, 18_189);
    let cells = 18_189u64 * 18_189;
    let by_density = |net: &NetworkConfig, shape, synapses| {
        sparse::sparse_by_density(net, shape, synapses, true)
    };
    assert!(by_density(&net, banc, Some(0)));
    assert!(by_density(&net, banc, Some(cells * 4 / 100)));
    assert!(!by_density(&net, banc, Some(cells * 6 / 100)));
    assert!(!by_density(&net, banc, None), "synapses unknown: as stored");
    // 64 MiB is 2,896.3 cells square.
    assert!(!by_density(&net, (2_896, 2_896), Some(0)));
    assert!(by_density(&net, (2_897, 2_897), Some(0)));
    let mut morphology = net.clone();
    morphology.use_morphology = true;
    assert!(!by_density(&morphology, banc, Some(0)));
    let mut off = net.clone();
    off.weight_storage_sparse_density_max = 0.0;
    assert!(!by_density(&off, banc, Some(0)));
}

/// The density decides strictly below the threshold, from the minimum
/// size, and never for a network whose features sparse layers do not run
/// (its import still succeeds, dense). A network sparse by density
/// re-imports its own snapshot (CSR, dense storage) sparse; the metadata
/// knows that one, and charges a matrix whose density only the import
/// counts (dense `data`) as dense, more than the import holds.
#[test]
fn density_decides_storage_below_its_threshold_from_its_size() {
    let json = small_network(1, false, true, false);
    let d = density_twin(&json, 0.0, 0);
    let (rows, cols) = d.w_hh_rec[0].dim();
    let nonzero = d.w_hh_rec[0].iter().filter(|&&w| w != 0.0).count();
    let density = nonzero as f64 / (rows * cols) as f64;
    assert!(
        density > 0.05 && density < 0.95,
        "fixture density {density}"
    );
    let bytes = (rows * cols * 8) as u64;
    assert!(density_twin(&json, density * 1.001, 0).rec_is_sparse(0));
    assert!(!density_twin(&json, density * 0.999, 0).rec_is_sparse(0));
    assert!(density_twin(&json, EVERY_MATRIX, bytes).rec_is_sparse(0));
    assert!(!density_twin(&json, EVERY_MATRIX, bytes + 1).rec_is_sparse(0));

    let edited = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut v: serde_json::Value = serde_json::from_str(&json).expect("json");
        edit(&mut v);
        v.to_string()
    };
    let morphology = edited(&|v| v["net"]["use_morphology"] = true.into());
    let r = density_twin(&morphology, EVERY_MATRIX, 0);
    assert!(
        !r.any_sparse_weights() && r.net.use_morphology,
        "routed morphology: dense"
    );
    #[cfg(feature = "growth3d")]
    {
        let rewiring = |v: &mut serde_json::Value| {
            v["net"]["aarnn_import_topology_rewire_enabled"] = true.into();
            v["net"]["aarnn_import_topology_rewire_keep_fraction"] = 0.8.into();
        };
        let file = edited(&|v| {
            rewiring(v);
            v["runtime_state"] = serde_json::Value::Null;
        });
        assert!(
            !density_twin(&file, EVERY_MATRIX, 0).any_sparse_weights(),
            "import rewiring of a network file: dense"
        );
        let stepped = edited(&|v| rewiring(v));
        assert!(
            density_twin(&stepped, EVERY_MATRIX, 0).rec_is_sparse(0),
            "with runtime state, rewiring does not run"
        );
    }

    // A configuration turning routed morphology on is refused, as for any
    // sparse layer, and the network keeps running as it was.
    let mut s = density_twin(&json, EVERY_MATRIX, 0);
    let mut cfg = s.net.clone();
    cfg.use_morphology = true;
    assert!(!s.apply_config(cfg));
    assert!(!s.net.use_morphology && s.rec_is_sparse(0));

    // Its own snapshot: CSR under dense storage, re-imported sparse.
    let text = serde_json::to_string(&s.snapshot()).expect("snapshot json");
    let back = reimport(&text);
    assert!(back.rec_is_sparse(0) && back.net.weight_storage.is_dense());
    assert_eq!(all_weights(&back), all_weights(&s));
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert!(meta.loads_sparse() && !meta.loads_sparse_by_storage());
    assert!(!decode(&text).loads_sparse(), "by its storage: dense");
    let estimate = estimate_runner_memory(&meta, text.len() as u64);
    assert!(estimate.steady > connection_heap_bytes(&back));

    // Dense `data`: the metadata counts its synapses as the import does, and
    // charges the sparse rows the import holds.
    let dense_text = |max: f64| {
        let mut v: serde_json::Value = serde_json::from_str(&json).expect("json");
        v["net"]["weight_storage_sparse_density_max"] = max.into();
        v["net"]["weight_storage_density_min_bytes"] = 0.into();
        v.to_string()
    };
    let (on, off) = (dense_text(EVERY_MATRIX), dense_text(0.0));
    let meta_on = decode_snapshot_metadata_from_slice(on.as_bytes()).expect("metadata");
    let meta_off = decode_snapshot_metadata_from_slice(off.as_bytes()).expect("metadata");
    assert!(meta_on.loads_sparse() && !meta_off.loads_sparse());
    assert_eq!(meta_on.w_hh_rec[0].known_synapses(), Some(nonzero as u64));
    assert!(meta_on.loads_sparse_by_density(rows, cols, nonzero as u64));
    let charge = estimate_runner_memory_breakdown(&meta_on, on.len() as u64)
        .matrices
        .into_iter()
        .find(|m| m.name == "w_hh_rec[0]")
        .expect("w_hh_rec[0]");
    assert!(charge.loads_sparse && !charge.csr);
    assert_eq!(charge.synapses, nonzero as u64);
    let loaded = reimport(&on);
    assert!(loaded.rec_is_sparse(0));
    assert!(
        estimate_runner_memory(&meta_on, on.len() as u64).steady > connection_heap_bytes(&loaded)
    );
}

/// Review of M7.2b: a density-sparse runner exports its matrix as CSR under
/// dense storage. The current metadata charges it sparse, but a worker that
/// predates the density rule loads it dense. Its estimate
/// (`LOAD_MEMORY_MODEL_DENSITY_SPARSE` absent) charges that matrix dense, so
/// an orchestrator can declare it what that worker allocates.
#[test]
fn a_worker_without_the_density_rule_is_charged_the_matrix_dense() {
    let json = small_network(1, false, true, false);
    let s = density_twin(&json, EVERY_MATRIX, 0);
    assert!(s.rec_is_sparse(0));
    let text = serde_json::to_string(&s.snapshot()).expect("snapshot json");
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert!(meta.loads_sparse() && !meta.loads_sparse_by_storage());
    let payload = text.len() as u64;
    let item = |model: u32, wanted: &str| {
        estimate_runner_memory_breakdown_for(&meta, payload, model)
            .steady
            .iter()
            .find(|(item, _)| *item == wanted)
            .map_or(0, |&(_, bytes)| bytes)
    };
    let without = LOAD_MEMORY_MODEL_IMPORT_SHELL;
    let rec = meta.w_hh_rec[0];
    let rec_dense = (rec.rows * rec.cols * 8) as u64;
    assert!(rec_dense > 0);
    assert!(
        item(without, BREAKDOWN_DENSE_WEIGHTS)
            >= item(LOAD_MEMORY_MODEL_CURRENT, BREAKDOWN_DENSE_WEIGHTS) + rec_dense
    );
    assert!(item(LOAD_MEMORY_MODEL_CURRENT, "sparse weight rows") > 0);
    assert_eq!(item(without, "sparse weight rows"), 0);
    for model in [without, LOAD_MEMORY_MODEL_LEGACY] {
        let older = estimate_runner_memory_for(&meta, payload, model);
        let current = estimate_runner_memory(&meta, payload);
        // At least the current path's peak, by construction: on this small,
        // dense fixture (a third of its cells) the sparse path is charged
        // more, its morphology included.
        assert!(older.import_peak >= current.import_peak, "model {model}");
        assert!(older.steady >= current.steady, "model {model}");
    }
}

/// Second review of the stack, finding 5: the peak a worker is charged is
/// the largest of its paths' peaks, each on its own path's estimate. The
/// peak (`load_peak_with_text`) is the text beside the decoded snapshot,
/// or the import, whichever is higher: it rises with each figure, so the
/// largest path's peak is the most any mix of the paths' figures gives.
#[test]
fn a_worker_is_charged_its_largest_paths_peak() {
    let a = RunnerMemoryEstimate {
        steady: 10,
        import_peak: 100,
        export_peak: 0,
        decoded: 40,
    };
    let b = RunnerMemoryEstimate {
        steady: 60,
        import_peak: 105,
        export_peak: 0,
        decoded: 20,
    };
    let payload = 80;
    assert_eq!(a.load_peak_with_text(payload), 120, "the text phase");
    assert_eq!(b.load_peak_with_text(payload), 105, "the import");

    let json = small_network(1, false, true, false);
    let s = density_twin(&json, EVERY_MATRIX, 0);
    for text in [
        json.clone(),
        serde_json::to_string(&s.snapshot()).expect("snapshot json"),
    ] {
        let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
        let payload = text.len() as u64;
        for model in [
            LOAD_MEMORY_MODEL_LEGACY,
            LOAD_MEMORY_MODEL_IMPORT_SHELL,
            LOAD_MEMORY_MODEL_DENSITY_SPARSE,
            LOAD_MEMORY_MODEL_CURRENT,
        ] {
            let paths: Vec<u64> = (0..=LOAD_MEMORY_MODEL_CURRENT)
                .filter(|&path| path & model == model)
                .map(|path| {
                    estimate_runner_memory_breakdown_for(&meta, payload, path)
                        .estimate()
                        .worker_load_peak(payload)
                })
                .collect();
            let charged = worker_load_peak_for(&meta, payload, model);
            assert_eq!(Some(charged), paths.iter().copied().max(), "model {model}");
            assert!(
                charged
                    >= estimate_runner_memory_for(&meta, payload, model).worker_load_peak(payload),
                "model {model}"
            );
            assert!(
                charged >= worker_load_peak_for(&meta, payload, LOAD_MEMORY_MODEL_CURRENT),
                "fewer bits are never charged less (model {model})"
            );
        }
    }
}

/// Second review of the stack, finding 6: a presence matrix given as dense
/// `data` is decoded dense whichever way its weights load. A snapshot whose
/// matrices load sparse by their density is charged the decoded presence
/// as one whose matrices load dense.
#[test]
fn dense_presence_is_charged_when_its_weights_load_sparse() {
    let json = small_network(1, false, true, false);
    let dense_text = |max: f64| {
        let mut v: serde_json::Value = serde_json::from_str(&json).expect("json");
        v["net"]["weight_storage_sparse_density_max"] = max.into();
        v["net"]["weight_storage_density_min_bytes"] = 0.into();
        v.to_string()
    };
    let (on, off) = (dense_text(EVERY_MATRIX), dense_text(0.0));
    let meta_on = decode_snapshot_metadata_from_slice(on.as_bytes()).expect("metadata");
    let meta_off = decode_snapshot_metadata_from_slice(off.as_bytes()).expect("metadata");
    assert!(meta_on.loads_sparse() && !meta_off.loads_sparse());

    // Every presence matrix's counters, as `u32` vectors grown by doubling.
    let v: serde_json::Value = serde_json::from_str(&json).expect("json");
    let presence = [&v["p_in"], &v["p_out"]].into_iter().chain(
        ["p_fwd", "p_bwd", "p_rec"]
            .into_iter()
            .filter_map(|k| v[k].as_array())
            .flatten(),
    );
    let expected: u64 = presence
        .filter_map(|p| p["data"].as_array())
        .map(|data| match data.len() as u64 {
            0 => 0,
            n => n.next_power_of_two() * 4,
        })
        .sum();
    assert!(expected > 0, "the fixture stores dense presence");
    assert_eq!(meta_on.presence_dense_decoded_bytes, expected);
    assert_eq!(meta_off.presence_dense_decoded_bytes, expected);

    let decoded = |meta: &SnapshotMetadata, text: &str| {
        estimate_runner_memory_breakdown(meta, text.len() as u64)
            .import_decoded
            .into_iter()
            .find(|(item, _)| *item == "decoded dense weights and presence")
            .map(|(_, bytes)| bytes)
            .expect("decoded item")
    };
    let charged_on = decoded(&meta_on, &on);
    assert!(charged_on >= expected);
    assert_eq!(
        charged_on,
        decoded(&meta_off, &off),
        "the same dense data is decoded"
    );
}

/// The census of a section the metadata pass does not model item by item
/// (`DecodedFootprint`) charges what its decode gives it by the rules its
/// documentation gives, the same streamed as from a value already decoded.
#[test]
fn the_decoded_footprint_charges_a_skipped_section() {
    let footprint = |json: &str| {
        let streamed: DecodedFootprint = serde_json::from_str(json).expect("census");
        let value: serde_json::Value = serde_json::from_str(json).expect("value");
        assert_eq!(streamed, DecodedFootprint::of_value(&value), "{json}");
        streamed.bytes()
    };
    assert_eq!(footprint("1.5"), 8);
    // An absent `Option` of a vector or a string takes their header.
    assert_eq!(footprint("null"), 24);
    assert_eq!(footprint("\"abc\""), 24 + 3);
    assert_eq!(footprint("[]"), 24);
    // Five numbers: a header and room for eight.
    assert_eq!(footprint("[1, 2, 3, 4, 5]"), 24 + 8 * 8);
    // Some of them `null`: `Option`s, a tag each.
    assert_eq!(footprint("[1.5, null, 2.5]"), 24 + 4 * 16);
    assert_eq!(footprint("[null, null]"), 24 + 4 * 24);
    // An object outside any collection: the larger of a struct (its fields
    // inline) and a map, here the map: two entries in four buckets of a
    // 24-byte key beside the largest value and a control byte, then 16
    // control bytes, the keys and the values' heaps.
    assert_eq!(
        footprint(r#"{"x": 1.0, "y": [1, 2]}"#),
        48 + 4 * (24 + 24 + 1) + 16 + 2 + 4 * 8
    );
    // Integer keys: a map wherever it is.
    assert_eq!(
        footprint(r#"{"1": 1, "2": 2, "30": 3}"#),
        48 + 4 * (24 + 8 + 1) + 16 + 4
    );
    // A vector of objects with the same keys: structs, the largest in
    // every slot with its margin, its fields' heaps beneath.
    assert_eq!(
        footprint(r#"[{"x": 1.0, "y": [1, 2]}]"#),
        24 + 4 * (8 + 24 + 8) + 4 * 8
    );
    assert_eq!(
        footprint(r#"[{"a": 1, "b": "xy"}, {"a": 2, "b": "z"}]"#),
        24 + 4 * (8 + 24 + 8) + 3
    );
    // With different keys too: structs that leave a default field out
    // (`skip_serializing_if`), the largest in every slot.
    assert_eq!(
        footprint(r#"[{"a": 1}, {"a": 1, "b": "xy"}]"#),
        24 + 4 * (8 + 24 + 8) + 2
    );
    // A struct nested in a struct in a collection is a struct.
    assert_eq!(footprint(r#"[{"p": {"x": 1, "y": 2}}]"#), 24 + 4 * (16 + 8));

    // A snapshot's stored morphology and other unmodelled sections are
    // counted, and the decoded phase charges them.
    let json = small_network(1, false, true, false);
    let mut v: serde_json::Value = serde_json::from_str(&json).expect("json");
    let morph = serde_json::json!({"segments": vec![[0.5f32; 3]; 1000]});
    v["runtime_state"]["morph"] = morph.clone();
    v["topo"] = serde_json::json!({"positions": vec![[0.25f64; 3]; 500]});
    let text = v.to_string();
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert!(meta.stores_morphology);
    // Each point: a vector of three, room for four.
    let segments = 24 + 1024 * 24 + 1000 * 4 * 8;
    assert_eq!(meta.decoded_morph_bytes, footprint(&morph.to_string()));
    assert!(meta.decoded_morph_bytes >= segments as u64);
    assert!(meta.decoded_rest_bytes >= (24 + 512 * 24 + 500 * 4 * 8) as u64);
    let estimate = estimate_runner_memory(&meta, text.len() as u64);
    assert!(estimate.decoded >= meta.decoded_morph_bytes + meta.decoded_rest_bytes);
    assert!(
        estimate.load_peak_with_text(text.len() as u64) >= estimate.decoded + text.len() as u64
    );
}

/// The step's per-cell passes on Rayon (graded release and the sparse
/// graded drive, the synaptic filter, short-term plasticity, threshold and
/// homeostat decay, active dendrites, the sparse row walks) give the serial
/// state bit for bit, in fixed blocks of `SPARSE_ROW_BLOCK` cells (8 in
/// tests, so these 24-cell layers run several), on a sparse network with
/// growth and plasticity on. Each runner steps under its own forced
/// decision; the whole snapshot is compared after every step.
#[cfg(feature = "parallel")]
#[test]
fn parallel_per_cell_passes_match_serial() {
    struct Forced(Option<SimParallelStatus>);
    impl Forced {
        fn set(status: SimParallelStatus) -> Self {
            Self(FORCED_SIM_PARALLEL.with(|f| f.replace(Some(status))))
        }
    }
    impl Drop for Forced {
        fn drop(&mut self) {
            FORCED_SIM_PARALLEL.with(|f| f.set(self.0));
        }
    }
    let parallel = SimParallelStatus {
        enabled: true,
        worker_budget: 2,
        max_workers: 2,
        ramp_ratio: 1.0,
        health_ratio: 1.0,
        light_neuron_threshold: 1,
        heavy_neuron_threshold: 1,
        matrix_ops_threshold: usize::MAX,
    };
    let mut v: serde_json::Value =
        serde_json::from_str(&small_network(2, true, true, true)).expect("json");
    let bio = &mut v["net"]["aarnn_bio"];
    bio["stp_enabled"] = true.into();
    bio["adaptive_threshold_enabled"] = true.into();
    bio["dendritic_active_enabled"] = true.into();
    bio["homeostasis_gain"] = 0.05.into();
    let json = v.to_string();
    let mut serial = twin(&json, WeightStorage::Sparse);
    let mut par = twin(&json, WeightStorage::Sparse);
    assert!(par.any_sparse_weights());
    let state = |r: &Runner| serde_json::to_string(&r.snapshot()).expect("snapshot");
    let n_in = serial.net.num_sensory_neurons;
    let mut spiked = 0usize;
    for step in 0..200 {
        let x = input(step, n_in);
        {
            let _serial = Forced::set(SimParallelStatus::default());
            serial.step(Some(&x));
        }
        {
            let _parallel = Forced::set(parallel);
            par.step(Some(&x));
        }
        spiked += serial
            .last_spk_h
            .iter()
            .map(|s| s.iter().filter(|&&b| b != 0).count())
            .sum::<usize>();
        assert_eq!(spikes(&serial), spikes(&par), "spikes at step {step}");
        assert_eq!(state(&serial), state(&par), "state at step {step}");
    }
    assert!(spiked > 0, "the comparison saw activity");
}

// ------------------------------------------------ snapshot format

/// A CSR matrix is written without `data`, so a binary from before CSR
/// snapshots (whose `Matrix2` needs `data`) refuses the file instead of
/// loading an all-zero brain. Dense matrices are written as before, and
/// only a snapshot holding CSR carries `format_version`.
#[test]
fn csr_snapshot_matrices_carry_no_data_key() {
    /// `Matrix2` / `Matrix2U32` as binaries before CSR snapshots read them.
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct LegacyMatrix<T> {
        rows: usize,
        cols: usize,
        data: Vec<T>,
    }
    let json = small_network(1, false, false, false);
    let v = serde_json::to_value(twin(&json, WeightStorage::Sparse).snapshot()).unwrap();
    assert_eq!(v["format_version"], sparse::SNAPSHOT_FORMAT_CSR);
    let csr = [
        &v["w_in"],
        &v["w_hh_rec"][0],
        &v["w_out"],
        &v["p_in"],
        &v["p_rec"][0],
        &v["p_out"],
    ];
    for (k, m) in csr.into_iter().enumerate() {
        assert!(m.get("csr").is_some(), "matrix {k} is CSR");
        assert!(m.get("data").is_none(), "matrix {k} has no `data`");
        let refused = if k < 3 {
            serde_json::from_value::<LegacyMatrix<f64>>(m.clone()).err()
        } else {
            serde_json::from_value::<LegacyMatrix<u32>>(m.clone()).err()
        };
        let refused = refused.expect("a legacy reader refuses the matrix");
        assert!(
            refused.to_string().contains("missing field `data`"),
            "{refused}"
        );
    }
    // This binary reads it back as the same sparse network.
    let mut r = twin(&v.to_string(), WeightStorage::Sparse);
    assert!(r.sparse_in.is_some() && r.rec_is_sparse(0) && r.sparse_out.is_some());
    r.step(Some(&input(0, r.net.num_sensory_neurons)));

    // A dense snapshot is unchanged: `data`, no `csr`, no format.
    let d = serde_json::to_value(twin(&json, WeightStorage::Dense).snapshot()).unwrap();
    assert!(d.get("format_version").is_none());
    for m in [&d["w_in"], &d["w_hh_rec"][0], &d["w_out"], &d["p_rec"][0]] {
        assert!(m["data"].is_array() && m.get("csr").is_none());
    }
    let reread: Matrix2 = serde_json::from_value(d["w_hh_rec"][0].clone()).unwrap();
    assert_eq!(serde_json::to_value(&reread).unwrap(), d["w_hh_rec"][0]);

    // A matrix with neither form, or a newer format, is refused.
    let bare = serde_json::json!({ "rows": 2, "cols": 2 });
    let err = serde_json::from_value::<Matrix2>(bare)
        .err()
        .expect("refused");
    assert!(
        err.to_string().contains("neither `data` nor `csr`"),
        "{err}"
    );
    let mut newer = v.clone();
    newer["format_version"] = (sparse::SNAPSHOT_FORMAT_VERSION + 1).into();
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    let err = r
        .import_network_json(&newer.to_string())
        .err()
        .expect("refused");
    assert!(
        format!("{err:#}").contains("newer than this binary reads"),
        "{err:#}"
    );
}

/// A built network with routed morphology keeps its weights dense when
/// sparse (or auto) storage is asked for, and records `dense`, so its own
/// snapshot re-imports (it was refused: sparse matrices with morphology).
#[test]
fn ignored_sparse_request_is_recorded_as_dense() {
    for storage in [WeightStorage::Sparse, WeightStorage::Auto] {
        let mut net = NetworkConfig::default();
        net.num_sensory_neurons = 6;
        net.num_output_neurons = 4;
        net.num_hidden_layers = 1;
        net.max_layers = 1;
        net.num_hidden_per_layer_initial = 24;
        net.p_hidden = 0.3;
        net.use_morphology = true;
        net.weight_storage = storage;
        // Auto: every matrix is over the dense budget.
        net.weight_storage_dense_max_bytes = 0;
        let r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        assert!(!r.any_sparse_weights(), "{storage:?}: kept dense");
        assert_eq!(r.net.weight_storage, WeightStorage::Dense, "{storage:?}");
        let json = serde_json::to_string(&r.snapshot()).expect("snapshot");
        let mut back = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        back.import_network_json(&json)
            .unwrap_or_else(|e| panic!("{storage:?}: own snapshot re-imports: {e:#}"));
        assert!(!back.any_sparse_weights());
        assert_eq!(back.net.weight_storage, WeightStorage::Dense);
    }
}

/// `apply_config` refuses to turn on routed morphology for a runner with
/// sparse layers (the next step indexed the empty dense placeholder, and
/// layer 0 lost its recurrent drive): the old configuration stays and the
/// runner steps as its untouched twin does.
#[test]
fn apply_config_refuses_morphology_for_sparse_layers() {
    let json = small_network(1, false, false, false);
    let mut kept = twin(&json, WeightStorage::Sparse);
    let mut refused = twin(&json, WeightStorage::Sparse);
    let mut cfg = refused.net.clone();
    cfg.use_morphology = true;
    cfg.aarnn_neuromod_decay = 0.5;
    assert!(!refused.apply_config(cfg), "the caller is told");
    assert!(!refused.net.use_morphology, "morphology stays off");
    assert_eq!(
        refused.net.aarnn_neuromod_decay,
        kept.net.aarnn_neuromod_decay
    );
    assert!(refused.rec_is_sparse(0));
    let n_in = kept.net.num_sensory_neurons;
    let mut spiked = 0usize;
    for step in 0..60 {
        let x = input(step, n_in);
        kept.step(Some(&x));
        refused.step(Some(&x));
        assert_eq!(spikes(&kept), spikes(&refused), "spikes at step {step}");
        assert_eq!(
            voltages(&kept),
            voltages(&refused),
            "voltages at step {step}"
        );
        spiked += kept.last_spk_h[0].iter().filter(|&&s| s != 0).count();
    }
    assert!(spiked > 0, "the comparison saw activity");

    // A dense runner takes the same configuration.
    let mut dense = twin(&json, WeightStorage::Dense);
    let mut cfg = dense.net.clone();
    cfg.use_morphology = true;
    assert!(dense.apply_config(cfg));
    assert!(dense.net.use_morphology);
}

/// A refused import (sparse layers next to routed morphology, or a
/// rewiring import) leaves the runner exactly as it was: configuration,
/// labels, weights and state.
#[test]
fn refused_import_leaves_the_runner_unchanged() {
    let json = small_network(1, false, false, false);
    let mut r = twin(&json, WeightStorage::Dense);
    r.connectome_labels = Some(serde_json::json!({"dataset": "kept"}));
    let before = serde_json::to_value(r.snapshot()).expect("snapshot");
    let mut v: serde_json::Value = serde_json::from_str(&json).expect("json");
    v["net"]["weight_storage"] = serde_json::to_value(WeightStorage::Sparse).expect("storage");
    v["connectome_labels"] = serde_json::json!({"dataset": "refused"});
    v["net"]["num_hidden_per_layer_initial"] = 7.into();
    let mut refused = Vec::new();
    let mut morphology = v.clone();
    morphology["net"]["use_morphology"] = true.into();
    refused.push(("routed morphology", morphology));
    #[cfg(feature = "growth3d")]
    {
        let mut rewiring = v.clone();
        rewiring["runtime_state"] = serde_json::Value::Null;
        rewiring["net"]["aarnn_import_topology_rewire_enabled"] = true.into();
        rewiring["net"]["aarnn_import_topology_rewire_keep_fraction"] = 0.78.into();
        refused.push(("import topology rewiring", rewiring));
    }
    for (reason, v) in refused {
        let err = r
            .import_network_json(&v.to_string())
            .err()
            .unwrap_or_else(|| panic!("{reason}: refused"));
        assert!(format!("{err:#}").contains(reason), "{err:#}");
        assert_eq!(
            serde_json::to_value(r.snapshot()).expect("snapshot"),
            before,
            "{reason}: the runner is unchanged"
        );
    }
}

/// A configuration import keeps the weights: for sparse layers it refuses
/// routed morphology and keeps the configuration. A sparse request next to
/// morphology, applied or imported on a dense runner, is recorded dense, so
/// the runner's snapshots re-import.
#[test]
fn config_paths_apply_the_sparse_rules() {
    let json = small_network(1, false, false, false);
    let mut s = twin(&json, WeightStorage::Sparse);
    let before = serde_json::to_value(&s.net).expect("net");
    let mut cfg = s.net.clone();
    cfg.use_morphology = true;
    cfg.aarnn_neuromod_decay = 0.5;
    let err = s
        .import_config_json(&serde_json::to_string(&cfg).expect("cfg"))
        .err()
        .expect("refused");
    assert!(format!("{err:#}").contains("routed morphology"), "{err:#}");
    assert_eq!(serde_json::to_value(&s.net).expect("net"), before);
    assert!(s.rec_is_sparse(0));

    let mut cfg = twin(&json, WeightStorage::Dense).net.clone();
    cfg.use_morphology = true;
    cfg.weight_storage = WeightStorage::Sparse;
    let mut applied = twin(&json, WeightStorage::Dense);
    assert!(applied.apply_config(cfg.clone()));
    let mut imported = twin(&json, WeightStorage::Dense);
    imported
        .import_config_json(&serde_json::to_string(&cfg).expect("cfg"))
        .expect("config import");
    for r in [&applied, &imported] {
        assert!(r.net.use_morphology);
        assert_eq!(r.net.weight_storage, WeightStorage::Dense);
        let mut back = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        back.import_network_json(&serde_json::to_string(&r.snapshot()).expect("snapshot"))
            .unwrap_or_else(|e| panic!("own snapshot re-imports: {e:#}"));
        assert!(!back.any_sparse_weights());
    }
}

/// Import rewiring has no sparse form (review finding 5): a designed
/// network the import would rewire (the flag on, no runtime state) is
/// refused sparse and rewired dense. With runtime state, or with the
/// identity parameters, the sparse import goes ahead.
#[cfg(feature = "growth3d")]
#[test]
fn sparse_import_refuses_topology_rewiring() {
    let import = |json: &str, storage: WeightStorage| -> anyhow::Result<Runner> {
        let mut v: serde_json::Value = serde_json::from_str(json)?;
        v["net"]["weight_storage"] = serde_json::to_value(storage)?;
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.import_network_json(&v.to_string())?;
        Ok(r)
    };
    let synapses = |r: &Runner| -> usize {
        let weights = all_weights(r);
        weights
            .iter()
            .map(|(_, _, w)| w.iter().filter(|&&b| b != 0).count())
            .sum()
    };
    let mut v: serde_json::Value =
        serde_json::from_str(&small_network(1, false, false, false)).expect("json");
    v["runtime_state"] = serde_json::Value::Null;
    let plain = v.to_string();
    v["net"]["aarnn_import_topology_rewire_enabled"] = true.into();
    v["net"]["aarnn_import_topology_rewire_keep_fraction"] = 0.78.into();
    v["net"]["aarnn_import_topology_rewire_region_bias"] = 0.24.into();
    v["net"]["aarnn_distance_attenuation_per_unit"] = 0.2.into();
    let rewired = v.to_string();

    let err = import(&rewired, WeightStorage::Sparse)
        .err()
        .expect("refused");
    assert!(
        format!("{err:#}").contains("import topology rewiring"),
        "{err:#}"
    );
    let dense = import(&rewired, WeightStorage::Dense).expect("dense import");
    let whole = import(&plain, WeightStorage::Dense).expect("dense import");
    assert!(
        synapses(&dense) < synapses(&whole),
        "the dense import rewired"
    );

    // Identity parameters change nothing: the sparse import goes ahead.
    v["net"]["aarnn_import_topology_rewire_keep_fraction"] = 1.0.into();
    v["net"]["aarnn_import_topology_rewire_region_bias"] = 0.0.into();
    v["net"]["aarnn_distance_attenuation_per_unit"] = 0.0.into();
    let r = import(&v.to_string(), WeightStorage::Sparse).expect("identity rewiring");
    assert!(r.rec_is_sparse(0));
    assert_eq!(synapses(&r), synapses(&whole));

    // A resumed snapshot (runtime state) is never rewired.
    let mut resumed: serde_json::Value =
        serde_json::from_str(&small_network(1, false, false, false)).expect("json");
    resumed["net"]["aarnn_import_topology_rewire_enabled"] = true.into();
    resumed["net"]["aarnn_import_topology_rewire_keep_fraction"] = 0.78.into();
    let r = import(&resumed.to_string(), WeightStorage::Sparse).expect("resumed import");
    assert!(r.rec_is_sparse(0));
}

// ------------------------------------------------- production load

/// A small sparse network (growth and plasticity on) after 40 steps, and
/// its CSR snapshot (weights and presence counters as CSR).
fn stepped_sparse_snapshot() -> (Runner, String) {
    let mut s = twin(&small_network(1, true, true, false), WeightStorage::Sparse);
    for step in 0..40 {
        s.step(Some(&input(step, s.net.num_sensory_neurons)));
    }
    let text = serde_json::to_string(&s.snapshot()).expect("snapshot json");
    (s, text)
}

fn decode(text: &str) -> Snapshot {
    decode_snapshot_with_profile_backfill(text).expect("decode snapshot")
}

/// Heap bytes of the loaded weights, presence counters and their ledger
/// (what the estimate models besides per-cell state and the base).
fn connection_heap_bytes(r: &Runner) -> u64 {
    r.heap_bytes_breakdown()
        .into_iter()
        .filter(|(name, _)| {
            name.starts_with("w_")
                || name.starts_with("conn_presence")
                || *name == "presence ledger"
        })
        .map(|(_, b)| b as u64)
        .sum()
}

/// The metadata decoder reads a CSR matrix's shape and entries and a CSR
/// presence matrix's rows as the import stores them, and says which
/// snapshots load sparse; a dense snapshot reads as before.
#[test]
fn snapshot_metadata_reads_csr_matrices() {
    let (s, text) = stepped_sparse_snapshot();
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert!(meta.loads_sparse() && decode(&text).loads_sparse());
    let entries = |m: Option<&SparseRows>| Some(m.expect("sparse").nnz() as u64);
    assert_eq!(meta.w_in.csr_entries, entries(s.sparse_in.as_ref()));
    assert_eq!(meta.w_hh_rec.len(), 1);
    assert_eq!(meta.w_hh_rec[0].csr_entries, entries(s.rec_sparse(0)));
    assert_eq!(meta.w_out.csr_entries, entries(s.sparse_out.as_ref()));
    assert_eq!(
        (meta.w_hh_rec[0].rows, meta.w_hh_rec[0].cols),
        (s.layer_size(0), s.layer_size(0))
    );
    assert!(meta.presence_csr_decoded_bytes > 0);

    // Presence: exactly what the imported counters hold.
    let mut r = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        meta.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
        true,
    );
    r.import_snapshot(decode(&text)).expect("import");
    let presence: usize = [&r.conn_presence_in, &r.conn_presence_out]
        .into_iter()
        .chain(&r.conn_presence_rec)
        .chain(&r.conn_presence_fwd)
        .chain(&r.conn_presence_bwd)
        .map(|p| p.heap_bytes())
        .sum();
    assert!(presence > 0);
    assert_eq!(meta.presence_bytes, Some(presence as u64));

    // The same network dense: no CSR, nothing loads sparse.
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let dense_text = serde_json::to_string(&dense.snapshot()).expect("snapshot json");
    let meta = decode_snapshot_metadata_from_slice(dense_text.as_bytes()).expect("metadata");
    assert!(!meta.loads_sparse() && !decode(&dense_text).loads_sparse());
    for m in std::iter::once(&meta.w_in)
        .chain(&meta.w_hh_rec)
        .chain(std::iter::once(&meta.w_out))
    {
        assert!(m.csr_entries.is_none() && m.has_data());
    }
    assert_eq!(meta.presence_csr_decoded_bytes, 0);
    // Dense data under sparse storage loads sparse; its entries are its
    // non-zero values, counted by the decoder.
    let mut forced = meta.clone();
    forced.net.weight_storage = WeightStorage::Sparse;
    assert!(forced.loads_sparse());
    let nonzero = dense.w_hh_rec[0].iter().filter(|w| **w != 0.0).count() as u64;
    let cells = (forced.w_hh_rec[0].rows * forced.w_hh_rec[0].cols) as u64;
    assert!(nonzero < cells, "the fixture holds zeros");
    assert_eq!(forced.w_hh_rec[0].sparse_entries(), nonzero);
    assert_eq!(forced.w_hh_rec[0].data.values, cells);
}

/// The steady estimate's morphology item (`morphology and routing caches`).
fn morphology_charge(meta: &SnapshotMetadata, payload: u64) -> u64 {
    estimate_runner_memory_breakdown(meta, payload)
        .steady
        .iter()
        .find(|(item, _)| item.starts_with("morphology"))
        .map(|&(_, bytes)| bytes)
        .expect("a morphology item")
}

/// The estimate of a sparse snapshot models its loaded connections (rows,
/// presence counters, ledger) as the runner holds them; a dense
/// snapshot's estimate does not change with the storage it could have.
#[test]
fn sparse_estimate_follows_the_loaded_runner() {
    let (_, text) = stepped_sparse_snapshot();
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    let estimate = estimate_runner_memory(&meta, text.len() as u64);
    let mut r = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        meta.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
        true,
    );
    r.import_snapshot(decode(&text)).expect("import");
    let cells: u64 = (0..r.net.num_hidden_layers)
        .map(|l| r.layer_size(l) as u64)
        .sum();
    let synapses: u64 = r
        .sparse_rec
        .iter()
        .flatten()
        .chain(r.sparse_in.iter())
        .chain(r.sparse_out.iter())
        .map(|m| m.nnz() as u64)
        .sum();
    let modeled = estimate.steady
        - cells * ESTIMATE_BYTES_PER_CELL_SPARSE
        - synapses * ESTIMATE_BYTES_PER_SPARSE_SYNAPSE_RUNNING
        - morphology_charge(&meta, text.len() as u64)
        - ESTIMATE_BASE_BYTES;
    let held = connection_heap_bytes(&r);
    let error = modeled as f64 / held as f64 - 1.0;
    assert!(
        error.abs() < 0.10,
        "modeled {modeled} B, held {held} B ({:+.1} %)",
        error * 100.0
    );
    assert!(estimate.import_peak > estimate.steady);
    assert!(estimate.export_peak > estimate.steady);

    // Dense: auto storage of small dense matrices is the dense estimate.
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let dense_text = serde_json::to_string(&dense.snapshot()).expect("snapshot json");
    let mut meta = decode_snapshot_metadata_from_slice(dense_text.as_bytes()).expect("metadata");
    let as_dense = estimate_runner_memory(&meta, dense_text.len() as u64);
    meta.net.weight_storage = WeightStorage::Auto;
    assert_eq!(
        estimate_runner_memory(&meta, dense_text.len() as u64),
        as_dense
    );
}

/// Every audit fixture of the estimate: dense, sparse (CSR, stepped),
/// sparse with and without a stored morphology, multi-layer, and a
/// connectome-sized CSR payload, each with its payload size.
fn estimate_fixtures() -> Vec<(&'static str, SnapshotMetadata, u64)> {
    let meta = |text: &str| decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    let mut out = Vec::new();
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let text = serde_json::to_string(&dense.snapshot()).expect("snapshot json");
    out.push(("dense", meta(&text), text.len() as u64));
    let layered = twin(&small_network(3, true, true, false), WeightStorage::Dense);
    let text = serde_json::to_string(&layered.snapshot()).expect("snapshot json");
    out.push(("dense, 3 layers", meta(&text), text.len() as u64));
    let (_, text) = stepped_sparse_snapshot();
    out.push(("sparse, stepped", meta(&text), text.len() as u64));
    let sparse = twin(&small_network(2, true, true, false), WeightStorage::Sparse);
    let mut snap = sparse.snapshot();
    let text = serde_json::to_string(&snap).expect("snapshot json");
    out.push((
        "sparse, 2 layers, stored morphology",
        meta(&text),
        text.len() as u64,
    ));
    snap.runtime_state = None;
    let text = serde_json::to_string(&snap).expect("snapshot json");
    out.push((
        "sparse, 2 layers, no runtime state",
        meta(&text),
        text.len() as u64,
    ));
    let (n, synapses) = (160_000u64, 16_000_000u64);
    let mut net = NetworkConfig::default();
    net.weight_storage = WeightStorage::Auto;
    net.num_hidden_per_layer_initial = n as usize;
    net.num_sensory_neurons = 4_000;
    net.num_output_neurons = 400;
    let text = serde_json::json!({
        "net": net,
        "w_in": { "rows": n, "cols": 4_000, "csr": { "indptr": [0, 40_000] } },
        "w_hh_fwd": [],
        "w_hh_rec": [{ "rows": n, "cols": n, "csr": { "indptr": [0, synapses] } }],
        "w_out": { "rows": 400, "cols": n, "csr": { "indptr": [0, 4_000] } },
    })
    .to_string();
    out.push(("connectome-sized CSR", meta(&text), 3 << 30));
    let (name, configured, payload) = configured_larger_than_stored();
    out.push((name, configured, payload));
    out
}

/// A dense snapshot whose configuration names far larger layers than it
/// stores, as BANC v888's does (six configured layers of 18,189 cells,
/// stored as one of 18,189 and five of one), with its payload size.
fn configured_larger_than_stored() -> (&'static str, SnapshotMetadata, u64) {
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let text = serde_json::to_string(&dense.snapshot()).expect("snapshot json");
    let mut meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    meta.net.num_hidden_layers = 6;
    meta.net.num_hidden_per_layer_initial = 18_189;
    (
        "dense, configured larger than stored",
        meta,
        text.len() as u64,
    )
}

/// The import peak of a dense snapshot no longer charges a runner built at
/// its configured size: every load imports into an import shell
/// (`Runner::for_snapshot_import`), which holds one cell a layer. Before, a
/// dense snapshot was charged `Runner::new` of its configuration (39.4 GiB
/// of BANC v888's 45.6 GiB peak).
#[test]
fn the_import_peak_charges_the_import_shell_not_the_configured_runner() {
    let (name, configured, payload) = configured_larger_than_stored();
    let mut stored = configured.clone();
    stored.net.num_hidden_layers = 1;
    stored.net.num_hidden_per_layer_initial = 1;
    let shell = |meta: &SnapshotMetadata| {
        estimate_runner_memory_breakdown(meta, payload)
            .import_built
            .iter()
            .find(|(item, _)| *item == "import shell before the import")
            .map(|&(_, bytes)| bytes)
            .unwrap_or_else(|| panic!("{name}: no import shell item"))
    };
    // One cell a layer: 6 recurrent and 10 forward and backward matrices.
    assert_eq!(shell(&configured), 16 * 8, "{name}");
    assert_eq!(shell(&stored), 8, "{name}");
    let peak = |meta: &SnapshotMetadata| estimate_runner_memory(meta, payload).import_peak;
    assert_eq!(peak(&configured), peak(&stored) + 15 * 8, "{name}");
}

/// A worker that predates the import shell builds the configured network
/// before a dense import: its estimate (`LOAD_MEMORY_MODEL_LEGACY`) charges
/// that runner, so an orchestrator can declare it what it will allocate.
/// No estimate on the legacy path is below the current one.
#[test]
fn the_legacy_load_path_is_charged_the_configured_runner() {
    let (name, configured, payload) = configured_larger_than_stored();
    let item = |model: u32, wanted: &str| {
        estimate_runner_memory_breakdown_for(&configured, payload, model)
            .import_built
            .iter()
            .find(|(item, _)| *item == wanted)
            .map(|&(_, bytes)| bytes)
    };
    let configured_bytes = configured_hidden_weight_bytes(&configured.net);
    assert_eq!(configured_bytes, 18_189u64 * 18_189 * 16 * 8, "{name}");
    assert_eq!(
        item(LOAD_MEMORY_MODEL_LEGACY, BREAKDOWN_CONFIGURED_RUNNER),
        Some(configured_bytes),
        "{name}"
    );
    assert_eq!(item(LOAD_MEMORY_MODEL_LEGACY, BREAKDOWN_IMPORT_SHELL), None);
    assert_eq!(
        item(LOAD_MEMORY_MODEL_CURRENT, BREAKDOWN_IMPORT_SHELL),
        Some(16 * 8),
        "{name}"
    );
    let peak = |model| estimate_runner_memory_for(&configured, payload, model).import_peak;
    assert_eq!(
        peak(LOAD_MEMORY_MODEL_LEGACY),
        peak(LOAD_MEMORY_MODEL_CURRENT) + configured_bytes - 16 * 8,
        "{name}"
    );
    // An unknown bit changes nothing.
    assert_eq!(
        peak(LOAD_MEMORY_MODEL_CURRENT | 1 << 31),
        peak(LOAD_MEMORY_MODEL_CURRENT)
    );
    // Round 3, 2: a load of another model builds the configuration as it
    // is, and routes its morphology on the weights it draws (a full AARNN
    // load zeroes them): charged with its build's working space, on the
    // legacy path only.
    let as_lif = |model: u32| {
        estimate_runner_memory_breakdown_for_build(
            &configured,
            payload,
            model,
            LegacyBuild::AsConfigured(NeuronModel::Lif),
        )
    };
    let routed = configured_morphology_synapses(&configured.net, NeuronModel::Lif);
    let lif_item = as_lif(LOAD_MEMORY_MODEL_LEGACY)
        .import_built
        .iter()
        .find(|&&(item, _)| item == BREAKDOWN_CONFIGURED_RUNNER)
        .map(|&(_, bytes)| bytes);
    assert_eq!(
        lif_item,
        Some(
            configured_bytes
                + routed
                    * (ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE
                        + ESTIMATE_MORPH_BUILD_BYTES_PER_SYNAPSE)
        ),
        "{name}"
    );
    match cfg!(all(feature = "morpho", feature = "growth3d")) {
        true => assert!(routed > 0, "{name}"),
        false => assert_eq!(routed, 0, "{name}"),
    }
    assert_eq!(
        as_lif(LOAD_MEMORY_MODEL_CURRENT).estimate(),
        estimate_runner_memory_for(&configured, payload, LOAD_MEMORY_MODEL_CURRENT),
        "{name}: the current path builds no configured runner"
    );
    for (name, meta, payload) in estimate_fixtures() {
        let legacy = estimate_runner_memory_for(&meta, payload, LOAD_MEMORY_MODEL_LEGACY);
        let current = estimate_runner_memory(&meta, payload);
        assert!(legacy.import_peak >= current.import_peak, "{name}");
        // A matrix sparse only by its density loads dense on older paths.
        assert!(legacy.steady >= current.steady, "{name}");
        // A snapshot sparse by its storage imported into a shell on either
        // path.
        if meta.loads_sparse_by_storage() {
            assert_eq!(
                legacy,
                estimate_runner_memory_for(&meta, payload, LOAD_MEMORY_MODEL_IMPORT_SHELL),
                "{name}"
            );
        }
    }
}

/// What a Reset or a preload's fallback admits: `Runner::new` of the
/// configuration, from the configuration alone. It covers the runner's
/// dense weights and per-cell state, which dominate a large network.
#[test]
fn the_configured_build_estimate_covers_the_runner_it_builds() {
    let mut cfg = NetworkConfig::default();
    cfg.num_sensory_neurons = 6;
    cfg.num_output_neurons = 4;
    cfg.num_hidden_layers = 3;
    cfg.num_hidden_per_layer_initial = 40;
    let estimate = estimate_configured_runner_bytes(&cfg, NeuronModel::Lif);
    let r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        cfg.clone(),
        NeuronModel::Lif,
        Learning::Stdp,
    );
    let weights: u64 = std::iter::once(&r.w_in)
        .chain(&r.w_hh_fwd)
        .chain(&r.w_hh_bwd)
        .chain(&r.w_hh_rec)
        .chain(std::iter::once(&r.w_out))
        .map(|m| (m.len() * 8) as u64)
        .sum();
    assert!(weights > 0);
    assert!(estimate >= weights, "{estimate} < {weights}");
    // Follow-up 6: the morphology `Runner::new` routes on the weights is
    // charged, except for an AARNN network that routes through its
    // morphology, whose build zeroes the weights.
    let mut routed = cfg.clone();
    routed.use_morphology = true;
    let mut weights_routed = cfg.clone();
    weights_routed.use_morphology = false;
    let aarnn_routed = estimate_configured_runner_bytes(&routed, NeuronModel::Aarnn);
    let on_weights = estimate_configured_runner_bytes(&weights_routed, NeuronModel::Aarnn);
    match cfg!(all(feature = "morpho", feature = "growth3d")) {
        true => assert!(on_weights > aarnn_routed, "{on_weights} <= {aarnn_routed}"),
        false => assert_eq!(on_weights, aarnn_routed),
    }
    let mut banc = cfg;
    banc.num_hidden_layers = 6;
    banc.num_hidden_per_layer_initial = 18_189;
    assert!(
        estimate_configured_runner_bytes(&banc, NeuronModel::Aarnn)
            > configured_hidden_weight_bytes(&banc)
    );
    assert!(configured_hidden_weight_bytes(&banc) > 39 << 30);
}

/// Exact sum of a breakdown list: no item may saturate.
fn exact_sum(items: &[(&'static str, u64)]) -> u64 {
    items
        .iter()
        .try_fold(0u64, |sum, &(_, bytes)| sum.checked_add(bytes))
        .expect("no overflow")
}

/// `examples/mem_audit.rs --counts-only` prints the estimate item by item:
/// the items sum exactly to the estimate admission charges, and the
/// per-matrix charges to their items.
#[test]
fn the_memory_breakdown_sums_exactly_to_the_estimate() {
    for (name, meta, payload) in estimate_fixtures() {
        let estimate = estimate_runner_memory(&meta, payload);
        let breakdown = estimate_runner_memory_breakdown(&meta, payload);
        assert_eq!(breakdown.estimate(), estimate, "{name}");
        assert_eq!(exact_sum(&breakdown.steady), estimate.steady, "{name}");
        assert_eq!(
            exact_sum(&breakdown.import_built).max(exact_sum(&breakdown.import_decoded)),
            estimate.import_peak,
            "{name}"
        );
        assert_eq!(exact_sum(&breakdown.export), estimate.export_peak, "{name}");
        let item = |label: &str| {
            breakdown
                .steady
                .iter()
                .find(|(item, _)| item.starts_with(label))
                .map(|&(_, bytes)| bytes)
                .unwrap_or_else(|| panic!("{name}: no steady item {label}"))
        };
        let matrices = &breakdown.matrices;
        assert_eq!(
            matrices.iter().map(|m| m.weights).sum::<u64>(),
            item("dense weights") + item("sparse weight rows"),
            "{name}"
        );
        assert_eq!(
            matrices.iter().map(|m| m.ledger).sum::<u64>(),
            item("presence ledger"),
            "{name}"
        );
        let morph: u64 = matrices.iter().map(|m| m.morph_synapses).sum();
        assert_eq!(
            breakdown.morphology.synapses(),
            estimate_morphology_synapses(&meta),
            "{name}"
        );
        match breakdown.morphology {
            // A restored morphology: its decoded census, and the routing
            // caches of its records at the dense rate on top; the build
            // routes nothing.
            ImportMorphology::Restored { synapses } => {
                assert!(meta.stores_morphology, "{name}");
                assert_eq!(synapses, meta.stored_morphology_synapses, "{name}");
                assert_eq!(morph, 0, "{name}");
                assert_eq!(
                    item("morphology"),
                    synapses * ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE + meta.decoded_morph_bytes,
                    "{name}"
                );
            }
            // A built one: each matrix at the rate measured for the way it
            // loads.
            ImportMorphology::Built { .. } | ImportMorphology::None => {
                assert_eq!(morph, breakdown.morphology.synapses(), "{name}");
                let held: u64 = matrices
                    .iter()
                    .map(|m| {
                        m.morph_synapses
                            * match m.loads_sparse {
                                true => ESTIMATE_MORPH_BYTES_PER_SYNAPSE,
                                false => ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE,
                            }
                    })
                    .sum();
                assert_eq!(held, item("morphology"), "{name}");
            }
        }
        let layers = meta.hidden_weight_shapes.len() + 1;
        assert_eq!(
            matrices.len(),
            3 * layers + meta.gap_weight_shapes.len(),
            "{name}"
        );
        let names: std::collections::BTreeSet<_> = matrices.iter().map(|m| &m.name).collect();
        assert_eq!(names.len(), matrices.len(), "{name}: names are unique");
        assert_eq!(matrices[0].name, "w_in");
        assert_eq!(matrices[3 * layers - 1].name, "w_out");
    }
}

/// A connectome-sized CSR snapshot (BANC: 160,000 cells, 16 M synapses) is
/// estimated from its synapses, not from its 205 GB dense form, and its
/// import from an import shell; the same shape stored dense is not.
#[test]
fn connectome_scale_csr_snapshot_is_not_estimated_dense() {
    let (n, synapses) = (160_000u64, 16_000_000u64);
    let csr = serde_json::json!({ "indptr": [0, synapses], "indices": [], "values": [] });
    let mut net = NetworkConfig::default();
    net.weight_storage = WeightStorage::Auto;
    net.num_hidden_per_layer_initial = n as usize;
    net.num_sensory_neurons = 4_000;
    net.num_output_neurons = 400;
    let payload = |net: &NetworkConfig| {
        serde_json::json!({
            "net": net,
            "w_in": { "rows": n, "cols": 4_000, "csr": { "indptr": [0, 40_000] } },
            "w_hh_fwd": [],
            "w_hh_rec": [{ "rows": n, "cols": n, "csr": csr }],
            "w_out": { "rows": 400, "cols": n, "csr": { "indptr": [0, 4_000] } },
        })
        .to_string()
    };
    let text = payload(&net);
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert!(meta.loads_sparse());
    assert_eq!(meta.w_hh_rec[0].csr_entries, Some(synapses));
    let estimate = estimate_runner_memory(&meta, text.len() as u64);
    let rows = sparse::sparse_rows_bytes(n, synapses);
    // Its morphology (when the import builds one) is charged per synapse:
    // 5 GiB more held, and its copy and JSON in an export.
    let morph = estimate_morphology_synapses(&meta);
    let held = morph * ESTIMATE_MORPH_BYTES_PER_SYNAPSE;
    let exported =
        morph * (ESTIMATE_MORPH_COPY_BYTES_PER_SYNAPSE + ESTIMATE_PRETTY_BYTES_PER_MORPH_SYNAPSE);
    assert!(estimate.steady > rows + held, "{estimate:?}");
    assert!(estimate.steady < (2 << 30) + held, "{estimate:?}");
    assert!(estimate.import_peak < (3 << 30) + 2 * held, "{estimate:?}");
    assert!(
        estimate.export_peak > estimate.steady + exported,
        "{estimate:?}"
    );
    assert!(
        estimate.export_peak < (4 << 30) + 4 * (held + exported),
        "{estimate:?}"
    );

    // Dense storage of the same shape densifies it at import.
    net.weight_storage = WeightStorage::Dense;
    let meta = decode_snapshot_metadata_from_slice(payload(&net).as_bytes()).expect("metadata");
    assert!(!meta.loads_sparse());
    assert!(estimate_runner_memory(&meta, 0).steady > n * n * 8);
}

/// The estimate charges the morphology a network that loads sparse ends up
/// holding: built at import, restored when the snapshot stores one, by its
/// synapse records. The realtime policy that may skip the build is the
/// importing worker's, not the estimating process's: the bound assumes the
/// build runs whatever this process's policy says (round 3, 4). A dense
/// load is charged too (follow-up 6): the records of the morphology it
/// stores, which the import restores as they are.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[test]
fn estimate_charges_the_morphology_a_sparse_import_holds() {
    let built = twin(&small_network(1, true, true, false), WeightStorage::Sparse);
    let skip = |on: bool| FORCED_REALTIME_MORPHO_SKIP.with(|forced| forced.set(on));
    let mut snap = built.snapshot();
    let synapses = built.morpho_synapse_upper_bound() as u64;
    assert!(synapses > 0);
    let stored = serde_json::to_string(&snap).expect("snapshot json");
    snap.runtime_state = None;
    let unstored = serde_json::to_string(&snap).expect("snapshot json");
    let meta = |text: &str| decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    let (stored, unstored) = (meta(&stored), meta(&unstored));
    assert!(stored.stores_morphology && !unstored.stores_morphology);
    assert!(stored.loads_sparse() && unstored.loads_sparse());

    // Built at import: the estimate's morphology items, a synapse each at
    // the sparse rate, with the build's working space and the export's
    // copy.
    assert_eq!(estimate_morphology_synapses(&unstored), synapses);
    let with = estimate_runner_memory(&unstored, 0);
    let breakdown = estimate_runner_memory_breakdown(&unstored, 0);
    let item = |items: &[(&'static str, u64)], name: &str| {
        items
            .iter()
            .find(|&&(item, _)| item == name)
            .map(|&(_, bytes)| bytes)
            .unwrap_or_else(|| panic!("no item {name}"))
    };
    assert_eq!(
        item(&breakdown.steady, "morphology and routing caches"),
        synapses * ESTIMATE_MORPH_BYTES_PER_SYNAPSE
    );
    assert_eq!(
        item(&breakdown.import_built, "morphology build working space"),
        synapses * ESTIMATE_MORPH_BUILD_BYTES_PER_SYNAPSE
    );
    assert!(
        item(&breakdown.export, "copy of the morphology")
            >= synapses * ESTIMATE_MORPH_COPY_BYTES_PER_SYNAPSE
    );
    // This process's policy skipping the build changes nothing.
    skip(true);
    assert_eq!(estimate_morphology_synapses(&unstored), synapses);
    assert_eq!(estimate_runner_memory(&unstored, 0), with);
    // Restored whatever the policy says: its records, counted by the
    // metadata pass.
    let records = built.morph.synapses.len() as u64;
    assert_eq!(stored.stored_morphology_synapses, records);
    assert_eq!(estimate_morphology_synapses(&stored), records);
    skip(false);
    assert!(
        estimate_runner_memory(&stored, 0).import_peak
            >= with.import_peak + records * ESTIMATE_MORPH_COPY_BYTES_PER_SYNAPSE
                - synapses * ESTIMATE_MORPH_BUILD_BYTES_PER_SYNAPSE
    );

    // A dense load that stores its morphology is charged that morphology's
    // decoded census and its records' routing caches at the dense rate: the
    // ones the import restores, not its weights' present synapses.
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let snapshot = dense.snapshot();
    let present = snapshot.present_synapses.clone().expect("counted");
    let recorded = present.w_in
        + present.w_out
        + [&present.w_hh_fwd, &present.w_hh_bwd, &present.w_hh_rec]
            .into_iter()
            .flatten()
            .sum::<u64>();
    let text = serde_json::to_string(&snapshot).expect("snapshot json");
    let dense_meta = meta(&text);
    assert!(dense_meta.stores_morphology && !dense_meta.loads_sparse());
    assert_eq!(dense_meta.present_synapses.as_ref(), Some(&present));
    assert!(recorded > 0);
    let records = dense.morph.synapses.len() as u64;
    assert_eq!(dense_meta.stored_morphology_synapses, records);
    assert_eq!(estimate_morphology_synapses(&dense_meta), records);
    assert_eq!(
        morphology_charge(&dense_meta, text.len() as u64),
        records * ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE + dense_meta.decoded_morph_bytes
    );
    let mut r = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        dense_meta.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
        false,
    );
    r.set_morpho_async(false);
    r.import_snapshot(decode(&text)).expect("import");
    let routed = r.morph.synapses.len() as u64;
    eprintln!("dense load: {recorded} synapses recorded, {routed} in the stored morphology");
    assert!(routed > 0);
    assert_eq!(routed, records, "restored as stored");

    // A stored morphology of few synapses on present weights (the shared
    // brain's 11 Dec 2026 checkpoint: 48 records, 23.5 M non-zero weights)
    // is charged its records and census, not the weights: the import
    // restores it as it is.
    let mut few = dense.snapshot();
    let state = few.runtime_state.as_mut().expect("runtime state");
    state
        .morph
        .as_mut()
        .expect("stored morphology")
        .synapses
        .truncate(3);
    // With their per-synapse routes.
    state.syn_ax_len.truncate(3);
    state.syn_den_len.truncate(3);
    state.syn_myelin.truncate(3);
    state.syn_ax_steps.truncate(3);
    let few_text = serde_json::to_string(&few).expect("snapshot json");
    let few_meta = meta(&few_text);
    assert_eq!(few_meta.stored_morphology_synapses, 3);
    assert_eq!(few_meta.matrix_synapses(1), dense_meta.matrix_synapses(1));
    assert_eq!(estimate_morphology_synapses(&few_meta), 3);
    let few_charge = morphology_charge(&few_meta, few_text.len() as u64);
    assert_eq!(
        few_charge,
        3 * ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE + few_meta.decoded_morph_bytes
    );
    assert!(few_charge < morphology_charge(&dense_meta, text.len() as u64));
    let mut r = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        few_meta.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
        false,
    );
    r.set_morpho_async(false);
    r.import_snapshot(decode(&few_text)).expect("import");
    assert_eq!(r.morph.synapses.len(), 3, "restored, not rebuilt");

    // `morph: null` is no stored morphology, for the metadata as for the
    // import, which builds one on the present synapses.
    let mut value: serde_json::Value = serde_json::from_str(&text).expect("json");
    value["runtime_state"]["morph"] = serde_json::Value::Null;
    let null_text = value.to_string();
    let null_meta = meta(&null_text);
    assert!(!null_meta.stores_morphology && null_meta.has_runtime_state);
    assert_eq!(
        (
            null_meta.stored_morphology_synapses,
            null_meta.decoded_morph_bytes
        ),
        (0, 0)
    );
    assert_eq!(estimate_morphology_synapses(&null_meta), recorded);
    assert_eq!(
        morphology_charge(&null_meta, null_text.len() as u64),
        recorded * ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE
    );
    let mut r = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        null_meta.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
        false,
    );
    r.set_morpho_async(false);
    r.import_snapshot(decode(&null_text)).expect("import");
    let built_routes = r.morph.synapses.len() as u64;
    assert!(
        built_routes > 0 && built_routes <= recorded,
        "{built_routes} built, {recorded} recorded"
    );
}

/// The metadata decoder counts a dense matrix's values and the non-zero
/// ones (`-0.0` is zero), and reads past a value that is not a number,
/// counting it as a synapse: the metadata of a checkpoint whose weights do
/// not decode still reads (the full decode refuses it).
#[test]
fn the_decoder_counts_dense_values_and_reads_past_broken_ones() {
    let text = serde_json::json!({
        "net": NetworkConfig::default(),
        "w_in": { "rows": 1, "cols": 2, "data": [0.0, 0.25] },
        "w_hh_fwd": [],
        "w_hh_rec": [{
            "rows": 3,
            "cols": 3,
            "data": [0.0, -0.0, 1.5, 0, 2, "x", null, [1], { "a": 1 }]
        }],
        "w_out": { "rows": 1, "cols": 3, "data": [] },
    })
    .to_string();
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert_eq!(
        meta.w_in.data,
        sparse::DenseCensus {
            values: 2,
            nonzero: 1
        }
    );
    assert_eq!(meta.w_in.known_synapses(), Some(1));
    let rec = meta.w_hh_rec[0];
    assert_eq!(
        rec.data,
        sparse::DenseCensus {
            values: 9,
            nonzero: 6
        }
    );
    assert_eq!(rec.sparse_entries(), 6);
    assert!(!meta.w_out.has_data() && meta.w_out.known_synapses().is_none());
    assert!(decode_snapshot_with_profile_backfill(&text).is_err());
}

/// The morphology estimate counts the synapses the import routes: one per
/// non-zero weight (a dense row skips its zeros). A network that loads
/// sparse was charged every cell of a projection stored as dense `data`:
/// one that loads dense (`Auto`, small) in `estimate_morphology_synapses`,
/// one that loads sparse (`Sparse`) through `sparse_entries` (M7.1,
/// 22 Dec 2026).
#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[test]
fn the_morphology_estimate_counts_present_synapses_not_dense_cells() {
    let built = twin(&small_network(1, true, true, false), WeightStorage::Sparse);
    for storage in [WeightStorage::Auto, WeightStorage::Sparse] {
        let mut snap = built.snapshot();
        snap.net.weight_storage = storage;
        // No stored morphology: the import builds one.
        snap.runtime_state = None;
        let (mut cells, mut nonzero) = (0, 0);
        for m in [&mut snap.w_in, &mut snap.w_out] {
            let csr = m.csr.take().expect("stored sparse");
            let mut data = vec![0.0; m.rows * m.cols];
            for row in 0..m.rows {
                for k in csr.indptr[row] as usize..csr.indptr[row + 1] as usize {
                    data[row * m.cols + csr.indices[k] as usize] = csr.values[k];
                }
            }
            cells += data.len();
            nonzero += data.iter().filter(|w| **w != 0.0).count();
            m.data = data;
        }
        assert!(nonzero < cells, "the projections hold zeros");
        let text = serde_json::to_string(&snap).expect("snapshot json");
        let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
        assert!(meta.loads_sparse(), "{storage:?}");
        let mut r = Runner::for_snapshot_import(
            LIFParams::default(),
            STDPParams::default(),
            meta.net.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
            true,
        );
        r.set_morpho_async(false);
        r.import_snapshot(decode(&text)).expect("import");
        let routed = r.morph.synapses.len() as u64;
        assert!(routed > 0);
        assert_eq!(
            estimate_morphology_synapses(&meta),
            routed,
            "{storage:?}: {cells} projection cells, {nonzero} non-zero"
        );
    }
}

/// `LoadNetwork` built a dense snapshot's runner from the configuration
/// (`Runner::try_new` of the snapshot's network with growth forced on, as for
/// an AARNN network) and imported into it; `Runner::try_for_snapshot_import`
/// now gives an import shell for it too. Both load the same runner, and run
/// alike, for:
/// - a stepped dense snapshot (runtime state restored);
/// - a dense network file (no runtime state) with growth off, so the I/O
///   defaults come from the forced configuration, not the file's;
/// - a sparse snapshot;
/// - a dense snapshot whose layers are smaller than its configuration says
///   (BANC v888: six configured layers of 18,189 cells, stored as one of
///   18,189 and five of one), where the shell holds almost nothing before
///   the import and the configured runner held every configured cell.
#[test]
fn the_import_shell_loads_what_the_configured_runner_loaded() {
    let text_of = |r: &Runner| serde_json::to_string(&r.snapshot()).expect("snapshot json");
    let stepped = |json: &str| {
        let mut r = twin(json, WeightStorage::Dense);
        let n_in = r.net.num_sensory_neurons;
        for step in 0..12 {
            r.step(Some(&input(step, n_in)));
        }
        text_of(&r)
    };
    let dense = stepped(&small_network(2, true, true, false));
    let network_file = {
        let mut snap = decode(&stepped(&small_network(2, false, true, false)));
        snap.runtime_state = None;
        serde_json::to_string(&snap).expect("snapshot json")
    };
    let (_, sparse) = stepped_sparse_snapshot();
    let oversized = {
        let mut snap = decode(&dense);
        snap.net.num_hidden_per_layer_initial = 200;
        serde_json::to_string(&snap).expect("snapshot json")
    };
    for (name, text) in [
        ("dense", &dense),
        ("network file", &network_file),
        ("sparse", &sparse),
        ("configured larger than stored", &oversized),
    ] {
        let load = |configured: bool| {
            let snap = decode(text);
            let mut net = snap.net.clone();
            net.growth_enabled = true;
            net.use_morphology = true;
            net.use_aarnn_delays = true;
            net.morpho_growth_enabled = true;
            let loads_sparse = snap.loads_sparse();
            let (lif, stdp) = (LIFParams::default(), STDPParams::default());
            let (model, learning) = (NeuronModel::Aarnn, Learning::Aarnn);
            let mut r = match configured && !loads_sparse {
                true => Runner::try_new(lif, stdp, net, model, learning).expect("runs"),
                false => {
                    Runner::try_for_snapshot_import(lif, stdp, net, model, learning, loads_sparse)
                        .expect("runs")
                }
            };
            assert_eq!(r.is_import_shell(), !configured || loads_sparse, "{name}");
            let before = r.resident_weight_bytes();
            r.import_snapshot(snap).expect("import");
            #[cfg(all(feature = "morpho", feature = "growth3d"))]
            r.set_morpho_async(false);
            (r, before)
        };
        let (mut configured, configured_before) = load(true);
        let (mut shell, shell_before) = load(false);
        assert!(
            shell_before < 1 << 20,
            "{name}: {shell_before} bytes in the shell"
        );
        if name == "configured larger than stored" {
            assert!(
                configured_before > 50 * shell_before.max(1),
                "the configured runner held the configured cells: {configured_before} bytes"
            );
        }
        assert_eq!(
            text_of(&shell),
            text_of(&configured),
            "{name} after the import"
        );
        let n_in = configured.net.num_sensory_neurons;
        for r in [&mut configured, &mut shell] {
            fastrand::seed(7);
            r.rng = fastrand::Rng::with_seed(7);
            for step in 0..40 {
                r.step(Some(&input(step, n_in)));
            }
        }
        assert_eq!(
            text_of(&shell),
            text_of(&configured),
            "{name} after 40 steps"
        );
    }
}

/// A sparse snapshot imported into the runner `Runner::for_snapshot_import`
/// builds for it (an import shell) gives the runner that importing it into
/// `Runner::new` of its own configuration (with or without `LoadNetwork`'s
/// routed morphology), or of the default one (the bench and the tests),
/// gives, and they run alike (growth and plasticity on). The shell holds
/// under 1 MB of weights before the import.
#[test]
fn shell_import_matches_new() {
    let (_, text) = stepped_sparse_snapshot();
    let build = |net: Option<NetworkConfig>, shell: bool| {
        let snap = decode(&text);
        assert!(snap.loads_sparse());
        let net = net.unwrap_or_else(|| snap.net.clone());
        // `shell`: as `LoadNetwork` builds it; otherwise `Runner::new`.
        let mut r = match shell {
            true => Runner::for_snapshot_import(
                LIFParams::default(),
                STDPParams::default(),
                net,
                NeuronModel::Aarnn,
                Learning::Aarnn,
                true,
            ),
            false => Runner::new(
                LIFParams::default(),
                STDPParams::default(),
                net,
                NeuronModel::Aarnn,
                Learning::Aarnn,
            ),
        };
        assert_eq!(r.is_import_shell(), shell);
        if shell {
            assert!(r.resident_weight_bytes() < 1 << 20);
        }
        r.import_snapshot(snap).expect("import");
        assert!(!r.is_import_shell());
        #[cfg(all(feature = "morpho", feature = "growth3d"))]
        r.set_morpho_async(false);
        r
    };
    let mut forced = decode(&text).net;
    forced.use_morphology = true; // `LoadNetwork`'s AARNN default
    let mut runners = [
        build(None, true),
        build(Some(forced.clone()), true),
        build(None, false),
        // `LoadNetwork` before the import shell.
        build(Some(forced), false),
        build(Some(NetworkConfig::default()), false),
    ];
    let text_of = |r: &Runner| serde_json::to_string(&r.snapshot()).expect("snapshot json");
    let loaded = text_of(&runners[0]);
    assert!(runners[0].any_sparse_weights());
    for (k, r) in runners.iter().enumerate() {
        assert_eq!(text_of(r), loaded, "runner {k} after the import");
    }
    let n_in = runners[0].net.num_sensory_neurons;
    for r in &mut runners {
        fastrand::seed(7);
        r.rng = fastrand::Rng::with_seed(7);
        for step in 0..60 {
            r.step(Some(&input(step, n_in)));
        }
    }
    let ran = text_of(&runners[0]);
    for (k, r) in runners.iter().enumerate() {
        assert_eq!(text_of(r), ran, "runner {k} after 60 steps");
    }
}

/// Follow-up 6: a snapshot's writer records each matrix's synapses
/// (`present_synapses`), the owned copy and the streaming export alike; a
/// snapshot without them (an older build's) is counted by the metadata
/// pass, the forward and backward matrices included; a matrix with no
/// count is charged none, never every cell.
#[test]
fn snapshot_synapse_counts_are_recorded_or_counted_never_every_cell() {
    let r = twin(&small_network(2, true, true, false), WeightStorage::Dense);
    let snapshot = r.snapshot();
    let present = snapshot.present_synapses.clone().expect("recorded");
    assert_eq!(present, PresentSynapses::of_snapshot(&snapshot));
    assert_eq!(present.w_hh_fwd.len(), 1);
    assert_eq!(present.w_hh_bwd.len(), 1);
    assert_eq!(present.w_hh_rec.len(), 2);
    let nonzero = |m: &Array2<f64>| m.iter().filter(|w| **w != 0.0).count() as u64;
    assert_eq!(present.w_hh_fwd[0], nonzero(&r.w_hh_fwd[0]));
    assert_eq!(present.w_hh_bwd[0], nonzero(&r.w_hh_bwd[0]));
    assert!(present.w_hh_fwd[0] > 0 && present.w_hh_bwd[0] > 0);
    // The streaming export writes the same counts.
    let streamed = r.export_network_json().expect("export");
    let decoded: Snapshot = serde_json::from_str(&streamed).expect("decode");
    assert_eq!(decoded.present_synapses.as_ref(), Some(&present));

    // In the metadata, in the order the estimate lists the matrices.
    let text = serde_json::to_string(&snapshot).expect("snapshot json");
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    assert_eq!(meta.present_synapses.as_ref(), Some(&present));
    let expected = vec![
        Some(present.w_in),
        Some(present.w_hh_fwd[0]),
        Some(present.w_hh_bwd[0]),
        Some(present.w_hh_rec[0]),
        Some(present.w_hh_rec[1]),
        Some(present.w_out),
    ];
    assert_eq!(meta.matrix_synapses(2), expected);
    assert!(uncounted_synapse_matrices(&meta).is_empty());

    // Written by an older build: the metadata pass counts the same.
    let mut older = snapshot.clone();
    older.present_synapses = None;
    let older_text = serde_json::to_string(&older).expect("snapshot json");
    assert!(!older_text.contains("present_synapses"));
    let older_meta = decode_snapshot_metadata_from_slice(older_text.as_bytes()).expect("metadata");
    assert_eq!(older_meta.present_synapses, None);
    assert_eq!(older_meta.matrix_synapses(2), expected);
    // Neither part of the fingerprint.
    let mut a = decode(&text);
    let mut b = decode(&older_text);
    assert_eq!(
        crate::distributed::snapshot_fingerprint(&mut a),
        crate::distributed::snapshot_fingerprint(&mut b)
    );
    assert_eq!(a.present_synapses.as_ref(), Some(&present), "restored");

    // A skeleton's shape-only matrices keep the counts of the morphology
    // it stores.
    let mut skeleton = snapshot.clone();
    for m in skeleton
        .w_hh_fwd
        .iter_mut()
        .chain(skeleton.w_hh_bwd.iter_mut())
    {
        m.data.clear();
    }
    let skeleton_text = serde_json::to_string(&skeleton).expect("snapshot json");
    let skeleton_meta =
        decode_snapshot_metadata_from_slice(skeleton_text.as_bytes()).expect("metadata");
    assert_eq!(skeleton_meta.matrix_synapses(2), expected);

    // No backward matrix and no recorded count, for a load that builds its
    // morphology (none stored): charged none (the payload floor covers it,
    // and the metadata pass warns), not its 24 x 24 cells.
    let mut value: serde_json::Value = serde_json::from_str(&older_text).expect("json");
    if let Some(state) = value["runtime_state"].as_object_mut() {
        state.remove("morph");
    }
    let built_text = value.to_string();
    value.as_object_mut().expect("object").remove("w_hh_bwd");
    let missing = decode_snapshot_metadata_from_slice(value.to_string().as_bytes()).expect("meta");
    assert!(!missing.stores_morphology);
    let counts = missing.matrix_synapses(2);
    assert_eq!(counts[2], None);
    assert_eq!(counts[1], expected[1]);
    let warned = match cfg!(all(feature = "morpho", feature = "growth3d")) {
        true => vec!["w_hh_bwd[0]".to_owned()],
        false => Vec::new(),
    };
    assert_eq!(uncounted_synapse_matrices(&missing), warned);
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    {
        let (shapes, sizes) = snapshot_weight_shapes(&missing);
        let loads = sparse::snapshot_sparse_loads(&missing, sizes.len(), true);
        let per_matrix = morphology_synapses_per_matrix(&missing, &shapes, &loads);
        assert_eq!(per_matrix[2], 0);
        assert_eq!(per_matrix[1], present.w_hh_fwd[0]);
        // Built on every counted matrix.
        let built = decode_snapshot_metadata_from_slice(built_text.as_bytes()).expect("meta");
        assert_eq!(
            estimate_morphology_synapses(&built),
            expected.iter().flatten().sum::<u64>()
        );
        // Restored when stored: its records, whatever the matrices say;
        // a matrix without a count is no warning then.
        assert_eq!(
            estimate_morphology_synapses(&older_meta),
            r.morph.synapses.len() as u64
        );
        let mut value: serde_json::Value = serde_json::from_str(&older_text).expect("json");
        value.as_object_mut().expect("object").remove("w_hh_bwd");
        let stored =
            decode_snapshot_metadata_from_slice(value.to_string().as_bytes()).expect("meta");
        assert!(stored.stores_morphology);
        assert!(uncounted_synapse_matrices(&stored).is_empty());
    }
    #[cfg(not(all(feature = "morpho", feature = "growth3d")))]
    let _ = built_text;
}

/// Round 3, 13: the point-only reconstruction an import routes for a
/// snapshot that stores none is charged a connection each (its present
/// synapses), within its budget: the recorded request, else the default.
/// Above a budget, with every matrix counted, none: the import counts the
/// connections and builds nothing. One the snapshot stores is kept, not
/// routed.
#[cfg(feature = "growth3d")]
#[test]
fn the_point_only_reconstruction_is_charged_within_its_budget() {
    if std::env::var_os("NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS").is_some() {
        eprintln!("NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS is set: skipped");
        return;
    }
    let dense = twin(&small_network(1, true, true, false), WeightStorage::Dense);
    let snapshot = dense.snapshot();
    let present = snapshot.present_synapses.clone().expect("counted");
    let connections = present.w_in
        + present.w_out
        + [&present.w_hh_fwd, &present.w_hh_bwd, &present.w_hh_rec]
            .into_iter()
            .flatten()
            .sum::<u64>();
    assert!(connections > 1 && connections < 50_000, "{connections}");
    let value = serde_json::to_value(&snapshot).expect("json");
    let meta_of = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut value = value.clone();
        edit(&mut value);
        let text = value.to_string();
        (
            decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata"),
            text.len() as u64,
        )
    };
    let charged = |edit: &dyn Fn(&mut serde_json::Value)| {
        let (meta, bytes) = meta_of(edit);
        let breakdown = estimate_runner_memory_breakdown(&meta, bytes);
        breakdown
            .steady
            .iter()
            .find(|&&(item, _)| item == BREAKDOWN_POINT_RECONSTRUCTION)
            .map(|&(_, bytes)| bytes)
            .expect("a reconstruction item")
    };
    let per = ESTIMATE_POINT_RECONSTRUCTION_BYTES_PER_CONNECTION;
    let none_stored = |value: &mut serde_json::Value| {
        value["procedural_reconstruction"] = serde_json::Value::Null;
    };
    assert_eq!(
        charged(&none_stored),
        connections * per,
        "the default budget"
    );
    let recorded = |max_connections: u64| {
        move |value: &mut serde_json::Value| {
            none_stored(value);
            value["procedural_reconstruction_budget"] =
                serde_json::json!({ "tier": "resources", "max_connections": max_connections });
        }
    };
    assert_eq!(charged(&recorded(0)), connections * per, "no limit");
    assert_eq!(charged(&recorded(connections)), connections * per);
    assert_eq!(charged(&recorded(connections - 1)), 0, "above its budget");
    let stored = |value: &mut serde_json::Value| {
        value["procedural_reconstruction"] = serde_json::json!({});
    };
    assert_eq!(charged(&stored), 0, "a stored one is kept");

    // Round 4, nit 13: what a load carries, so that a worker whose own
    // budget routes more charges itself the difference. Set to 0 (no
    // limit), the worker routes every connection.
    let charge_of = |edit: &dyn Fn(&mut serde_json::Value)| {
        PointReconstructionCharge::of_snapshot(&meta_of(edit).0)
    };
    let over = charge_of(&recorded(connections - 1));
    assert_eq!(
        (
            over.connections,
            over.counted,
            over.recorded_budget,
            over.charged
        ),
        (connections, true, Some(connections - 1), 0)
    );
    assert_eq!(over.routed_under(Some("0")), connections, "no limit here");
    assert_eq!(over.shortfall_bytes_under(Some("0")), connections * per);
    assert_eq!(over.shortfall_bytes_under(None), 0, "the same setting");
    assert_eq!(over.routed_under(Some("1")), 0, "above this budget");
    let default = charge_of(&none_stored);
    assert_eq!(
        (default.recorded_budget, default.charged),
        (None, connections)
    );
    assert_eq!(
        default.shortfall_bytes_under(Some("1")),
        0,
        "never below the charge"
    );
    let uncounted = PointReconstructionCharge {
        counted: false,
        ..over
    };
    assert_eq!(uncounted.routed_under(Some("1")), 1, "at most the budget");
    assert_eq!(
        charge_of(&stored),
        PointReconstructionCharge::default(),
        "a stored one is kept"
    );
}
