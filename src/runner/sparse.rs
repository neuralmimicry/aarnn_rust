// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Row-sparse recurrent weights in the runner (sidecar storage).
//!
//! A recurrent layer `l` is sparse when `sparse_rec[l]` holds its
//! [`SparseRows`]; its dense slot `w_hh_rec[l]` then holds an `(H, 0)`
//! placeholder, so `nrows()` stays the layer size and any unported dense
//! access finds no column (`get` returns `None`, indexing panics) instead of
//! reading a wrong weight. Dense layers never enter a sparse branch, so a
//! network that selects no sparse storage runs exactly the code it ran
//! before. See `docs/execplans/sparse-recurrent-weights.md`.

use super::*;
use crate::aarnn::sparse::{
    Csr, DriveAccumulator, RowView, RowViewMut, RowsRef, SparseRow, SparseRows,
};
use crate::config::WeightStorage;

// ------------------------------------------------- snapshot wire form

/// Snapshot format written when a matrix is stored as CSR.
pub(super) const SNAPSHOT_FORMAT_CSR: u32 = 1;
/// Newest snapshot format this binary reads.
pub(super) const SNAPSHOT_FORMAT_VERSION: u32 = SNAPSHOT_FORMAT_CSR;

/// The serialized form of [`Matrix2`] and [`Matrix2U32`]: `rows`, `cols`
/// and `data` or `csr`. A CSR matrix is written without `data`, because
/// binaries from before CSR snapshots read `data: []` as an all-zero
/// matrix (an empty brain, silently) and refuse a matrix with no `data`.
/// Reading needs `data` or `csr`.
#[derive(Deserialize)]
pub(crate) struct MatrixWire<T, C> {
    rows: usize,
    cols: usize,
    #[serde(default)]
    data: Option<Vec<T>>,
    #[serde(default)]
    csr: Option<C>,
}

type MatrixParts<T, C> = (usize, usize, Vec<T>, Option<C>);

fn matrix_parts<T, C>(w: MatrixWire<T, C>) -> Result<MatrixParts<T, C>, String> {
    if w.data.is_none() && w.csr.is_none() {
        return Err("snapshot matrix has neither `data` nor `csr`".into());
    }
    Ok((w.rows, w.cols, w.data.unwrap_or_default(), w.csr))
}

impl TryFrom<MatrixWire<f64, Csr<f64>>> for Matrix2 {
    type Error = String;
    fn try_from(w: MatrixWire<f64, Csr<f64>>) -> Result<Self, String> {
        let (rows, cols, data, csr) = matrix_parts(w)?;
        Ok(Matrix2 {
            rows,
            cols,
            data,
            csr,
        })
    }
}

impl TryFrom<MatrixWire<u32, Csr<u32>>> for Matrix2U32 {
    type Error = String;
    fn try_from(w: MatrixWire<u32, Csr<u32>>) -> Result<Self, String> {
        let (rows, cols, data, csr) = matrix_parts(w)?;
        Ok(Matrix2U32 {
            rows,
            cols,
            data,
            csr,
        })
    }
}

/// Writes `rows`, `cols`, then `data` (a dense matrix: the bytes the
/// derived form wrote) or `csr` (with `data` left out when it is empty).
fn serialize_matrix<S: serde::Serializer, T: Serialize, C: Serialize>(
    s: S,
    name: &'static str,
    (rows, cols): (usize, usize),
    data: &[T],
    csr: Option<&C>,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeStruct;
    let mut st = s.serialize_struct(name, 3)?;
    st.serialize_field("rows", &rows)?;
    st.serialize_field("cols", &cols)?;
    if csr.is_none() || !data.is_empty() {
        st.serialize_field("data", data)?;
    } else {
        st.skip_field("data")?;
    }
    match csr {
        Some(csr) => st.serialize_field("csr", csr)?,
        None => st.skip_field("csr")?,
    }
    st.end()
}

impl Serialize for Matrix2 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let shape = (self.rows, self.cols);
        serialize_matrix(s, "Matrix2", shape, &self.data, self.csr.as_ref())
    }
}

impl Serialize for Matrix2U32 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let shape = (self.rows, self.cols);
        serialize_matrix(s, "Matrix2U32", shape, &self.data, self.csr.as_ref())
    }
}

/// `skip_serializing_if` of `Snapshot::format_version`.
pub(super) fn is_unversioned_format(v: &u32) -> bool {
    *v == 0
}

/// The format `snap` is written in: [`SNAPSHOT_FORMAT_CSR`] when any
/// weight or presence matrix is CSR, else 0.
pub(super) fn snapshot_format_of(snap: &Snapshot) -> u32 {
    let w = |m: &Matrix2| m.csr.is_some();
    let p = |m: &Matrix2U32| m.csr.is_some();
    let weights = std::iter::once(&snap.w_in)
        .chain(&snap.w_hh_fwd)
        .chain(&snap.w_hh_bwd)
        .chain(&snap.w_hh_rec)
        .chain(std::iter::once(&snap.w_out))
        .chain(&snap.w_gap)
        .any(w);
    let presence = snap.p_in.iter().any(p)
        || snap.p_out.iter().any(p)
        || [&snap.p_fwd, &snap.p_bwd, &snap.p_rec]
            .into_iter()
            .flatten()
            .any(|ms| ms.iter().any(p));
    if weights || presence {
        SNAPSHOT_FORMAT_CSR
    } else {
        0
    }
}

/// Refuses a snapshot in a newer format than this binary reads.
pub(super) fn check_snapshot_format(version: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        version <= SNAPSHOT_FORMAT_VERSION,
        "snapshot format {version} is newer than this binary reads \
         (format {SNAPSHOT_FORMAT_VERSION}); load it with a newer aarnn_rust"
    );
    Ok(())
}

/// Dense slot of a sparse layer: `rows` rows and no columns.
pub(super) fn sparse_placeholder(rows: usize) -> Array2<f64> {
    Array2::zeros((rows, 0))
}

/// Recurrent spike drive of one sparse row, added to `acc` in ascending
/// presynaptic order: the additions of the dense loop over every
/// presynaptic cell, without the `+0.0` of the absent synapses (exact).
/// `stp`: the release fraction per presynaptic cell when short-term
/// plasticity is on (a missing entry reads 0, as in the dense loop).
/// Generic over the accumulator: `f64` is the net sum, `SplitDrive` keeps
/// excitation and inhibition apart in the same pass.
#[inline]
pub(super) fn sparse_spike_drive<A: DriveAccumulator>(
    row: &SparseRow,
    mut acc: A,
    spikes: Option<&Array1<i8>>,
    stp: Option<&[f64]>,
) -> A {
    let Some(spikes) = spikes else {
        return acc;
    };
    for (i, w) in row.stored() {
        if spikes.get(i).copied().unwrap_or(0) != 0 {
            let stp_scale = match stp {
                Some(release) => release.get(i).copied().unwrap_or(0.0),
                None => 1.0,
            };
            acc.add_synapse(w, w * stp_scale);
        }
    }
    acc
}

/// Bytes of the dense form above which a CSR matrix that must be dense
/// (one without sparse support yet) is refused at import
/// (`NM_WEIGHT_DENSIFY_MAX_BYTES`, default 32 GiB).
fn densify_max_bytes() -> u128 {
    static VALUE: OnceLock<u128> = OnceLock::new();
    *VALUE.get_or_init(|| {
        std::env::var("NM_WEIGHT_DENSIFY_MAX_BYTES")
            .ok()
            .and_then(|v| v.trim().parse::<u128>().ok())
            .unwrap_or(32u128 << 30)
    })
}

/// A snapshot matrix as a dense array: CSR is densified (within the
/// densify budget), dense data is taken as it is.
pub(super) fn dense_from_snapshot_matrix(matrix: Matrix2) -> anyhow::Result<Array2<f64>> {
    let Some(csr) = matrix.csr else {
        return nd_from_mat_owned(matrix);
    };
    let bytes = SparseRows::dense_bytes(matrix.rows, matrix.cols);
    anyhow::ensure!(
        bytes <= densify_max_bytes(),
        "snapshot CSR matrix {}x{} would take {} bytes dense (limit {}, \
         NM_WEIGHT_DENSIFY_MAX_BYTES); this matrix has no sparse storage yet",
        matrix.rows,
        matrix.cols,
        bytes,
        densify_max_bytes()
    );
    let sparse = SparseRows::from_csr(matrix.rows, matrix.cols, csr)
        .map_err(|e| anyhow::anyhow!("invalid snapshot CSR matrix: {e}"))?;
    Ok(sparse.to_dense())
}

/// A snapshot presence matrix as counters (dense data or CSR).
pub(super) fn presence_from_snapshot_matrix(m: Matrix2U32) -> anyhow::Result<PresenceCounts> {
    match m.csr {
        Some(csr) => PresenceCounts::from_csr(m.rows, m.cols, csr)
            .map_err(|e| anyhow::anyhow!("invalid snapshot CSR presence matrix: {e}")),
        None => nd_from_mat_u32_owned(m).map(PresenceCounts::from_dense),
    }
}

/// Snapshot form of a sparse matrix.
pub(super) fn snapshot_matrix_of_sparse(m: &SparseRows) -> Matrix2 {
    Matrix2 {
        rows: m.nrows(),
        cols: m.ncols(),
        data: Vec::new(),
        csr: Some(m.to_csr()),
    }
}

/// Resize sparse `m` to `dim` as the dense resize code rebuilds its
/// matrix: the old synapses inside `keep` (rows x columns) kept, then the
/// non-zero entries of `block` written at offset `at` (row, column).
pub(super) fn resize_with_block(
    m: &mut SparseRows,
    dim: (usize, usize),
    keep: (usize, usize),
    block: &Array2<f64>,
    at: (usize, usize),
) {
    m.resize(keep.0.min(m.nrows()), keep.1.min(m.ncols()));
    m.resize(dim.0, dim.1);
    for ((r, c), &v) in block.indexed_iter() {
        if v != 0.0 {
            m.set(at.0 + r, at.1 + c, v);
        }
    }
}

/// Non-zero synapses per column of `m` (one pass over the stored ones).
pub(super) fn column_counts(m: &SparseRows) -> Vec<usize> {
    let mut counts = vec![0usize; m.ncols()];
    for (_, c, w) in m.iter() {
        if w != 0.0
            && let Some(n) = counts.get_mut(c)
        {
            *n += 1;
        }
    }
    counts
}

/// Whether a snapshot matrix of `rows x cols` (given as CSR when `csr`)
/// loads sparse under `storage`: never when dense, always when sparse, and
/// under auto when it is CSR or its dense form exceeds `dense_max_bytes`.
/// The import ([`load_matrix`]) and the memory estimate decide alike.
pub(super) fn stores_sparse(
    storage: WeightStorage,
    dense_max_bytes: u64,
    (rows, cols): (usize, usize),
    csr: bool,
) -> bool {
    match storage {
        WeightStorage::Dense => false,
        WeightStorage::Sparse => true,
        WeightStorage::Auto => {
            csr || SparseRows::dense_bytes(rows, cols) > u128::from(dense_max_bytes)
        }
    }
}

/// Why the density of a matrix may not decide its storage under `net`
/// (`None`: it may, [`sparse_by_density`]): the rule is off, or `net` turns
/// on what sparse layers do not run (an import would refuse them,
/// [`check_sparse_net`] and `check_sparse_rewiring`). `has_runtime_state`:
/// whether the snapshot carries its runtime state (import rewiring runs
/// only without it).
pub(super) fn density_rule_blocker(
    net: &NetworkConfig,
    has_runtime_state: bool,
) -> Option<&'static str> {
    let max = net.weight_storage_sparse_density_max;
    if max.is_nan() || max <= 0.0 {
        Some("off (weight_storage_sparse_density_max = 0)")
    } else if net.use_morphology {
        Some("routed morphology (use_morphology)")
    } else if !has_runtime_state && import_rewiring_changes_synapses(net) {
        Some("import rewiring of a network file")
    } else {
        None
    }
}

/// Whether the density of a `rows x cols` matrix decides its storage under
/// `net`: the rule applies ([`density_rule_blocker`]) and the matrix is at
/// least `weight_storage_density_min_bytes` dense. Only then are its
/// non-zero values counted.
fn density_applies(
    net: &NetworkConfig,
    (rows, cols): (usize, usize),
    has_runtime_state: bool,
) -> bool {
    rows > 0
        && cols > 0
        && SparseRows::dense_bytes(rows, cols) >= u128::from(net.weight_storage_density_min_bytes)
        && density_rule_blocker(net, has_runtime_state).is_none()
}

/// Whether a `rows x cols` matrix of `nonzero` synapses (`None`: unknown)
/// loads sparse by its density, whatever the storage: it holds fewer than
/// `weight_storage_sparse_density_max` of its cells and its density decides
/// ([`density_applies`]). Exact: an absent synapse adds nothing to any sum
/// (`sparse_spike_drive`), so a sparse layer runs as the dense one does
/// (`sparse_tests::a_layer_sparse_by_density_steps_like_its_dense_form`).
pub(super) fn sparse_by_density(
    net: &NetworkConfig,
    (rows, cols): (usize, usize),
    nonzero: Option<u64>,
    has_runtime_state: bool,
) -> bool {
    let cells = rows as f64 * cols as f64;
    density_applies(net, (rows, cols), has_runtime_state)
        && nonzero.is_some_and(|n| (n as f64) < net.weight_storage_sparse_density_max * cells)
}

/// Whether a matrix loads sparse under `net`: by its storage
/// ([`stores_sparse`]) or by its density ([`sparse_by_density`]). The
/// import ([`load_matrix`]) and the memory estimate decide alike: both
/// count the synapses of dense `data` (the metadata decoder while it reads
/// them, [`SnapshotMatrixMetadata::known_synapses`]).
pub(super) fn loads_sparse_under(
    net: &NetworkConfig,
    shape: (usize, usize),
    csr: bool,
    nonzero: Option<u64>,
    has_runtime_state: bool,
) -> bool {
    stores_sparse(
        net.weight_storage,
        net.weight_storage_dense_max_bytes,
        shape,
        csr,
    ) || sparse_by_density(net, shape, nonzero, has_runtime_state)
}

/// Synapses of snapshot matrix `m` when its density decides its storage
/// ([`density_applies`]; `None` otherwise, and for a shape-only matrix): its
/// CSR entries, or the non-zero values of its dense `data`, counted.
fn snapshot_matrix_nonzero(
    net: &NetworkConfig,
    m: &Matrix2,
    has_runtime_state: bool,
) -> Option<u64> {
    if !density_applies(net, (m.rows, m.cols), has_runtime_state) {
        return None;
    }
    match &m.csr {
        Some(csr) => Some(csr.indptr.last().copied().unwrap_or(0)),
        None if m.data.is_empty() => None,
        None => Some(m.data.iter().filter(|&&w| w != 0.0).count() as u64),
    }
}

/// Load one snapshot matrix under `net` (see [`load_recurrent_matrices`]):
/// its dense array, or a placeholder of its row count and its sparse rows.
/// `has_runtime_state`: whether the snapshot carries its runtime state.
pub(super) fn load_matrix(
    name: &str,
    m: Matrix2,
    net: &NetworkConfig,
    has_runtime_state: bool,
) -> anyhow::Result<(Array2<f64>, Option<SparseRows>)> {
    let (rows, cols) = (m.rows, m.cols);
    let nonzero = snapshot_matrix_nonzero(net, &m, has_runtime_state);
    let csr = m.csr.is_some();
    if !loads_sparse_under(net, (rows, cols), csr, nonzero, has_runtime_state) {
        return Ok((dense_from_snapshot_matrix(m)?, None));
    }
    let by_storage = stores_sparse(
        net.weight_storage,
        net.weight_storage_dense_max_bytes,
        (rows, cols),
        csr,
    );
    if !by_storage && let Some(nonzero) = nonzero {
        nm_log!(
            "[weights] {name} ({rows} x {cols}, {nonzero} synapses: {:.3} % of its cells) loads \
             sparse by its density (below {} %, weight_storage_sparse_density_max); it runs \
             exactly as dense",
            100.0 * nonzero as f64 / (rows as f64 * cols as f64),
            100.0 * net.weight_storage_sparse_density_max
        );
    }
    let rows_sparse = match m.csr {
        Some(csr) => SparseRows::from_csr(rows, cols, csr)
            .map_err(|e| anyhow::anyhow!("invalid CSR in {name}: {e}"))?,
        // Shape-only (a neuron-shard skeleton): no synapses.
        None if m.data.is_empty() => SparseRows::zeros(rows, cols),
        None => SparseRows::from_dense(&nd_from_mat_owned(m)?),
    };
    Ok((sparse_placeholder(rows_sparse.nrows()), Some(rows_sparse)))
}

/// Load the snapshot's recurrent matrices under `net`: CSR is built
/// straight into [`SparseRows`] (never densified) unless the network asks
/// for dense storage and the matrix is too dense for its density to decide
/// ([`loads_sparse_under`]).
pub(super) fn load_recurrent_matrices(
    matrices: Vec<Matrix2>,
    net: &NetworkConfig,
    has_runtime_state: bool,
) -> anyhow::Result<(Vec<Array2<f64>>, Vec<Option<SparseRows>>)> {
    let mut dense = Vec::with_capacity(matrices.len());
    let mut sparse = Vec::with_capacity(matrices.len());
    for (l, m) in matrices.into_iter().enumerate() {
        let name = format!("w_hh_rec[{l}]");
        let (d, sp) = load_matrix(&name, m, net, has_runtime_state)?;
        dense.push(d);
        sparse.push(sp);
    }
    Ok((dense, sparse))
}

// ------------------------------------------------- loading a snapshot

impl Snapshot {
    /// Whether any of its weight matrices (`w_in`, `w_hh_rec`, `w_out`)
    /// loads sparse under its network's storage ([`stores_sparse`]). Such a
    /// snapshot is imported into an import shell
    /// ([`Runner::for_snapshot_import`]). A matrix that loads sparse only by
    /// its density ([`sparse_by_density`]) does not count: it changes how
    /// the import stores it, not the runner the snapshot is imported into.
    pub fn loads_sparse(&self) -> bool {
        let net = &self.net;
        let sparse = |m: &Matrix2| {
            stores_sparse(
                net.weight_storage,
                net.weight_storage_dense_max_bytes,
                (m.rows, m.cols),
                m.csr.is_some(),
            )
        };
        sparse(&self.w_in) || sparse(&self.w_out) || self.w_hh_rec.iter().any(sparse)
    }
}

impl Runner {
    /// The runner a snapshot is imported into, for `net` (the configuration
    /// the loader derives from the snapshot). It is always an import shell:
    /// [`Runner::new`] of `net` would build its matrices at the configured
    /// size and its morphology, only for the import to replace them.
    ///
    /// - For a snapshot that loads sparse by its storage (`loads_sparse`:
    ///   [`Snapshot::loads_sparse`]):
    ///   an [`Runner::import_shell`] (`net` unused), as before. A
    ///   connectome's configuration built dense is BANC's 160,000 cells:
    ///   205 GB. Its import takes the I/O defaults (feedback map, growth
    ///   I/O targets) of the snapshot's own configuration, as every sparse
    ///   load did before; they differ from `net`'s where `net` changes them
    ///   (`LoadNetwork` forces growth on for an AARNN network), so this is
    ///   not the runner [`Runner::new`] of `net` would have imported into.
    ///   Taking `net`'s would change the growth I/O targets of the sparse
    ///   connectomes in production, which is not this path's to decide.
    /// - For one that loads dense: an [`Runner::import_shell_for`] `net`,
    ///   which also sets what [`Runner::new`] of `net` sets and an import
    ///   keeps. It used to be [`Runner::new`] of `net`: for BANC v888's
    ///   placeholder (six configured layers of 18,189 cells, stored as one
    ///   of 18,189 and five of one) 39.4 GiB before the import, of a 45.6 GiB
    ///   peak.
    ///
    /// Either loads the runner the load path loaded before the import shell
    /// (`sparse_tests::shell_import_matches_new`,
    /// `sparse_tests::the_import_shell_loads_what_the_configured_runner_loaded`):
    /// the dense one what importing into [`Runner::new`] of `net` loads.
    /// Only for a runner that imports a snapshot: with none to import, build
    /// [`Runner::new`].
    ///
    /// Panics where [`Runner::new`] does; a snapshot from outside the
    /// program is given [`Self::try_for_snapshot_import`].
    pub fn for_snapshot_import(
        lif: LIFParams,
        stdp: STDPParams,
        net: NetworkConfig,
        neuron_model: NeuronModel,
        learning: Learning,
        loads_sparse: bool,
    ) -> Self {
        Self::try_for_snapshot_import(lif, stdp, net, neuron_model, learning, loads_sparse)
            .unwrap_or_else(|error| panic!("[error] {error}"))
    }

    /// [`Self::for_snapshot_import`], refusing with an error, not a panic, a
    /// network whose synaptic reversal potentials this model cannot run
    /// ([`Runner::try_new`]). An import shell is not refused here: the
    /// import into it refuses the snapshot's network
    /// ([`Runner::import_snapshot`]).
    pub fn try_for_snapshot_import(
        lif: LIFParams,
        stdp: STDPParams,
        net: NetworkConfig,
        neuron_model: NeuronModel,
        learning: Learning,
        loads_sparse: bool,
    ) -> anyhow::Result<Self> {
        if loads_sparse {
            return Ok(Self::import_shell(lif, stdp, neuron_model, learning));
        }
        // What `Runner::try_new` of `net` refuses (the import refuses the
        // snapshot's own network again).
        if let Some(msg) = refuse_synaptic_reversals(&net, neuron_model) {
            anyhow::bail!("[synaptic] {msg}");
        }
        Ok(Self::import_shell_for(
            lif,
            stdp,
            &net,
            neuron_model,
            learning,
        ))
    }
}

/// A snapshot weight matrix as the metadata decoder reads it: its shape,
/// how many synapses its CSR form holds, and how many values of its dense
/// `data` are not zero. Values are counted, not stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SnapshotMatrixMetadata {
    pub rows: usize,
    pub cols: usize,
    /// Entries of its CSR form (the last `csr.indptr` offset); `None` when
    /// it is given as dense `data`.
    #[serde(rename = "csr", deserialize_with = "csr_entries")]
    pub csr_entries: Option<u64>,
    /// Values of its dense `data` and how many are not zero (an empty
    /// `data` is a shape-only matrix: no synapses).
    #[serde(rename = "data", deserialize_with = "dense_census")]
    pub data: DenseCensus,
}

/// What [`SnapshotMatrixMetadata`] counts of a matrix's dense `data`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DenseCensus {
    /// Values it holds.
    pub values: u64,
    /// Values other than zero (`-0.0` is zero): the synapses an import of
    /// it holds (`SparseRows::from_dense`) and its morphology routes.
    pub nonzero: u64,
}

impl SnapshotMatrixMetadata {
    /// Whether it loads sparse under `net` ([`loads_sparse_under`]), by its
    /// storage or, when the decoder knows its synapses
    /// ([`Self::known_synapses`]), by its density. `has_runtime_state`:
    /// whether the snapshot carries its runtime state.
    pub fn loads_sparse(&self, net: &NetworkConfig, has_runtime_state: bool) -> bool {
        loads_sparse_under(
            net,
            (self.rows, self.cols),
            self.csr_entries.is_some(),
            self.known_synapses(),
            has_runtime_state,
        )
    }

    /// Whether it loads sparse by `net`'s storage alone ([`stores_sparse`]).
    pub fn stores_sparse(&self, net: &NetworkConfig) -> bool {
        stores_sparse(
            net.weight_storage,
            net.weight_storage_dense_max_bytes,
            (self.rows, self.cols),
            self.csr_entries.is_some(),
        )
    }

    /// Its synapses as the decoder counted them: the entries of its CSR
    /// form, or the non-zero values of its dense `data` (the import counts
    /// them alike, `snapshot_matrix_nonzero`); `None` for a shape-only
    /// matrix.
    pub fn known_synapses(&self) -> Option<u64> {
        match self.csr_entries {
            Some(entries) => Some(entries),
            None if self.has_data() => Some(self.data.nonzero),
            None => None,
        }
    }

    /// Whether its dense `data` holds any value (an empty one is a
    /// shape-only matrix: no synapses).
    pub fn has_data(&self) -> bool {
        self.data.values > 0
    }

    /// Synapses it holds stored sparse: its CSR entries, none when
    /// shape-only, and the non-zero values of dense `data` (those
    /// `SparseRows::from_dense` keeps).
    pub fn sparse_entries(&self) -> u64 {
        self.known_synapses().unwrap_or(0)
    }
}

impl SnapshotMetadata {
    /// Whether any matrix loads sparse, by its storage or by its density,
    /// from the metadata alone. Unlike [`Snapshot::loads_sparse`], which
    /// picks the runner a snapshot is imported into, density counts.
    pub fn loads_sparse(&self) -> bool {
        self.sparse_matrices()
            .any(|m| m.loads_sparse(&self.net, self.has_runtime_state))
    }

    /// Whether a matrix loads sparse by the network's storage alone
    /// ([`stores_sparse`]), not by its density: the networks (complete
    /// connectomes) whose cells the sparse per-cell charge was fitted on.
    pub fn loads_sparse_by_storage(&self) -> bool {
        self.sparse_matrices().any(|m| m.stores_sparse(&self.net))
    }

    /// Why a matrix's density may not decide its storage for this snapshot
    /// (`None`: it may), for audits (`examples/mem_audit.rs`).
    #[allow(dead_code)] // audits only: the binary does not call it
    pub fn density_rule_blocker(&self) -> Option<&'static str> {
        density_rule_blocker(&self.net, self.has_runtime_state)
    }

    /// Whether a `rows x cols` matrix of this snapshot holding `synapses`
    /// non-zero values loads sparse by its density ([`sparse_by_density`]),
    /// for audits that counted them (`examples/mem_audit.rs`).
    #[allow(dead_code)] // audits only: the binary does not call it
    pub fn loads_sparse_by_density(&self, rows: usize, cols: usize, synapses: u64) -> bool {
        sparse_by_density(
            &self.net,
            (rows, cols),
            Some(synapses),
            self.has_runtime_state,
        )
    }

    /// The matrices that may load sparse: `w_in`, `w_hh_rec`, `w_out`.
    fn sparse_matrices(&self) -> impl Iterator<Item = &SnapshotMatrixMetadata> {
        std::iter::once(&self.w_in)
            .chain(&self.w_hh_rec)
            .chain(std::iter::once(&self.w_out))
    }
}

/// The offsets of a CSR object (`indptr`); its indices and values are
/// skipped.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct CsrOffsets {
    pub(super) indptr: Vec<u64>,
}

impl CsrOffsets {
    /// Entries per row, `rows` rows (missing offsets: empty rows).
    pub(super) fn row_entries(&self, rows: usize) -> impl Iterator<Item = u64> + '_ {
        (0..rows).map(|r| match (self.indptr.get(r), self.indptr.get(r + 1)) {
            (Some(&a), Some(&b)) => b.saturating_sub(a),
            _ => 0,
        })
    }

    pub(super) fn entries(&self) -> u64 {
        self.indptr.last().copied().unwrap_or(0)
    }
}

fn csr_entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<CsrOffsets>::deserialize(d)?.map(|csr| csr.entries()))
}

/// The values of a sequence of numbers (`null`: none) and how many are not
/// zero, read one by one; nothing is stored.
fn dense_census<'de, D: serde::Deserializer<'de>>(d: D) -> Result<DenseCensus, D::Error> {
    struct Census;
    impl<'de> serde::de::Visitor<'de> for Census {
        type Value = DenseCensus;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a sequence of numbers or null")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<DenseCensus, E> {
            Ok(DenseCensus::default())
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<DenseCensus, A::Error> {
            let mut census = DenseCensus::default();
            while let Some(NonZero(nonzero)) = seq.next_element::<NonZero>()? {
                census.values += 1;
                census.nonzero += u64::from(nonzero);
            }
            Ok(census)
        }
    }
    d.deserialize_any(Census)
}

/// Whether one value of dense `data` is not zero. Anything but a number
/// counts as a synapse and is skipped: `null` (how JSON writes a non-finite
/// weight), or a broken value, which the full decode refuses (the metadata
/// of a checkpoint whose weights do not decode still reads).
struct NonZero(bool);

impl<'de> Deserialize<'de> for NonZero {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Value;
        impl<'de> serde::de::Visitor<'de> for Value {
            type Value = NonZero;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a number")
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<NonZero, E> {
                Ok(NonZero(v != 0.0))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<NonZero, E> {
                Ok(NonZero(v != 0))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<NonZero, E> {
                Ok(NonZero(v != 0))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<NonZero, E> {
                Ok(NonZero(true))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<NonZero, E> {
                Ok(NonZero(true))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<NonZero, E> {
                Ok(NonZero(true))
            }
            fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<NonZero, E> {
                Ok(NonZero(true))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<NonZero, E> {
                Ok(NonZero(true))
            }
            fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<NonZero, D2::Error> {
                NonZero::deserialize(d)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<NonZero, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(NonZero(true))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<NonZero, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(NonZero(true))
            }
        }
        d.deserialize_any(Value)
    }
}

/// A snapshot matrix that loads sparse, for the memory estimate.
#[derive(Clone, Copy, Debug)]
pub(super) struct SparseLoad {
    /// Synapses it stores ([`SnapshotMatrixMetadata::sparse_entries`]).
    pub(super) entries: u64,
    /// Given as CSR (else as dense `data`, decoded dense).
    pub(super) csr: bool,
}

/// For the weight matrices [`super::estimate_runner_memory`] models (input;
/// forward and backward between each pair of the `layers` hidden layers;
/// recurrent; output), each one that loads sparse, `None` for one that
/// loads dense. Forward and backward matrices are always dense. `density`:
/// a matrix may load sparse by its density (M7.2b), as this build's import
/// decides; without it, by the network's storage alone, as a worker that
/// predates the density rule decides.
pub(super) fn snapshot_sparse_loads(
    meta: &SnapshotMetadata,
    layers: usize,
    density: bool,
) -> Vec<Option<SparseLoad>> {
    let layers = layers.max(1);
    let sparse = |m: &SnapshotMatrixMetadata| {
        match density {
            true => m.loads_sparse(&meta.net, meta.has_runtime_state),
            false => m.stores_sparse(&meta.net),
        }
        .then(|| SparseLoad {
            entries: m.sparse_entries(),
            csr: m.csr_entries.is_some(),
        })
    };
    let mut out = vec![None; 3 * layers];
    out[0] = sparse(&meta.w_in);
    for l in 0..layers {
        out[2 * layers - 1 + l] = meta.w_hh_rec.get(l).and_then(sparse);
    }
    out[3 * layers - 1] = sparse(&meta.w_out);
    out
}

impl SnapshotMetadata {
    /// The synapses of each weight matrix, in the order
    /// [`snapshot_sparse_loads`] lists them (`w_in`, the forward and
    /// backward matrices between layers by pairs, the recurrent ones,
    /// `w_out`), for the morphology charge: the larger of the count its
    /// writer recorded ([`super::PresentSynapses`]) and the one the metadata
    /// pass made ([`SnapshotMatrixMetadata::known_synapses`]; a shape-only
    /// matrix holds none). The two agree for a file one writer wrote; a
    /// skeleton snapshot's shape-only matrices keep the recorded counts of
    /// the morphology it stores. `None` for a matrix the snapshot does not
    /// have and whose count was not recorded: never every cell.
    pub fn matrix_synapses(&self, layers: usize) -> Vec<Option<u64>> {
        let layers = layers.max(1);
        let counted =
            |m: Option<&SnapshotMatrixMetadata>| m.map(|m| m.known_synapses().unwrap_or(0));
        let written = self.present_synapses.as_ref();
        let recorded = |pick: fn(&super::PresentSynapses) -> &[u64], l: usize| {
            written.and_then(|w| pick(w).get(l).copied())
        };
        let larger = |counted: Option<u64>, written: Option<u64>| match (counted, written) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut out = vec![None; 3 * layers];
        out[0] = larger(counted(Some(&self.w_in)), written.map(|w| w.w_in));
        for l in 0..layers - 1 {
            out[1 + 2 * l] = larger(counted(self.w_hh_fwd.get(l)), recorded(|w| &w.w_hh_fwd, l));
            out[2 + 2 * l] = larger(counted(self.w_hh_bwd.get(l)), recorded(|w| &w.w_hh_bwd, l));
        }
        for l in 0..layers {
            out[2 * layers - 1 + l] =
                larger(counted(self.w_hh_rec.get(l)), recorded(|w| &w.w_hh_rec, l));
        }
        out[3 * layers - 1] = larger(counted(Some(&self.w_out)), written.map(|w| w.w_out));
        out
    }
}

/// Heap bytes of a sparse matrix of `rows` rows holding `entries` synapses
/// once imported ([`SparseRows::from_csr`]: a header per row, every row
/// at its exact size).
pub(super) fn sparse_rows_bytes(rows: u64, entries: u64) -> u64 {
    let entry = (std::mem::size_of::<u32>() + std::mem::size_of::<f64>()) as u64;
    rows.saturating_mul(std::mem::size_of::<SparseRow>() as u64)
        .saturating_add(entries.saturating_mul(entry))
}

/// Heap bytes of the presence ledger's track of such a matrix
/// (`PresenceTrack::from_sparse`: the present columns of each row and a
/// clock per row).
pub(super) fn sparse_track_bytes(rows: u64, entries: u64) -> u64 {
    let row = (std::mem::size_of::<Vec<u32>>() + std::mem::size_of::<u64>()) as u64;
    rows.saturating_mul(row)
        .saturating_add(entries.saturating_mul(std::mem::size_of::<u32>() as u64))
}

/// Bytes the JSON decoder holds for a CSR matrix of `rows` rows and
/// `entries` entries of `value_bytes` each: its offsets, indices and values,
/// each in a vector grown by doubling.
pub(super) fn decoded_csr_bytes(rows: u64, entries: u64, value_bytes: u64) -> u64 {
    let entries = entries.next_power_of_two();
    rows.saturating_add(1)
        .next_power_of_two()
        .saturating_mul(8)
        .saturating_add(entries.saturating_mul(4 + value_bytes))
}

/// The features `net` turns on that sparse layers (`any_sparse`) cannot run
/// are refused: routed morphology. Checked before an import or a
/// configuration changes the runner.
pub(super) fn check_sparse_net(net: &NetworkConfig, any_sparse: bool) -> anyhow::Result<()> {
    if any_sparse && net.use_morphology && net.weight_storage.is_dense() {
        // Under dense storage only density makes a layer sparse.
        anyhow::bail!(
            "sparse recurrent weights do not support routed morphology yet \
             (use_morphology = true), and this network's layers loaded sparse by \
             their density (weight_storage_sparse_density_max); re-import it with \
             weight_storage_sparse_density_max = 0 to run it with routed morphology"
        );
    }
    if any_sparse && net.use_morphology {
        anyhow::bail!(
            "sparse recurrent weights do not support routed morphology yet \
             (use_morphology = true); import with weight_storage = \"dense\" \
             or use_morphology = false"
        );
    }
    Ok(())
}

/// Import rewiring (`apply_import_topology_sparse_rewiring`) has no sparse
/// form: an import with sparse layers that it would change (the flag on and
/// parameters other than the identity, as that function's early returns
/// read them, and no runtime state) is refused. Designed networks are small
/// enough to import dense.
#[cfg(feature = "growth3d")]
pub(super) fn check_sparse_rewiring(
    net: &NetworkConfig,
    any_sparse: bool,
    has_runtime_state: bool,
) -> anyhow::Result<()> {
    if has_runtime_state || !any_sparse || !import_rewiring_changes_synapses(net) {
        return Ok(());
    }
    let (keep_fraction, distance_k, region_bias) = import_rewiring_parameters(net);
    anyhow::bail!(
        "sparse weight storage does not support import topology rewiring \
         (aarnn_import_topology_rewire_enabled with keep_fraction={keep_fraction}, \
         distance attenuation {distance_k}, region_bias {region_bias}, on a snapshot \
         without runtime state); turn the rewiring off (a connectome keeps every \
         synapse), or import with weight_storage = \"dense\" to rewire it"
    )
}

/// Import rewiring's parameters as `apply_import_topology_sparse_rewiring`
/// reads them: keep fraction, distance attenuation, region bias.
#[cfg(feature = "growth3d")]
fn import_rewiring_parameters(net: &NetworkConfig) -> (f32, f64, f64) {
    let keep_fraction = net
        .aarnn_import_topology_rewire_keep_fraction
        .clamp(0.01, 1.0);
    let distance_k = net.aarnn_distance_attenuation_per_unit.max(0.0) as f64;
    let region_bias = net.aarnn_import_topology_rewire_region_bias.clamp(0.0, 1.0) as f64;
    (keep_fraction, distance_k, region_bias)
}

/// Whether import rewiring would change the synapses of a network file
/// (no runtime state) of `net`: the flag on and parameters other than the
/// identity, as that function's early returns read them.
#[cfg(feature = "growth3d")]
fn import_rewiring_changes_synapses(net: &NetworkConfig) -> bool {
    let (keep_fraction, distance_k, region_bias) = import_rewiring_parameters(net);
    let identity =
        keep_fraction >= 0.999 && distance_k <= f64::EPSILON && region_bias <= f64::EPSILON;
    net.aarnn_import_topology_rewire_enabled && !identity
}

/// Without `growth3d` there is no import rewiring.
#[cfg(not(feature = "growth3d"))]
fn import_rewiring_changes_synapses(_net: &NetworkConfig) -> bool {
    false
}

/// A request for sparse or auto storage next to routed morphology is not
/// honoured (sparse layers do not support it yet): `net` records dense, so
/// the network's snapshots re-import, and the log says why.
pub(super) fn record_dense_for_morphology(net: &mut NetworkConfig, what: &str) {
    if net.weight_storage.is_dense() || !net.use_morphology {
        return;
    }
    nm_log!(
        "[weights] weight_storage={:?} ignored for {what}: routed morphology \
         (use_morphology) needs dense recurrent weights; keeping them dense and \
         recording weight_storage=dense, so its snapshots re-import",
        net.weight_storage
    );
    net.weight_storage = WeightStorage::Dense;
}

impl Runner {
    /// Sparse storage of recurrent layer `l`, if it is sparse.
    #[inline]
    pub fn rec_sparse(&self, l: usize) -> Option<&SparseRows> {
        self.sparse_rec.get(l).and_then(Option::as_ref)
    }

    #[inline]
    pub fn rec_sparse_mut(&mut self, l: usize) -> Option<&mut SparseRows> {
        self.sparse_rec.get_mut(l).and_then(Option::as_mut)
    }

    /// Whether recurrent layer `l` is stored sparse.
    #[inline]
    pub fn rec_is_sparse(&self, l: usize) -> bool {
        self.rec_sparse(l).is_some()
    }

    /// Whether any weight matrix is stored sparse.
    #[inline]
    pub fn any_sparse_weights(&self) -> bool {
        self.sparse_rec.iter().any(Option::is_some)
            || self.sparse_in.is_some()
            || self.sparse_out.is_some()
    }

    /// Sparse storage of `m`, if it is sparse.
    #[inline]
    pub(super) fn sparse_of(&self, m: WeightMatrix) -> Option<&SparseRows> {
        match m {
            WeightMatrix::In => self.sparse_in.as_ref(),
            WeightMatrix::Out => self.sparse_out.as_ref(),
            WeightMatrix::Rec(l) => self.rec_sparse(l),
            WeightMatrix::Fwd(_) | WeightMatrix::Bwd(_) => None,
        }
    }

    /// Shape of `w_in` (hidden cells of the input layer x sensory
    /// channels) in either storage.
    #[inline]
    pub fn in_dim(&self) -> (usize, usize) {
        self.sparse_in
            .as_ref()
            .map_or(self.w_in.dim(), SparseRows::dim)
    }

    /// Shape of `w_out` (outputs x hidden cells of the output layer) in
    /// either storage.
    #[inline]
    pub fn out_dim(&self) -> (usize, usize) {
        self.sparse_out
            .as_ref()
            .map_or(self.w_out.dim(), SparseRows::dim)
    }

    /// `w_in` read by row, in either storage.
    pub fn in_rows(&self) -> RowsRef<'_> {
        match &self.sparse_in {
            Some(m) => RowsRef::Sparse(m),
            None => RowsRef::Dense(&self.w_in),
        }
    }

    /// `w_out` read by row, in either storage.
    pub fn out_rows(&self) -> RowsRef<'_> {
        match &self.sparse_out {
            Some(m) => RowsRef::Sparse(m),
            None => RowsRef::Dense(&self.w_out),
        }
    }

    /// `w_in[(j, i)]` in either storage (0 outside the matrix, as
    /// `get(..).unwrap_or(0.0)` on the dense form).
    #[inline]
    pub fn in_weight(&self, j: usize, i: usize) -> f64 {
        match &self.sparse_in {
            Some(m) => m.get(j, i).unwrap_or(0.0),
            None => self.w_in.get((j, i)).copied().unwrap_or(0.0),
        }
    }

    /// `w_out[(k, j)]` in either storage (0 outside the matrix).
    #[inline]
    pub fn out_weight(&self, k: usize, j: usize) -> f64 {
        match &self.sparse_out {
            Some(m) => m.get(k, j).unwrap_or(0.0),
            None => self.w_out.get((k, j)).copied().unwrap_or(0.0),
        }
    }

    /// Write `w_in[(j, i)]` in either storage (inside the matrix only; a
    /// zero removes a sparse synapse).
    pub(super) fn set_in_weight(&mut self, j: usize, i: usize, w: f64) {
        match &mut self.sparse_in {
            Some(m) => {
                if j < m.nrows() && i < m.ncols() {
                    m.set(j, i, w);
                }
            }
            None => {
                if let Some(cell) = self.w_in.get_mut((j, i)) {
                    *cell = w;
                }
            }
        }
    }

    /// Write `w_out[(k, j)]` in either storage (inside the matrix only).
    pub(super) fn set_out_weight(&mut self, k: usize, j: usize, w: f64) {
        match &mut self.sparse_out {
            Some(m) => {
                if k < m.nrows() && j < m.ncols() {
                    m.set(k, j, w);
                }
            }
            None => {
                if let Some(cell) = self.w_out.get_mut((k, j)) {
                    *cell = w;
                }
            }
        }
    }

    /// Stored sparse row `jw` of `w_in` (`None` for dense storage).
    #[inline]
    pub(super) fn sparse_in_row(&self, jw: usize) -> Option<&SparseRow> {
        self.sparse_in.as_ref().map(|m| {
            static EMPTY: SparseRow = SparseRow::EMPTY;
            m.rows.get(jw).unwrap_or(&EMPTY)
        })
    }

    /// Stored sparse row `kw` of `w_out` (`None` for dense storage).
    #[inline]
    pub(super) fn sparse_out_row(&self, kw: usize) -> Option<&SparseRow> {
        self.sparse_out.as_ref().map(|m| {
            static EMPTY: SparseRow = SparseRow::EMPTY;
            m.rows.get(kw).unwrap_or(&EMPTY)
        })
    }

    /// Graded drive of `events` (`(sensory channel, spike-equivalent
    /// release)`) through `w_in` into `out` (the sensory ingress layer's
    /// cells; on a partition-stored shard `row0` is the first stored row),
    /// in either storage: the column walk of `add_graded_drive_rows_ei`, or the
    /// same sums from the stored synapses. Whether any synapse carried drive.
    pub fn add_graded_drive_in(
        &self,
        row0: Option<usize>,
        events: &[(usize, f64)],
        out: &mut Array1<f64>,
    ) -> bool {
        match &self.sparse_in {
            Some(m) => {
                add_graded_drive_sparse_par(m, row0, events, out, None, self.par_cells(m.nrows()))
            }
            None => Self::add_graded_drive_rows_ei(&self.w_in, row0, events, out, None),
        }
    }

    /// Store `w_in` and `w_out` sparse (no-ops when they already are).
    pub fn io_to_sparse(&mut self) {
        if self.sparse_in.is_some() && self.sparse_out.is_some() {
            return;
        }
        self.flush_connection_presence();
        if self.sparse_in.is_none() {
            let m = SparseRows::from_dense(&self.w_in);
            self.w_in = sparse_placeholder(m.nrows());
            self.sparse_in = Some(m);
        }
        if self.sparse_out.is_none() {
            let m = SparseRows::from_dense(&self.w_out);
            self.w_out = sparse_placeholder(m.nrows());
            self.sparse_out = Some(m);
        }
        self.after_storage_change();
    }

    /// Shape of recurrent layer `l` in either storage.
    pub fn rec_dim(&self, l: usize) -> (usize, usize) {
        match self.rec_sparse(l) {
            Some(m) => m.dim(),
            None => self.w_hh_rec.get(l).map_or((0, 0), |m| m.dim()),
        }
    }

    /// Recurrent layer `l` read by row, in either storage.
    pub fn rec_rows(&self, l: usize) -> Option<RowsRef<'_>> {
        match self.rec_sparse(l) {
            Some(m) => Some(RowsRef::Sparse(m)),
            None => self.w_hh_rec.get(l).map(RowsRef::Dense),
        }
    }

    /// Stored row `post` of recurrent layer `l` (`(pre, w)` ascending).
    pub fn rec_row(&self, l: usize, post: usize) -> RowView<'_> {
        static EMPTY: SparseRow = SparseRow::EMPTY;
        self.rec_rows(l)
            .map_or(RowView::Sparse(&EMPTY), |rows| rows.row(post))
    }

    /// Stored row `post` of recurrent layer `l`, writable in place (only
    /// existing synapses are visited).
    pub fn rec_row_mut(&mut self, l: usize, post: usize) -> Option<RowViewMut<'_>> {
        if self.rec_is_sparse(l) {
            return self
                .rec_sparse_mut(l)
                .and_then(|m| m.rows.get_mut(post))
                .map(RowViewMut::Sparse);
        }
        let m = self.w_hh_rec.get_mut(l)?;
        (post < m.nrows()).then(|| RowViewMut::Dense(m.row_mut(post)))
    }

    /// `f(post, row)` for every stored row of recurrent layer `l`.
    pub fn for_each_rec_row<F>(&self, l: usize, parallel: bool, f: F)
    where
        F: Fn(usize, RowView<'_>) + Sync + Send,
    {
        if let Some(rows) = self.rec_rows(l) {
            rows.for_each_row(parallel, |j, row| f(j, row));
        }
    }

    /// Recurrent weight at stored row `post`, column `pre` (`None` outside
    /// the matrix), as `w_hh_rec[l].get((post, pre))` on the dense form.
    #[inline]
    pub fn rec_weight(&self, l: usize, post: usize, pre: usize) -> Option<f64> {
        match self.rec_sparse(l) {
            Some(m) => m.get(post, pre),
            None => self.w_hh_rec.get(l)?.get((post, pre)).copied(),
        }
    }

    /// Stored sparse row `jw` of layer `l` for the step's accumulation
    /// (`None` for a dense layer).
    #[inline]
    pub(super) fn sparse_rec_row(&self, l: usize, jw: usize) -> Option<&SparseRow> {
        self.rec_sparse(l).map(|m| {
            static EMPTY: SparseRow = SparseRow::EMPTY;
            m.rows.get(jw).unwrap_or(&EMPTY)
        })
    }

    /// Store recurrent layer `l` sparse (a no-op when it already is). The
    /// presence ledger restarts from the current weights.
    pub fn rec_to_sparse(&mut self, l: usize) {
        if l >= self.w_hh_rec.len() || self.rec_is_sparse(l) {
            return;
        }
        // Credit the pending presence in the old form first.
        self.flush_connection_presence();
        let rows = SparseRows::from_dense(&self.w_hh_rec[l]);
        self.w_hh_rec[l] = sparse_placeholder(rows.nrows());
        if self.sparse_rec.len() <= l {
            self.sparse_rec.resize(l + 1, None);
        }
        self.sparse_rec[l] = Some(rows);
        self.after_storage_change();
    }

    /// Store recurrent layer `l` dense again.
    pub fn rec_to_dense(&mut self, l: usize) {
        if !self.rec_is_sparse(l) {
            return;
        }
        self.flush_connection_presence();
        let Some(rows) = self.sparse_rec.get_mut(l).and_then(Option::take) else {
            return;
        };
        self.w_hh_rec[l] = rows.to_dense();
        self.after_storage_change();
    }

    /// The presence tracks of a converted layer were taken in its other
    /// form: restart the ledger from the (flushed) counters.
    fn after_storage_change(&mut self) {
        self.reset_presence_ledger();
        #[cfg(feature = "opencl")]
        self.mark_cl_weight_matrices_dirty();
    }

    /// Apply `net.weight_storage` to a network built in memory (not
    /// imported): `Sparse` stores every recurrent layer sparse, `Auto` those
    /// whose dense form exceeds `weight_storage_dense_max_bytes`. A network
    /// with routed morphology stays dense (sparse layers do not support it
    /// yet) and says so.
    pub(super) fn apply_built_weight_storage(&mut self) {
        let storage = self.net.weight_storage;
        if storage.is_dense() {
            return;
        }
        if self.net.use_morphology {
            record_dense_for_morphology(&mut self.net, "this network");
            return;
        }
        let max = u128::from(self.net.weight_storage_dense_max_bytes);
        let wants = |(r, c): (usize, usize)| {
            matches!(storage, WeightStorage::Sparse) || SparseRows::dense_bytes(r, c) > max
        };
        for l in 0..self.w_hh_rec.len() {
            if wants(self.w_hh_rec[l].dim()) {
                self.rec_to_sparse(l);
            }
        }
        if wants(self.w_in.dim()) || wants(self.w_out.dim()) {
            self.io_to_sparse();
        }
    }

    /// Check this runner's sparse layers against the features `net` turns
    /// on (a configuration applied at run time).
    pub(super) fn check_sparse_config(&self, net: &NetworkConfig) -> anyhow::Result<()> {
        check_sparse_net(net, self.any_sparse_weights())
    }

    /// Bytes held by the sparse matrices.
    pub(super) fn sparse_weight_bytes(&self) -> usize {
        self.sparse_rec
            .iter()
            .flatten()
            .chain(self.sparse_in.iter())
            .chain(self.sparse_out.iter())
            .map(SparseRows::heap_bytes)
            .sum()
    }

    /// Sparse matrices as `(layer, rows)` (for presence and snapshots).
    pub(super) fn sparse_rec_layers(&self) -> Vec<usize> {
        (0..self.sparse_rec.len())
            .filter(|&l| self.rec_is_sparse(l))
            .collect()
    }

    /// Snapshot of sparse layer `l`'s presence counters, pending steps
    /// included, as CSR.
    pub(super) fn sparse_presence_snapshot(&self, l: usize) -> Option<Matrix2U32> {
        self.sparse_presence_snapshot_of(WeightMatrix::Rec(l))
    }

    /// [`Self::sparse_presence_snapshot`] of any sparse matrix.
    pub(super) fn sparse_presence_snapshot_of(&self, m: WeightMatrix) -> Option<Matrix2U32> {
        let weights = self.sparse_of(m)?;
        let counters = match m {
            WeightMatrix::In => Some(&self.conn_presence_in),
            WeightMatrix::Out => Some(&self.conn_presence_out),
            WeightMatrix::Rec(l) => self.conn_presence_rec.get(l),
            WeightMatrix::Fwd(_) | WeightMatrix::Bwd(_) => None,
        }?;
        let ledger = &self.slow_maintenance.presence;
        let csr: Csr<u32> = match ledger.track(m) {
            Some(track) => track.effective_sparse_csr(weights, counters, ledger.clock),
            None => counters.to_csr(),
        };
        Some(Matrix2U32 {
            rows: counters.nrows(),
            cols: counters.ncols(),
            data: Vec::new(),
            csr: Some(csr),
        })
    }

    /// Credit the presence of sparse matrix `m` (`rows`: those rows only).
    pub(super) fn flush_sparse_presence(
        ledger: &mut PresenceLedger,
        m: WeightMatrix,
        weights: &SparseRows,
        counters: &mut PresenceCounts,
        rows: Option<&[usize]>,
        credit: bool,
        parallel: bool,
    ) {
        let clock = ledger.clock;
        let initialised = ledger.initialised;
        let track = ledger.slot(m).get_or_insert_with(|| {
            if initialised {
                PresenceTrack::default()
            } else {
                PresenceTrack::from_sparse(weights, 0)
            }
        });
        if credit {
            track.flush_sparse(weights, counters, clock, rows, parallel);
        }
    }

    /// Upper bound on the synapses a morphology build routes: every dense
    /// matrix entry plus every stored sparse synapse.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    pub(super) fn morpho_synapse_upper_bound(&self) -> usize {
        let dense = self.w_in.len()
            + self.w_out.len()
            + self.w_hh_fwd.iter().map(|m| m.len()).sum::<usize>()
            + self.w_hh_bwd.iter().map(|m| m.len()).sum::<usize>()
            + self.w_hh_rec.iter().map(|m| m.len()).sum::<usize>();
        let sparse: usize = self
            .sparse_rec
            .iter()
            .flatten()
            .chain(self.sparse_in.iter())
            .chain(self.sparse_out.iter())
            .map(SparseRows::nnz)
            .sum();
        dense + sparse
    }

    /// Synapses (`|w| > 1e-8`) of recurrent layer `l`.
    pub(super) fn rec_nonzero_count(&self, l: usize) -> usize {
        match self.rec_sparse(l) {
            Some(m) => m.count_above(1e-8),
            None => self
                .w_hh_rec
                .get(l)
                .map_or(0, |m| Self::count_nonzero_matrix(m)),
        }
    }
}

impl Runner {
    /// Recurrent spike drive of stored row `jw` of layer `l`, added to
    /// `acc`, when the layer is sparse (`None` for a dense layer): the
    /// step's dense recurrent loop for the same row, in the same order.
    /// Generic over the accumulator (see [`sparse_spike_drive`]).
    #[inline]
    pub(super) fn sparse_rec_drive<A: DriveAccumulator>(
        &self,
        l: usize,
        jw: usize,
        acc: A,
        use_stp: bool,
        stp_release_h: &[Vec<f64>],
    ) -> Option<A> {
        let row = self.sparse_rec_row(l, jw)?;
        let stp = use_stp.then(|| stp_release_h.get(l).map_or(&[][..], Vec::as_slice));
        Some(sparse_spike_drive(row, acc, self.last_spk_h.get(l), stp))
    }

    /// Whether a per-cell pass over `cells` cells runs on Rayon: the step's
    /// light-neuron rule (`can_parallel_light`, the `NM_SIM_PAR_LIGHT_*`
    /// thresholds and the worker budget), for passes outside the step body.
    /// Every pass it gates computes each cell independently, so the result
    /// does not depend on the decision.
    pub(super) fn par_cells(&self, cells: usize) -> bool {
        let parallel = cfg!(feature = "parallel");
        let s = self.sim_parallel_status_for_step(parallel);
        parallel && s.enabled && s.worker_budget > 1 && cells >= s.light_neuron_threshold
    }

    /// `kernel` over the cells of `0..n` in fixed blocks of
    /// [`SPARSE_ROW_BLOCK`], on Rayon when [`Self::par_cells`] allows it,
    /// with the blocks' outputs concatenated in cell order. For per-cell
    /// passes whose cells are independent (no sum across cells), so the
    /// result is the serial pass's whatever the split.
    pub(super) fn per_cell_blocks<T: Send>(
        &self,
        n: usize,
        kernel: impl Fn(std::ops::Range<usize>) -> Vec<T> + Sync,
    ) -> Vec<T> {
        #[cfg(feature = "parallel")]
        if self.par_cells(n) {
            use rayon::prelude::*;
            let blocks: Vec<Vec<T>> = (0..n.div_ceil(SPARSE_ROW_BLOCK))
                .into_par_iter()
                .map(|b| kernel(b * SPARSE_ROW_BLOCK..((b + 1) * SPARSE_ROW_BLOCK).min(n)))
                .collect();
            return blocks.into_iter().flatten().collect();
        }
        kernel(0..n)
    }
}

/// The AMPA/NMDA/GABA filter (`apply_synaptic_filter` in
/// `aarnn::dynamics`) over fixed blocks of [`SPARSE_ROW_BLOCK`] cells on
/// Rayon: each block runs the serial kernel on its own cells (copied in and
/// out), so every cell computes exactly what the serial pass computes.
#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)]
pub(super) fn synaptic_filter_blocks(
    raw: &Array1<f64>,
    ampa: &mut Array1<f64>,
    nmda: &mut Array1<f64>,
    gaba: &mut Array1<f64>,
    vmem: Option<&Array1<f64>>,
    nmda_gate: NmdaGate,
    params: &(dyn Fn(usize) -> SynapticDriveParams + Sync),
) -> Array1<f64> {
    use rayon::prelude::*;
    const B: usize = SPARSE_ROW_BLOCK;
    let n = raw.len();
    let (ampa_in, nmda_in, gaba_in) = (&*ampa, &*nmda, &*gaba);
    let blocks: Vec<_> = (0..n.div_ceil(B))
        .into_par_iter()
        .map(|b| {
            let r = b * B..((b + 1) * B).min(n);
            let mut a = ampa_in.slice(s![r.clone()]).to_owned();
            let mut m = nmda_in.slice(s![r.clone()]).to_owned();
            let mut g = gaba_in.slice(s![r.clone()]).to_owned();
            // A shorter voltage vector reads "no voltage" past its end, as
            // in the serial kernel.
            let v = vmem.map(|v| {
                v.slice(s![r.start.min(v.len())..r.end.min(v.len())])
                    .to_owned()
            });
            let out = crate::aarnn::dynamics::apply_synaptic_filter(
                &raw.slice(s![r.clone()]).to_owned(),
                &mut a,
                &mut m,
                &mut g,
                v.as_ref(),
                nmda_gate,
                |i| params(r.start + i),
            );
            (out, a, m, g)
        })
        .collect();
    let mut out = Array1::<f64>::zeros(n);
    for (b, (o, a, m, g)) in blocks.into_iter().enumerate() {
        let r = b * B..((b + 1) * B).min(n);
        out.slice_mut(s![r.clone()]).assign(&o);
        ampa.slice_mut(s![r.clone()]).assign(&a);
        nmda.slice_mut(s![r.clone()]).assign(&m);
        gaba.slice_mut(s![r]).assign(&g);
    }
    out
}

/// The short-term-plasticity update (`stp_update_slice`), over fixed blocks
/// of [`SPARSE_ROW_BLOCK`] cells on Rayon when `parallel`; every cell is
/// updated exactly as the serial pass updates it (the cells are
/// independent).
pub(super) fn stp_update_cells(
    parallel: bool,
    pre_spikes: &[i8],
    utilization: &mut [f64],
    available_resources: &mut [f64],
    release: &mut [f64],
    params: impl Fn(usize) -> ShortTermPlasticityParams + Sync,
) {
    #[cfg(not(feature = "parallel"))]
    let _ = parallel;
    #[cfg(feature = "parallel")]
    if parallel && pre_spikes.len() > SPARSE_ROW_BLOCK {
        use rayon::prelude::*;
        const B: usize = SPARSE_ROW_BLOCK;
        let n = pre_spikes
            .len()
            .min(utilization.len())
            .min(available_resources.len())
            .min(release.len());
        pre_spikes[..n]
            .par_chunks(B)
            .zip(utilization[..n].par_chunks_mut(B))
            .zip(available_resources[..n].par_chunks_mut(B))
            .zip(release[..n].par_chunks_mut(B))
            .enumerate()
            .for_each(|(b, (((spk, u), x), rel))| {
                crate::aarnn::plasticity::stp_update_slice(spk, u, x, rel, |i| params(b * B + i));
            });
        return;
    }
    crate::aarnn::plasticity::stp_update_slice(
        pre_spikes,
        utilization,
        available_resources,
        release,
        params,
    );
}

/// Graded drive `w (post x pre) * events` of a sparse matrix added to
/// `out` (`row0`: first stored row on a partition-stored shard); true if
/// anything was added. Each row adds its synapses' contributions in
/// ascending presynaptic order, which is the event order of the dense
/// column walk, so the result is bit-identical to it. With `inh`, the
/// contributions of negative-weight synapses go there instead of `out`
/// (separate excitatory/inhibitory integration). Runs on Rayon for a
/// matrix of 65,536 or more synapses; the step decides with its own rule
/// through [`add_graded_drive_sparse_par`].
pub(super) fn add_graded_drive_sparse(
    w: &SparseRows,
    row0: Option<usize>,
    events: &[(usize, f64)],
    out: &mut Array1<f64>,
    inh: Option<&mut Array1<f64>>,
) -> bool {
    add_graded_drive_sparse_par(w, row0, events, out, inh, w.nnz() >= 65_536)
}

/// Rows (cells) per Rayon task of a parallel per-row or per-cell pass. Each
/// row's sum is formed by one task in ascending presynaptic order and each
/// cell is computed by one task, so the partition changes nothing but the
/// work split (no sum is reassociated across threads). Tests use small
/// blocks so that small networks run several.
pub(super) const SPARSE_ROW_BLOCK: usize = if cfg!(test) { 8 } else { 1024 };

/// [`add_graded_drive_sparse`] with the parallel decision given:
/// `parallel` splits the rows into fixed blocks of [`SPARSE_ROW_BLOCK`].
pub(super) fn add_graded_drive_sparse_par(
    w: &SparseRows,
    row0: Option<usize>,
    events: &[(usize, f64)],
    out: &mut Array1<f64>,
    inh: Option<&mut Array1<f64>>,
    parallel: bool,
) -> bool {
    let row0 = match row0 {
        None if w.nrows() != out.len() => return false,
        None => 0,
        Some(r0) if r0 + w.nrows() > out.len() => return false,
        Some(r0) => r0,
    };
    if inh.as_ref().is_some_and(|a| a.len() != out.len()) {
        return false;
    }
    // Releasing graded cells have e > 0, so 0 marks "no event".
    let mut e_of = vec![0.0f64; w.ncols()];
    let mut any_event = false;
    for &(i, e) in events {
        if let Some(slot) = e_of.get_mut(i) {
            *slot = e;
            any_event = true;
        }
    }
    if !any_event || w.nrows() == 0 {
        return false;
    }
    let rows = row0..row0 + w.nrows();
    let row_add = |o: &mut f64, mut oi: Option<&mut f64>, row: &SparseRow| -> bool {
        let mut any = false;
        for (c, wv) in row.stored() {
            let e = e_of[c];
            if e != 0.0 && wv != 0.0 {
                match oi.as_deref_mut() {
                    Some(dst) if wv < 0.0 => *dst += wv * e,
                    _ => *o += wv * e,
                }
                any = true;
            }
        }
        any
    };
    let mut dst = out.slice_mut(s![rows.clone()]);
    let dst = dst.as_slice_mut().expect("drive vector is contiguous");
    let mut inh_view = inh.map(|a| a.slice_mut(s![rows]));
    let inh_dst: Option<&mut [f64]> = inh_view
        .as_mut()
        .map(|v| v.as_slice_mut().expect("drive vector is contiguous"));
    #[cfg(feature = "parallel")]
    if parallel {
        use rayon::prelude::*;
        const B: usize = SPARSE_ROW_BLOCK;
        return match inh_dst {
            None => dst
                .par_chunks_mut(B)
                .zip(w.rows.par_chunks(B))
                .map(|(o, rows)| {
                    o.iter_mut()
                        .zip(rows)
                        .fold(false, |any, (o, row)| row_add(o, None, row) | any)
                })
                .reduce(|| false, |a, b| a | b),
            Some(inh_dst) => dst
                .par_chunks_mut(B)
                .zip(inh_dst.par_chunks_mut(B))
                .zip(w.rows.par_chunks(B))
                .map(|((o, oi), rows)| {
                    o.iter_mut()
                        .zip(oi.iter_mut())
                        .zip(rows)
                        .fold(false, |any, ((o, oi), row)| row_add(o, Some(oi), row) | any)
                })
                .reduce(|| false, |a, b| a | b),
        };
    }
    #[cfg(not(feature = "parallel"))]
    let _ = parallel;
    match inh_dst {
        None => dst
            .iter_mut()
            .zip(&w.rows)
            .fold(false, |any, (o, row)| row_add(o, None, row) | any),
        Some(inh_dst) => dst
            .iter_mut()
            .zip(inh_dst.iter_mut())
            .zip(&w.rows)
            .fold(false, |any, ((o, oi), row)| row_add(o, Some(oi), row) | any),
    }
}

impl Runner {
    /// Grow sparse recurrent layer `l` by one cell appended as the last row
    /// and column, wired from `parent` as the dense growth code wires it,
    /// with the same random draws in the same order: for every older cell
    /// `i`, the newborn's synapse from `i` (`w[parent][i] * scale_in`), then
    /// `i`'s synapse from the newborn (`w[i][parent] * scale_out`), each
    /// kept unless `draw` and a draw is at or above `keep_p`; last the
    /// newborn's self-synapse (`w[parent][parent] * scale_out`).
    /// O(H log d): the newborn column is appended to each row (it exceeds
    /// every stored column), and the parent column is a binary search.
    pub(super) fn grow_sparse_rec(
        &mut self,
        l: usize,
        parent: usize,
        scale_in: f64,
        scale_out: f64,
        draw: bool,
        keep_p: f32,
    ) {
        let Some(m) = self.sparse_rec.get_mut(l).and_then(Option::as_mut) else {
            return;
        };
        let old = m.nrows();
        let j_new = old;
        let parent_row = m.rows.get(parent).cloned().unwrap_or_default();
        let parent_self = parent_row.get(parent);
        let mut newborn = SparseRow::default();
        for i in 0..old {
            let v1 = parent_row.get(i) * scale_in;
            let v2 = m.rows[i].get(parent) * scale_out;
            let v1 = if draw && fastrand::f32() >= keep_p {
                0.0
            } else {
                v1
            };
            let v2 = if draw && fastrand::f32() >= keep_p {
                0.0
            } else {
                v2
            };
            newborn.push(i, v1);
            m.rows[i].push(j_new, v2);
        }
        let v3 = parent_self * scale_out;
        let v3 = if draw && fastrand::f32() >= keep_p {
            0.0
        } else {
            v3
        };
        newborn.push(j_new, v3);
        m.rows.push(newborn);
        m.resize(old + 1, old + 1);
        self.w_hh_rec[l] = sparse_placeholder(old + 1);
    }

    /// Remove cell `j` of sparse recurrent layer `l`: its row, and its
    /// column from every row (one binary search per row).
    pub(super) fn remove_sparse_rec_cell(&mut self, l: usize, j: usize) {
        if let Some(m) = self.sparse_rec.get_mut(l).and_then(Option::as_mut) {
            m.remove_row(j);
            m.remove_col(j);
            let n = m.nrows();
            self.w_hh_rec[l] = sparse_placeholder(n);
        }
    }
}

/// One shard's incoming rows of a weight matrix, in the matrix's storage
/// (partitioned neuron-shard storage, see `install_shard_rows_with`).
pub use crate::aarnn::sparse::OwnedRows as RecShardRows;

/// Rows `range` of a matrix in its storage (clamped to the stored rows).
/// A sparse matrix copies only those rows' synapses.
fn shard_rows_of(
    dense: &Array2<f64>,
    sparse: Option<&SparseRows>,
    range: &std::ops::Range<usize>,
) -> RecShardRows {
    if let Some(m) = sparse {
        let rows = range.start.min(m.nrows())..range.end.min(m.nrows());
        return RecShardRows::Sparse(m.slice_rows(rows));
    }
    let rows = range.start.min(dense.nrows())..range.end.min(dense.nrows());
    RecShardRows::Dense(dense.slice(s![rows, ..]).to_owned())
}

impl Runner {
    /// Rows `range` of recurrent layer `l` in its storage (clamped to the
    /// stored rows). A sparse layer copies only those rows' synapses.
    pub fn rec_shard_rows(&self, l: usize, range: &std::ops::Range<usize>) -> RecShardRows {
        shard_rows_of(&self.w_hh_rec[l], self.rec_sparse(l), range)
    }

    /// Rows `range` of `w_in` in its storage (see [`Self::rec_shard_rows`]).
    pub fn in_shard_rows(&self, range: &std::ops::Range<usize>) -> RecShardRows {
        shard_rows_of(&self.w_in, self.sparse_in.as_ref(), range)
    }

    /// Rows `range` of `w_out` in its storage (see [`Self::rec_shard_rows`]).
    pub fn out_shard_rows(&self, range: &std::ops::Range<usize>) -> RecShardRows {
        shard_rows_of(&self.w_out, self.sparse_out.as_ref(), range)
    }

    /// Install `w_in`'s and `w_out`'s shard rows in their storage.
    pub(super) fn install_io_shard_rows(&mut self, w_in: RecShardRows, w_out: RecShardRows) {
        (self.w_in, self.sparse_in) = match w_in {
            RecShardRows::Dense(m) => (m, None),
            RecShardRows::Sparse(m) => (sparse_placeholder(m.nrows()), Some(m)),
        };
        (self.w_out, self.sparse_out) = match w_out {
            RecShardRows::Dense(m) => (m, None),
            RecShardRows::Sparse(m) => (sparse_placeholder(m.nrows()), Some(m)),
        };
    }

    /// Install recurrent layer `l`'s shard rows in their storage.
    pub(super) fn install_rec_shard_rows(&mut self, l: usize, rows: RecShardRows) {
        if self.sparse_rec.len() < self.w_hh_rec.len() {
            self.sparse_rec.resize(self.w_hh_rec.len(), None);
        }
        match rows {
            RecShardRows::Dense(m) => {
                self.w_hh_rec[l] = m;
                self.sparse_rec[l] = None;
            }
            RecShardRows::Sparse(m) => {
                self.w_hh_rec[l] = sparse_placeholder(m.nrows());
                self.sparse_rec[l] = Some(m);
            }
        }
    }
}

/// Presynaptic indices a step loop visits for one row: every index of a
/// dense row (the dense loop, unchanged), or the stored synapses of a
/// sparse row in ascending order (the dense loop minus its exact `+0.0`
/// terms).
pub(super) enum PreIter<'a> {
    Range(std::ops::Range<usize>),
    Cols(std::slice::Iter<'a, u32>),
}

impl Iterator for PreIter<'_> {
    type Item = usize;
    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Range(r) => r.next(),
            Self::Cols(c) => c.next().map(|&c| c as usize),
        }
    }
}

impl Runner {
    /// Sensory channels the step visits for stored `w_in` row `jw`
    /// (`0..n` for dense storage).
    #[inline]
    pub(super) fn sensory_pre(&self, jw: usize, n: usize) -> PreIter<'_> {
        match self.sparse_in_row(jw) {
            Some(row) => PreIter::Cols(
                row.cols()[..row.cols().partition_point(|&c| (c as usize) < n)].iter(),
            ),
            None => PreIter::Range(0..n),
        }
    }

    /// Hidden cells the step visits for stored `w_out` row `kw` (`0..n`
    /// for dense storage).
    #[inline]
    pub(super) fn output_pre(&self, kw: usize, n: usize) -> PreIter<'_> {
        match self.sparse_out_row(kw) {
            Some(row) => PreIter::Cols(
                row.cols()[..row.cols().partition_point(|&c| (c as usize) < n)].iter(),
            ),
            None => PreIter::Range(0..n),
        }
    }
}

/// Dense copy of columns `0..n` of `row` (zeros where no synapse is
/// stored), for the growth code that walks a row by column.
fn dense_row(row: Option<&SparseRow>, n: usize) -> Vec<f64> {
    let mut out = vec![0.0; n];
    if let Some(row) = row {
        for (c, w) in row.stored() {
            if let Some(cell) = out.get_mut(c) {
                *cell = w;
            }
        }
    }
    out
}

/// Keep the synapses of `m` inside `keep` (rows x columns), then give it
/// shape `dim`: the copy a growth step makes into its zeroed new matrix.
fn keep_then_resize(m: &mut SparseRows, keep: (usize, usize), dim: (usize, usize)) {
    m.resize(keep.0.min(m.nrows()), keep.1.min(m.ncols()));
    m.resize(dim.0, dim.1);
}

/// Sparse `w_in` and `w_out` growth: each function is the dense block it
/// names, with the same random draws in the same order, without the dense
/// copy of the whole matrix. A newborn's row (`w_in`) or column (`w_out`)
/// is built densely (`S` or `O` values) and stored sparse.
#[cfg(feature = "growth3d")]
impl Runner {
    /// `spawn_neuron_l0`'s `w_in` block (sensory input targets layer 0):
    /// newborn `j_new = old_h` of `old_h + 1` cells, parent `parent_j`.
    pub(super) fn spawn_sparse_in_l0(&mut self, parent_j: usize, old_h: usize, s: usize) {
        let j_new = old_h;
        let aarnn_active = matches!(self.neuron_model, NeuronModel::Aarnn)
            || matches!(self.learning, Learning::Aarnn);
        let room = self.sensory_recipient_room();
        let in_scale = self.growth_input_scale();
        let (w_min, w_max) = (self.stdp.w_min, self.stdp.w_max);
        let Some(m) = self.sparse_in.as_ref() else {
            return;
        };
        let parent = dense_row(m.rows.get(parent_j), s.min(m.ncols()));
        let parent = {
            let mut p = parent;
            p.resize(s, 0.0);
            p
        };
        let mut parent_out = parent.clone();
        let mut newborn = vec![0.0; s];
        if aarnn_active {
            if self.net.growth_inherit_sensory_inputs {
                for i in 0..s {
                    let w_par = parent[i];
                    if w_par != 0.0 {
                        let jitter = 0.5 + fastrand::f64();
                        newborn[i] = w_par * in_scale * jitter;
                    }
                }
            }
            // A sensory channel is free when no older cell receives it.
            let mut connected = vec![false; s];
            for row in m.rows.iter().take(old_h) {
                for (c, w) in row.stored() {
                    if w != 0.0
                        && let Some(f) = connected.get_mut(c)
                    {
                        *f = true;
                    }
                }
            }
            let (hx, hy, hz) = match self.topo.layers.first() {
                Some(layer0) if j_new < layer0.len() => {
                    (layer0[j_new].x, layer0[j_new].y, layer0[j_new].z)
                }
                _ => (0.0, 0.0, 0.0),
            };
            let mut best_i_any: Option<usize> = None;
            let mut best_d_any = f32::MAX;
            let mut best_i_free: Option<usize> = None;
            let mut best_d_free = f32::MAX;
            for (i, &conn) in connected.iter().enumerate() {
                let Some(snode) = self.topo.sensory_nodes.get(i) else {
                    nm_log!(
                        "[error] Out of bounds: sensory_nodes[{}], len={}",
                        i,
                        self.topo.sensory_nodes.len()
                    );
                    continue;
                };
                let (dx, dy, dz) = (snode.x - hx, snode.y - hy, snode.z - hz);
                let d = (dx * dx + dy * dy + dz * dz).sqrt();
                if d < best_d_any {
                    best_d_any = d;
                    best_i_any = Some(i);
                }
                if !conn && d < best_d_free {
                    best_d_free = d;
                    best_i_free = Some(i);
                }
            }
            let attach = if self.net.growth_inherit_sensory_inputs || !room {
                None
            } else {
                best_i_free.or(best_i_any)
            };
            if let Some(pick) = attach {
                let w = ((fastrand::f64() * 0.3 + 0.1) * in_scale).clamp(w_min, w_max);
                if let Some(cell) = newborn.get_mut(pick) {
                    *cell = w;
                }
            }
        } else {
            let mut migrated = 0;
            for i in 0..s {
                let w_old = parent[i];
                if room && fastrand::f32() < self.net.migrate_in_prob.clamp(0.0, 1.0) {
                    let alpha = 0.4 + 0.2 * fastrand::f32();
                    let w_new = (alpha as f64) * w_old;
                    parent_out[i] = ((1.0 - alpha as f64) * w_old).clamp(w_min, w_max);
                    newborn[i] = w_new.clamp(w_min, w_max);
                    migrated += 1;
                } else {
                    let val = if room && fastrand::f32() < self.net.p_in as f32 {
                        (fastrand::f64() * 0.2 + 0.05) * self.net.growth_new_synapse_scale
                    } else {
                        0.0
                    };
                    newborn[i] = val.clamp(w_min, w_max);
                }
            }
            if migrated > 0 && std::env::var("NM_TRACE").ok().as_deref() == Some("1") {
                nm_log!(
                    "[trace] {} input synapses migrated from hidden 0:{} to new hidden 0:{}",
                    migrated,
                    parent_j,
                    j_new
                );
            }
        }
        self.store_sparse_in_spawn(parent_j, &parent_out, j_new, &newborn, old_h, s);
    }

    /// `spawn_neuron_in_layer`'s `w_in` block (layer `l` is the sensory
    /// target): newborn `j_new = old_n`.
    pub(super) fn spawn_sparse_in_layer(
        &mut self,
        l: usize,
        parent_j: usize,
        old_n: usize,
        s: usize,
    ) {
        let j_new = old_n;
        let room = self.sensory_recipient_room();
        let (w_min, w_max) = (self.stdp.w_min, self.stdp.w_max);
        let Some(m) = self.sparse_in.as_ref() else {
            return;
        };
        let (rows0, cols0) = m.dim();
        let mut parent = dense_row(m.rows.get(parent_j), s.min(cols0));
        parent.resize(s, 0.0);
        // The copy keeps rows below old_n only.
        let mut parent_out = if parent_j < old_n.min(rows0) {
            parent.clone()
        } else {
            vec![0.0; s]
        };
        let mut newborn = vec![0.0; s];
        let mut migrated_in = 0;
        for i in 0..s {
            if parent_j < rows0 && i < cols0 {
                let w_old = parent[i];
                if room && fastrand::f32() < self.net.migrate_in_prob.clamp(0.0, 1.0) {
                    let a = 0.4 + 0.2 * fastrand::f32();
                    let w_new = (a as f64) * w_old;
                    parent_out[i] = ((1.0 - a as f64) * w_old).clamp(w_min, w_max);
                    newborn[i] = w_new.clamp(w_min, w_max);
                    migrated_in += 1;
                } else {
                    parent_out[i] = w_old;
                    let val = if room && fastrand::f32() < self.net.p_in as f32 {
                        (fastrand::f64() * 0.2 + 0.05) * self.net.growth_new_synapse_scale
                    } else {
                        0.0
                    };
                    newborn[i] = val.clamp(w_min, w_max);
                }
            }
        }
        if migrated_in > 0 && std::env::var("NM_TRACE").ok().as_deref() == Some("1") {
            nm_log!(
                "[trace] {} input synapses migrated from hidden {}:{} to new hidden {}:{}",
                migrated_in,
                l,
                parent_j,
                l,
                j_new
            );
        }
        self.store_sparse_in_spawn(parent_j, &parent_out, j_new, &newborn, old_n, s);
    }

    /// `spawn_neuron_into_next_layer`'s `w_in` block (the target layer is
    /// the sensory target): newborn `j_new = old_n` with random inputs.
    pub(super) fn spawn_sparse_in_next(&mut self, old_n: usize, s: usize) {
        let room = self.sensory_recipient_room();
        let (w_min, w_max) = (self.stdp.w_min, self.stdp.w_max);
        let mut newborn = vec![0.0; s];
        for cell in newborn.iter_mut() {
            let val = if room && fastrand::f32() < self.net.p_in as f32 {
                (fastrand::f64() * 0.2 + 0.05) * self.net.growth_new_synapse_scale
            } else {
                0.0
            };
            *cell = val.clamp(w_min, w_max);
        }
        let Some(m) = self.sparse_in.as_mut() else {
            return;
        };
        keep_then_resize(m, (old_n, s), (old_n + 1, s));
        m.rows[old_n] = SparseRow::from_dense(&newborn);
        self.w_in = sparse_placeholder(old_n + 1);
    }

    /// Store a `w_in` spawn: the rows below `old_n` and columns below `s`
    /// kept, the parent's row and the newborn's row `j_new` written.
    fn store_sparse_in_spawn(
        &mut self,
        parent_j: usize,
        parent: &[f64],
        j_new: usize,
        newborn: &[f64],
        old_n: usize,
        s: usize,
    ) {
        let Some(m) = self.sparse_in.as_mut() else {
            return;
        };
        let rows = old_n + 1;
        keep_then_resize(m, (old_n, s), (rows, s));
        if parent_j < rows && parent_j != j_new {
            m.rows[parent_j] = SparseRow::from_dense(parent);
        }
        if j_new < rows {
            m.rows[j_new] = SparseRow::from_dense(newborn);
        }
        self.w_in = sparse_placeholder(rows);
    }

    /// `spawn_neuron_l0`'s and `spawn_neuron_in_layer`'s `w_out` block (the
    /// spawning layer feeds the outputs): column `j_new = old_n` added,
    /// parent column `parent_j` migrated. `bounded`: the draws are taken
    /// only for outputs and a parent inside the old matrix
    /// (`spawn_neuron_in_layer`).
    pub(super) fn spawn_sparse_out_col(
        &mut self,
        parent_j: usize,
        old_n: usize,
        o: usize,
        bounded: bool,
    ) {
        let j_new = old_n;
        let (w_min, w_max) = (self.stdp.w_min, self.stdp.w_max);
        let migrate_p = self.net.migrate_out_prob.clamp(0.0, 1.0);
        let p_out = self.net.p_out as f32;
        let scale = self.net.growth_new_synapse_scale;
        let Some(m) = self.sparse_out.as_mut() else {
            return;
        };
        let (rows0, cols0) = m.dim();
        let old_parent: Vec<f64> = (0..o).map(|k| m.get(k, parent_j).unwrap_or(0.0)).collect();
        keep_then_resize(m, (o, old_n), (o, old_n + 1));
        let mut migrated_out = 0;
        for (k, &w_old) in old_parent.iter().enumerate() {
            if bounded && !(k < rows0 && parent_j < cols0) {
                continue;
            }
            if fastrand::f32() < migrate_p {
                let beta = 0.4 + 0.2 * fastrand::f32();
                let w_new = (beta as f64) * w_old;
                let w_par = ((1.0 - beta as f64) * w_old).clamp(w_min, w_max);
                m.set(k, parent_j, w_par);
                m.set(k, j_new, w_new.clamp(w_min, w_max));
                migrated_out += 1;
            } else {
                m.set(k, parent_j, w_old);
                let val = if fastrand::f32() < p_out {
                    (fastrand::f64() * 0.2 + 0.05) * scale
                } else {
                    0.0
                };
                m.set(k, j_new, val.clamp(w_min, w_max));
            }
        }
        if migrated_out > 0 && std::env::var("NM_TRACE").ok().as_deref() == Some("1") {
            nm_log!(
                "[trace] {} output synapses migrated from hidden cell {} to new cell {}",
                migrated_out,
                parent_j,
                j_new
            );
        }
        self.w_out = sparse_placeholder(o);
    }

    /// `spawn_neuron_into_next_layer`'s `w_out` block: a column for the
    /// newborn of the output layer (`need_cols` cells) with random inputs.
    pub(super) fn spawn_sparse_out_next(&mut self, need_cols: usize, o: usize) {
        let (w_min, w_max) = (self.stdp.w_min, self.stdp.w_max);
        let p_out = self.net.p_out as f32;
        let scale = self.net.growth_new_synapse_scale;
        let Some(m) = self.sparse_out.as_mut() else {
            return;
        };
        let old_cols = m.ncols();
        if need_cols <= old_cols {
            return;
        }
        keep_then_resize(m, (o, old_cols), (o, need_cols));
        for k in 0..o {
            let val = if fastrand::f32() < p_out {
                (fastrand::f64() * 0.2 + 0.05) * scale
            } else {
                0.0
            };
            m.set(k, need_cols - 1, val.clamp(w_min, w_max));
        }
        self.w_out = sparse_placeholder(o);
    }
}
