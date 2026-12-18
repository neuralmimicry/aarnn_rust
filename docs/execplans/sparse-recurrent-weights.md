# ExecPlan: sparse recurrent weights (complete connectomes on one node)

Status: phases 1-3 implemented for `w_hh_rec`, 18 Dec 2026 (see "Progress and plan changes").
Branch `feat/sparse-recurrent-weights` (off `origin/main` 5680885e).
Owner of the runner storage and its interface: plasticity agent. Owner of the importers:
complete-import agent (`fix/connectome-import-complete`).

## Problem

The owner's rule: a connectome import keeps every neuron and every synapse. The runner
cannot hold a complete fly brain, because every weight matrix is a dense `Array2<f64>`:

| Matrix | Complete BANC v888 (H = 188,508) | Complete male CNS v1.0 (H = 211,577) |
|---|---|---|
| `w_hh_rec[0]` dense (H x H x 8 B) | 284 GB | 358 GB |
| `w_hh_rec[0]` sparse, 13.6 M / 25.6 M edges x 12 B | 0.16 GB | 0.31 GB |
| `w_in` dense (H x S, S about 5,000) | 7.5 GB | 8.5 GB |
| `w_out` dense (O x H, O about 700) | 1.1 GB | 1.2 GB |
| `w_hh_fwd` / `w_hh_bwd` | none (one hidden layer) | none |

`neuron_shard.rs` also clones the full dense matrices on the coordinator (`canonicalize_runner`,
`rows_of`), so no node can start a complete brain, and layer sharding cannot split a
single-layer network. Per-neuron state is O(H) (about 50 arrays, under 0.1 GB) and is not the
problem.

## Decision

Row-sparse storage for the weight matrices, selected per matrix. Rejected: running the brain as
several layers by neuropil, because it changes the network's meaning and keeps dense
cross-layer blocks.

## Design

### Storage

```rust
/// Rows are postsynaptic cells; each row's presynaptic columns are strictly
/// ascending with no explicit zeros. Growth inserts in order; plasticity
/// only changes existing entries.
pub struct SparseRows {
    pub cols: usize,
    pub rows: Vec<SparseRow>,
}
pub struct SparseRow {
    pub idx: Vec<u32>,
    pub w: Vec<f64>,
}
```

- f64 values, so a network small enough for both forms gives bit-identical results.
- Two vectors per row (12 B per edge, plus 48 B per row) rather than `Vec<(u32, f64)>`
  (16 B per edge after padding).
- Insertion is a binary search plus a `Vec::insert`, O(row length). Rows of a fly brain hold
  about 70 entries on average and at most a few thousand, so no slack scheme is needed. If
  profiling says otherwise, reserve 1/8 headroom per row.

### Sidecar, not a type change

Today 48 functions touch `w_hh_rec`, 66 touch `w_in`, 55 touch `w_out` and 52-55 touch fwd/bwd,
in `src/runner.rs` (1.77 MB). Changing the field types would rewrite about 680 sites, break bit
identity everywhere and collide with every agent working on the runner.

The plan is to keep `w_hh_rec: Vec<Array2<f64>>`, and add `sparse_rec: Vec<Option<SparseRows>>`
(later also `sparse_in` and `sparse_out`).

- A sparse layer's dense slot holds an `(H, 0)` placeholder, so `nrows()` stays H and any
  unported dense access fails loudly in tests rather than silently.
- Every function on the inventory below either:
  - (a) gets a sparse branch;
  - (b) is unreachable for sparse layers by construction, with a `debug_assert!` and a comment;
  - or (c) returns early with an `nm_log!` warning and a test for that.
- Dense networks never enter a sparse branch, so their results are bit-identical by
  construction.

### Selection

`NetworkConfig::weight_storage`: `"dense"` | `"sparse"` | `"auto"`. The default is `"dense"`, so
every existing network is unchanged.

Under `"auto"` (which importers set), a matrix is sparse when the snapshot gives it as CSR, or
when its dense size would exceed `weight_storage_dense_max_bytes` (default 2 GiB). Selection
happens at import, per matrix.

### Handoff type

Agreed with the complete-import agent: CSR inside the existing snapshot `Matrix2`.

```json
{"rows":R,"cols":C,"data":[],"csr":{"indptr":[...R+1 u64],"indices":[...u32],"values":[...f64]}}
```

- Invariants: rows are post; indices are strictly ascending within each row and below C;
  `indptr[0] = 0`; `indptr[R] = nnz`; no zeros or non-finite values.
- The loader validates and builds `SparseRows` straight from the CSR; nothing is densified.
- Snapshots of sparse matrices are written back as CSR.
- `Matrix2` gains `#[serde(default, skip_serializing_if = "Option::is_none")] csr: Option<Csr>`,
  so old files and writers are unchanged.

### Row API (also for the vision agent's commit 37393bfb)

```rust
fn rec_row(&self, l: usize, post: usize) -> RowView<'_>;   // iter (pre, w)
fn rec_row_mut(&mut self, l: usize, post: usize) -> RowViewMut<'_>;
fn for_each_rec_row(&self, l, f: impl Fn(post, RowView) + Sync);
```

These work for both storages: a dense row is a `RowView::Dense(ArrayView1)` that skips zeros.
`add_graded_drive_rows` (row walk, 37393bfb) ports onto `for_each_rec_row` without changing its
dense arithmetic order.

## Inventory and phases (w_hh_rec; then w_in and w_out the same way)

**Phase 1: load, step and snapshot a complete brain.**
- Import and snapshot: `nd_from_mat_owned`, `import_snapshot_inner`, `snapshot`,
  `ensure_weight_dimensions` (must not inflate a placeholder), `heap_bytes`,
  `heap_bytes_breakdown`, `resident_weight_bytes`.
- Propagation: the recurrent accumulation in the step (`i_h0/accum`, inside the big step
  function the inventory attributes to `phase_offset`), `graded_drive_hidden`, volume
  transmission and neuromodulator reads of efficacy.
  - Pull form per post row: O(E) per step, about 14 M multiply-adds for BANC, a few ms per step.
  - Push from spiking cells needs a column index (CSC), which can be added later if profiling
    asks for it.
- Presence: `flush_connection_presence`, `effective_presence_counters`, `reset_presence_ledger`,
  `presence_pair_mut`, `connection_counts`, `calculate_longterm_connections`, `is_longterm_rec`.
  `PresenceCounts` already has sparse rows; per edge it is u32.
- Morphology from either storage (a): `rebuild_morphology` builds through
  `Morphology::from_weights_rows` over `RowsRef` rows, and `reconstruct_point_only_import`
  reads `RowsRef::entries`. (Plan change: these were listed as guards.)
- Guards (c) for paths the fly imports switch off: import rewiring
  (`apply_import_topology_sparse_rewiring` keeps a sparse layer whole),
  `repopulate_matrices_from_synapses` (routed morphology only), and every device path at once:
  `device_blocker` returns `"sparse_weights"` for a runner with any sparse matrix, so
  `sync_cl_sparse_rec`, `run_device_plasticity`, `device_shapes_ok` and the GPU event paths are
  never reached. The OpenCL sparse buffers can later be built from `SparseRows` directly.
- Routed morphology (`use_morphology = true`) indexes weights by dense position, so a sparse
  layer with it is refused at import, and a built network asking for sparse storage with it
  stays dense (with a log). Complete imports set `use_morphology = false`.

**Phase 2: growth, removal, plasticity.**
- Growth: `spawn_neuron_in_layer`, `spawn_neuron_l0`, `spawn_neuron_into_next_layer`,
  `ensure_layer_exists` append a row and a column (O(1) for the column: nothing to write), then
  insert the newborn's synapses.
- Removal: `remove_neuron_in_layer` drops a row and removes column j from every row, with a
  binary search per row (O(E)).
- Plasticity: `plasticity_terms`, `matrix_plasticity_proposals`, `apply_cpu_plasticity_matrix`,
  `apply_rate_homeostasis`, `run_slow_maintenance_pass`, the per-edge bounds
  (`edge_bounds.rs`: references align 1:1 with `SparseRow::idx`, so `w0` becomes a third
  per-row vector and the cursor walk disappears), the dopamine-gated sites and STP on existing
  edges.
- Dale (a, moved here from the phase 1 guards): `dale_column_masks`,
  `enforce_dale_constraints_over` and `dale_violation_count` run on the stored synapses and look
  the presynaptic mask up by column.

**Phase 3: shards and the distributed engine.**
- `install_shard_rows`, `compact_to_shard_rows`, `owned_weight_matrices`, `weight_matrix_ids`,
  `traffic` and `neuron_shard.rs` (`rows_of`, `canonicalize_runner`, `skeleton_snapshot_json`)
  slice `SparseRows` by row range. Each shard holds only its rows' edges, and the coordinator
  never builds the whole matrix.

**Phase 4: w_in and w_out** (7.5 and 1.1 GB dense at complete BANC). They fit in 60 GB for
phase 1, so phase 1 densifies them from CSR with a budget check. Phase 4 makes them sparse the
same way (the H x S input is mostly empty).

**Phase 5: compact computed-weight tier** (owner decision, 18 Dec 2026: "add the compact
computed-weight tier to the sparse plan whilst maintaining/improving biomimicry of the synapse
area"). Not started before phases 1, 4, 2 and 3 have landed, in that order: loading complete
brains comes first.

The idea: a chemical synapse is not a stored object. The cleft holds a transient
concentration that follows from the release event and can be computed when it happens. What
has to persist per edge is what the two boutons themselves store, plus the connectivity.

- Stored per edge (the minimum): the presynaptic index (u32; the row is the postsynaptic
  cell), the contact multiplicity `n` (u16: the connectome's synapse count, 1 for a grown
  synapse) and a receptor-class id (u8). About 7 B per edge, against 12 B (u32 + f64) in the
  phase 1 form, plus 8 B per present edge of presence counters and, on the plasticity-bounds
  branch, 8 B of `w0`.
- Stored only for plastic edges: the learned efficacy change `delta`, in a side array aligned
  to the stored edges of the rows that learn (cells inside `aarnn_plastic_cells`, and the
  DA-gated sites). Quantised to u8 or u16 with at least 26 distinguishable levels (Bartol et
  al. 2015, eLife 4:e10778, doi 10.7554/eLife.10778: at least 26 sizes, about 4.7 bits per
  synapse), or f32 if the learning-parity test needs it. The per-edge plasticity bounds are
  then computed from `n * q`, so `w0` is not stored.
- Computed at use: `w = n * q(pre type, class) * (1 + delta) * m(site)`, where `q` is a
  quantal-gain table per (presynaptic cell type, receptor class) and `m` the neuromodulation at
  the site. The class comes from the import's transmitter data and the postsynaptic receptor.
  At least nicotinic ACh, AMPA, NMDA, GluCl (inhibitory glutamate in flies), GABA_A, HisCl
  (histamine, fly photoreceptors) and glycine. The class, not the sign of a weight, selects the
  conductance channel, its kinetics and its reversal potential. That is the input the E/I
  channel branch (`fix/synaptic-ei-channels`) needs: `DriveAccumulator` then takes the class
  with each synapse (one accumulator per channel instead of `SplitDrive`'s sign split). The
  interface is to be agreed with that branch. With the sign given by the class, the Dale pass
  has nothing left to enforce on this tier.
- Presence counters: the u32 count per present edge becomes a saturating u16, or is dropped
  where nothing reads long-term presence (to be measured; it is a model statistic, not
  biology).
- What the row API must provide for this, in place before phase 5 starts, so phase 5 changes
  the encoding underneath without rewriting callers: the per-edge fields of `SparseRow` are
  private and every caller uses accessors. Reads: `cols()` (the stored presynaptic indices,
  which phase 5 keeps), `iter()` and `stored()` ((column, weight) pairs, computed in phase 5),
  `get(col)`. Writes: `with_weights_mut(|cols, weights| ..)` hands a kernel the row's weights
  as a slice (phase 5 decodes them into a scratch slice and encodes the result back into
  `delta`; plasticity changes existing synapses only, so it never creates an entry), and
  growth and removal use `push`/`set`/`remove_col`/`truncate_cols`, which phase 5 implements
  for its own fields.
- Biomimicry this tier makes possible. Each is opt-in, tested on its own, and leaves the
  default unchanged:
  1. Presynaptic release state per bouton or T-bar: release probability and short-term
     plasticity state shared by the polyadic partners of one fly T-bar and allowed to depend on
     the target class (one axon facilitating onto one class and depressing onto another). It is
     stored per (presynaptic cell, target class) or per T-bar cluster: not per cell as today,
     not per edge.
  2. An explicit cleft at the deepest detail level: per release event, the transmitter
     concentration from the quantal content, a cleft geometry class, and clearance by
     diffusion, uptake and enzymes (e.g. AChE). Then receptor binding and gating kinetics, and
     spillover to neighbouring sites within a radius where bouton positions exist. The state is
     O(active events) and is freed after clearance, so the detail costs compute, not memory.
  3. Neuromodulator volume transmission as a spatial concentration field per neuropil or
     compartment, with diffusion and decay, read at the synapse position. It acts presynaptically
     on release and postsynaptically on receptor efficacy, replacing today's single global pool
     per network.
  4. Delays: still computed from the axon tree, kept as compact steps (u16) or recomputed.
     Myelination belongs to axon segments, not to synapses.
- Lossless rule: per-synapse values an import provides as data (SONATA `u_syn`, `d_syn`,
  `f_syn`, `NRRP`, conductance, afferent and efferent section positions, ...) are stored in
  compact types (f32), never recomputed or approximated. Only derivable values are computed.
- Proof: the default stays bit-identical; frozen-network spike parity against the phase 1 f64
  sparse form within a stated tolerance; learning parity with `mb_conditioning_probe` (7bb43d3b:
  the same outcome, odour-specific change, paired against unpaired, within tolerance); a
  quantisation-resolution test; and the measured bytes per edge without morphology against the
  target of about 6-7 B.

## Tests and proof

1. Default unchanged: `plasticity_bound_regression::default_bound_is_bit_identical_to_the_legacy_runtime`
   (growth-heavy 400 steps, hash 0x0bade468dd6954e1), re-pinned on main's hash if main differs,
   plus the existing lib suite.
2. Parity: one small network (the growth-heavy fixture and a few-hundred-cell fly import from
   the import agent in both forms), run dense and sparse, with the same seed and steps. The
   spikes per step and every weight must be bit-identical, with growth on and plasticity on.
   One test per phase as it lands.
3. Invariants: CSR validation (good and bad files), insertion keeps order, removal shifts
   columns, and a snapshot round trip is bit-identical.
4. Memory and speed: complete BANC and male CNS under `systemd-run --user --scope -p
   MemoryMax=48G`. Report peak RSS, load time and step time (`runner_step_bench`).
5. Then the KC/APL diagnosis and the conditioning paradigm (`mb_conditioning_probe`, 7bb43d3b
   on `feat/connectome-plasticity-bounds`) on the complete brains.

## Progress and plan changes

### Phase 1 (load, step, snapshot)

- `crate::aarnn::sparse`: `Csr<T>` (the handoff, validated), `SparseRow`/`SparseRows`, the row
  views `RowView`/`RowViewMut`/`RowsRef`, and `DriveAccumulator` (`f64` = net sum, `SplitDrive`
  = excitation and inhibition kept apart in the same pass, for the E/I-channels branch).
- `src/runner/sparse.rs`: the sidecar (`Runner::sparse_rec`), row API (`rec_row`,
  `rec_row_mut`, `for_each_rec_row`, `rec_rows`, `rec_weight`, `rec_dim`), the loader, the
  step's row walk (`sparse_rec_drive`, generic over the accumulator, one `add_synapse` per
  stored synapse) and the graded drive (`add_graded_drive_sparse`, with an optional
  inhibitory output).
- The seven step accumulation sites (three in layer 0, four in hidden layers) take the sparse
  row walk or the unchanged dense loop.
- Presence needed more than the plan said: `PresenceTrack` gained a sparse form (per-row
  sorted present columns), `PresenceCounts` reads and writes CSR, and `Matrix2U32` gained the
  same `csr` field, so a sparse layer's presence counters round-trip without densifying.
- Matrices without sparse storage given as CSR (in this round `w_in`, `w_out`, `w_gap`,
  fwd/bwd) are densified at load within `NM_WEIGHT_DENSIFY_MAX_BYTES` (default 32 GiB).
- Bit identity: a sparse row walk in ascending columns adds what the dense loop adds minus the
  exact `+0.0` terms. The graded column walk and the per-row walk add in the same order. The
  only difference is the sign of a zero (sparse storage holds no `-0.0`), so parity compares
  weights with `+0.0 == -0.0`.
- The regression hash is re-pinned: `origin/main` 5680885e gives 0x2c2b4b64f137136f for the
  growth-heavy 400 steps (the plasticity branch's 0x0bade468dd6954e1 predates later main
  changes), checked by `runner::sparse_tests::default_storage_regression` on a pristine main
  worktree and on this branch.
- Follow-up: the UI's `compute_edges_from_snapshot` reads `Matrix2::data` only, so it draws no
  edges for a CSR snapshot.

### Phase 2 (growth, removal, plasticity)

- Growth appends a row and a column with the same random draws in the same order as the dense
  code (two per older cell, then the self-synapse), so growth is bit-identical. Removal drops
  the row and the column (one binary search per row). Rate homeostasis, slow maintenance
  (scaling and Dale fused), Dale and CPU plasticity have sparse kernels over the stored synapses
  only (plasticity changes existing synapses; zeros stay absent).
- `apply_morpho_evolution_result` writes new and broken connections into sparse layers.
- `edge_bounds.rs` is not on this branch (it lives on `feat/connectome-plasticity-bounds`), so
  nothing of it was ported here; the stacking note stands.
- Known dense quirk mirrored on purpose: after a neuron removal the presence track's bits are
  not shifted, so they misalign when more than one step is pending; the sparse track keeps the
  same behaviour so the counters stay equal.

### Phase 3 (neuron shards)

- `install_shard_rows_with` takes each recurrent layer's rows in its own storage
  (`RecShardRows`); `install_shard_rows` keeps its dense signature as a wrapper.
  `compact_to_shard_rows`, `canonicalize_runner`, `skeleton_snapshot_json` (an empty CSR keeps a
  sparse layer sparse without its synapses) and `exported_cells` (foreign presynaptic columns
  from one pass over the other shards' rows) are storage-aware. The coordinator keeps only its
  own rows' synapses and never builds the whole matrix.
- Wire protocol `NSH2`: each recurrent matrix in `INIT` carries a storage tag (0 dense, 1
  sparse rows).
- Unchanged limitation: partitioned storage still needs a frozen network
  (`partition_storage_blocker`: growth or plasticity on means every shard is a replica).
  Complete imports have growth on, so today a shard group of a complete fly replicates; each
  replica holds the whole sparse matrix (0.16-0.31 GB).

## Stacking

`feat/connectome-plasticity-bounds` (per-edge bounds, DA-gated sites, mask fix, probes) and
`feat/connectome-plasticity-fly-configs` (the TOML flip) are rebased onto this branch once
phase 2 lands; the per-edge references then live in `SparseRow`.

## Risks

- Unported dense access to a placeholder. Mitigation: the `(H, 0)` placeholder panics in tests,
  plus an `audit_sparse_paths` test that steps a sparse network through every enabled subsystem
  of the fly profile.
- Arithmetic order. Where the dense path sums a row sequentially, a sparse row sum in
  ascending columns is bit-identical (adding +0.0 is exact). Where it uses `ndarray::dot`
  (blocked, SIMD order), parity is exact only if the sparse kernel reproduces that order.
  Otherwise the parity test compares spikes exactly and weights to 1 ulp, and records which
  paths differ. Dense networks are unaffected either way.
- Concurrent work in `runner.rs`. Sidecar branches keep the hunks small and local.
