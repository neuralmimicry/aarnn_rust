# ExecPlan: sparse recurrent weights (complete connectomes on one node)

Status: phases 1-3 implemented for `w_hh_rec` and phase 4 for `w_in`/`w_out`, 18 Dec 2026, then
the parallel per-cell step passes (see "Progress and plan changes"); phase 5 planned.
Branch `feat/sparse-recurrent-weights` (off `origin/main` 5680885e).
The production load (size model and import shell) is on `feat/sparse-production-load`, on top
of it, 19 Dec 2026 (see "Production load" and its results).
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
- `Csr::validate` checks that every `indptr` offset is in order and at most nnz before it
  slices a row; it also checks that `rows + 1` does not overflow. A malformed `indptr` such
  as `[0, 5, 3]` with three entries is refused instead of panicking. The import-review agent
  reported this on 18 Dec, and the fix went in with the parallel step. Every CSR load
  (weights, presence counters, densified matrices) goes through it.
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

### Phase 4 (sparse `w_in` and `w_out`)

Done second, after phase 1 (coordinator's order: 1, 4, 2, 3; the commits keep 1, 2, 3, 4
because phases 2 and 3 were complete when the order changed).

- The same sidecar: `Runner::sparse_in` and `Runner::sparse_out`, with `(H_in, 0)` and
  `(O, 0)` placeholders. `load_matrix` loads any matrix under `weight_storage` (auto: sparse
  when the snapshot gives CSR or the dense form exceeds `weight_storage_dense_max_bytes`), and
  snapshots write sparse `w_in`/`w_out` and their presence counters as CSR.
- Row API for both storages: `in_dim`/`out_dim`, `in_rows`/`out_rows` (`RowsRef`),
  `in_weight`/`out_weight`, `in_shard_rows`/`out_shard_rows`, and `add_graded_drive_in`, the
  storage-agnostic entry for graded sensory afferents (`set_graded_sensory_rates`, b21e6c29 on
  `feat/fly-pair-showcase`, ports by calling it in place of
  `add_graded_drive_rows(&self.w_in, ..)` and using `in_dim().1` for the channel count).
- Step: the sensory and output loops visit `sensory_pre(jw, S)` / `output_pre(kw, H)` (every
  index for a dense row, the stored synapses below the bound for a sparse row) and read
  `in_weight`/`out_weight`; the dense loops run unchanged. The graded output drive and the
  committed output drive read either storage.
- Growth: the three spawn paths have sparse twins (`spawn_sparse_in_l0`,
  `spawn_sparse_in_layer`, `spawn_sparse_in_next`, `spawn_sparse_out_col`,
  `spawn_sparse_out_next`) with the dense draws in the dense order. They build the newborn's
  row (S values) or column (O values) densely and store it sparse, and the free-channel search
  uses one pass over the stored synapses instead of an H x S column scan. Removal drops the
  row (`w_in`) or the column (`w_out`). Seeded sensory and output resizes keep the overlap and
  write the new block (`resize_with_block`). The I/O connectivity floor counts columns in one
  pass.
- Maintenance and learning: Dale (masks, enforcement, violation count), the fused slow pass,
  rate homeostasis and CPU plasticity run their sparse kernels on `w_in`/`w_out`; presence,
  long-term counts and connection counts read the stored synapses.
- Morphology: `rebuild_morphology` passes `in_rows`/`out_rows`, `Morphology::resize_io` takes
  `RowsRef` (`RowsRef::filtered` keeps the new peripheral cells' synapses in the same storage),
  and point-only reconstruction and `mean_synapse_lengths` read `RowsRef::entries`.
- Shards: `install_shard_rows_with` takes `w_in` and `w_out` rows in their storage
  (`RecShardRows`, now `crate::aarnn::sparse::OwnedRows`), INIT tags them like the recurrent
  rows, and `exported_cells` finds output-layer cells with foreign or any output synapses in one
  pass over the sparse `w_out`.
- Guards (c), unchanged in kind: device paths (`device_blocker` covers any sparse matrix),
  import rewiring (a sparse `w_in`/`w_out` is kept whole), `repopulate_matrices_from_synapses`
  and the dendritic/bouton overlay (routed morphology only, refused with sparse storage).
- Follow-ups (display only, no effect on the simulation): `engine.rs` topology/display edges,
  the UI's `compute_edges_from_snapshot`, `viz.rs` and the GA summary read the dense slots, so
  they show no edges of a sparse matrix.
- Per-edge fields private (phase 5 groundwork, coordinator 18 Dec): `SparseRow`'s columns and
  weights are reached only through `cols`, `stored`, `iter`, `get`, `weight_at`,
  `with_weights_mut`, `from_parts`/`from_dense` and the structural methods, and the column
  count of `SparseRows` changes only through `resize` and the structural methods.
- Entry order (for the morphology-slimming branch's contact CSR): entries are row-major with
  columns ascending. `SparseRows::entry_in_row(row, col)` gives a synapse's position in its row
  and `row_offsets()` the CSR `indptr`, so its global entry index is
  `row_offsets()[row] + entry_in_row(row, col)`. Weight updates in place (plasticity,
  scaling, Dale, a weight driven to zero by `with_weights_mut`) keep every position. Appending
  a newborn's row keeps every global index; appending a newborn's column keeps every in-row
  position but moves the global index of later rows by the entries added above them.
  Inserting or removing an entry inside a row (floor synapses, morphology contacts,
  `set(.., 0.0)`, `remove_col`) or removing a cell shifts the later positions of that row and
  the global index of the later rows. A consumer that keys per-entry data on the global index
  re-derives `row_offsets()` after any structural edit.

### Proof: complete BANC and male CNS on one node (18 Dec, this laptop)

Real imports from the complete-import agent (`target/complete/*_complete.snapshot.json`, every
neuron and synapse, `weight_storage: auto`), not synthetic networks.

Setup:

- Release `runner_step_bench` (`growth3d,morpho`), 2 warm-up steps and 50 timed steps.
- Each run under `systemd-run --user --scope -p MemoryMax=20G -p MemorySwapMax=0`. The plan
  said 48G, but only about 25 GB was free with other agents running, and the peak use was
  under 1.3 GB.
- `NM_REALTIME_DISABLE_MORPHO=1` (see below).
- The load average was 14-21 on 16 cores from other agents' builds, so the step times are
  noisy.

| Network | Hidden / sensory / output | Stored synapses (rec / in / out) | Load | Peak RSS | Weights resident | Step mean / p50 / p95 |
|---|---|---|---|---|---|---|
| BANC v888 | 188,508 / 5,198 / 727 | 13,620,865 / 19,493 / 727 | 6.5 s | 0.76 GB | 194 MB | 823 / 816 / 1193 ms |
| male CNS v1 | 211,577 / 5,184 / 764 | 26,028,386 / 21,891 / 764 | 7.3 s | 1.26 GB | 347 MB | 549 / 461 / 974 ms |

For scale, dense storage would need 7.8 GB for BANC's `w_in` alone and 284 GB for its
recurrent matrix.

Findings outside sparse storage, for their owners:

- **Import morphology rebuild (blocker without the knob).** With the `morpho` feature (part
  of `engine_runtime`), import runs `Morphology::from_weights_rows` even when
  `use_morphology` is false.
  - Its `enforce_unique_geometry` pass (default on) checks each synapse segment against the
    segments the `SegmentBoxGrid` broad phase returns.
  - Hypothesis on 18 Dec: long cross-brain segments (more than `SegmentBoxGrid::MAX_CELLS`
    cells) make every query scan all synapses. The 19 Dec measurements disprove it: no
    segment is long, and the cost is the density of the layout. See "Morphology geometry
    hot spot" under the production load results.
  - A BANC run without the knob was still in that pass after 16 min at 628 % CPU.
  - `NM_REALTIME_DISABLE_MORPHO=1`, an existing knob, skips the rebuild; the proof runs
    above use it.
  - A fix belongs in `morphology.rs` and the importer's layout (see the hot spot results).
  - Superseded on 19 Dec: #186 skips the pass for connectome provenance, so the rebuild
    finishes, and complete connectomes run with morphology. The knob is no longer
    recommended for them (see the production load).
- **Point-only reconstruction.** Small fly imports stay under the 50,000-connection budget,
  so `reconstruct_point_only_import` runs. It is serial and scales with connections squared:
  the 660-cell parity pair, with 43,690 connections, spent more than 20 min in it in
  release, and the debug parity test timed out at 80 min. The parity test therefore runs with
  `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1` (both twins skip it alike).
  - Result: in release, the pair runs 300 steps bit-identically to its dense file (13.6 s),
    with CSR `w_in`, `w_hh_rec` and `w_out`.
  - No cell was born or removed in those 300 steps, so growth parity still rests on the
    synthetic growth tests.
  - The point-only reconstruction reads both storages (`RowsRef::entries`), and the small
    twin tests import under the budget, so it runs there.
- **Step parallelism.** The bench process used about 150 % CPU on 16 threads. The sparse
  step's row walk was already parallel; the per-cell phases around it ran serially. See
  "Parallel step" below.

### Parallel step (coordinator, 18 Dec)

**Profile.** Temporary lap timers (not committed) split `Runner::step` on the complete BANC,
first on 16 threads, then on 1. This laptop is shared and was loaded at 40 on 16 cores, so
the 16-thread figures understate the gain from parallel code. Per step:

| Phase | 1 thread (ms) | 16 threads (ms) | Before this change |
|---|---|---|---|
| Volume-transmission factors | 420 | 171 | parallel, O(cells x active sources) |
| Graded release and graded drive | 168 | 113 | sparse drive parallel; release serial |
| Threshold and homeostat decay (`decay_threshold_homeostasis_phase`) | 81 | 145 | serial |
| Synaptic filter | 74 | 106 | serial |
| Input phase and short-term plasticity | 65 | 97 | serial |
| Recurrent sparse row walk (`i_h0/accum`) | 84 | 45 | parallel |
| Layer-0 update (`spk_h0`) | 60 | 33 | parallel |
| Active dendrites | 25 | 24 | serial |
| Output stage | 24 | 31 | serial |

- The sparse matvec, the per-row walk in the accumulation, was already row-parallel under
  `can_parallel_light`. Each row's sum is formed by one task in ascending presynaptic order,
  so its result never depended on the split.
- Much of the serial per-cell cost is probably `precalculate_decays` (several `exp` calls),
  which runs once per cell for every use. This is not measured on its own.

**Change.** Every pass below computes each cell independently, so the result is the serial
result bit for bit.

- The rule is the step's own: `Runner::par_cells` is `can_parallel_light` (the
  `NM_SIM_PAR_LIGHT_*` thresholds and the worker budget) for passes outside the step body.
- Fixed blocks of `SPARSE_ROW_BLOCK` cells (1024; 8 in tests) form the partition.
- No sum crosses a block.
- Passes:
  - graded release events (`per_cell_blocks`, in cell order);
  - the sparse graded drive of `w_hh_rec`, `w_in` and `w_out`, which gains a parallel
    decision from the step in place of a fixed 65,536-synapse threshold, and splits rows
    into the same fixed blocks;
  - the AMPA/NMDA/GABA filter (each block runs the serial kernel on its cells);
  - the sensory and hidden short-term plasticity updates;
  - the threshold and homeostat decays;
  - active dendrites.

**Proof.**

- `parallel_per_cell_passes_match_serial` steps a sparse network with graded cells, STP,
  adaptive threshold, homeostasis and active dendrites, with growth and plasticity on. It
  runs twice, once forced serial and once forced parallel (8-cell blocks), and compares the
  whole snapshot after each of 200 steps.
- The dense `cpu_parallel_parity` tests now run the new parallel branches too, and pass.
- On the complete connectomes, the phase-4 binary and the parallel binary give the same
  state digest:
  - BANC, 40 steps: `c0ee0ce2ccc67f88` in four runs;
  - male CNS: `d015a48a0a930fa7`.

**Speed** (same laptop and load, the two binaries alternated):

- BANC: 1015 to 810 ms per step (-20 %).
- Male CNS: 1000 to 715 ms per step (-28 %).
- The synaptic filter went from 118 to 48 ms.
- The process still used only 120-140 % CPU because the laptop was oversubscribed about
  three times. A node with idle cores should gain more; measuring that needs a cluster node
  (not used without asking).

**Left serial or quadratic** (follow-ups):

- The volume-transmission field is parallel but O(cells x active neuromodulatory sources).
  A source grid that visits sources in the same order and skips only those beyond the
  radius would keep it bit-identical.
- The input phase outside STP and the output stage are still serial.
- Precomputing per-cell decays once per step (or per cell type) would remove most of the
  per-cell cost.

### Next PR: `feat/sparse-production-load` (review finding 2, after this branch merges)

The bench and tests load a sparse snapshot into a runner built from a small default
configuration. The production paths do not, so today a node cannot host BANC even though one
node has the memory for it. Parts (a) and (b) ship together: (a) alone would admit BANC to a
node and then abort the worker on the dense allocation of (b), taking down every network on that
node.

**(a) The size model assumes dense matrices.**

- Today:
  - `SnapshotMetadata` carries shapes only (`hidden_weight_shapes`, input and output rows and
    columns, `presence_bytes`). `snapshot_weight_shapes` turns them into dense matrices.
  - `estimate_runner_memory` charges `rows x cols x 8` for every weight, a presence ledger
    per slot, and a dense "initial" runner. For BANC that is about 293 GB.
  - Node admission and the memory-peak warnings (`main.rs` ~2982, ~6342), orchestrator
    placement (`distributed.rs` ~3544, ~3554), the N5 rule and central backup sizing all read
    this one estimate.
- Change:
  - The metadata decoder reads each matrix's `csr` without materialising it. It records the
    storage and the stored-synapse count: the last `indptr` entry, or the `values` length
    from a counting seed like `SnapshotPresenceMetadata`'s. It does the same for CSR presence
    matrices, and adds `w_hh_rec`, which the decoder skips today.
  - `SnapshotMetadata` gains a per-matrix storage and nnz. `resolved_storage(meta)` applies
    `weight_storage`, `auto` and `weight_storage_dense_max_bytes` exactly as the import does,
    sharing one function with `sparse::load_matrix`.
  - `estimate_runner_memory` charges sparse matrices `SparseRows` heap bytes, using one
    helper shared with `resident_weight_bytes`. It charges CSR presence from its nnz, and the
    ledger as the sparse runner keeps it.
  - Import peak: the decoded CSR vectors (indptr, indices and values in doubling vectors),
    plus the skeleton runner of (b), plus steady state minus weights.
  - Export peak: the CSR snapshot copy plus its JSON text.
  - The dense estimates do not change, and the existing estimate tests pin them.
- Proof:
  - Within the existing tolerance (+-11 %) of the measured complete loads: BANC peak RSS
    0.76 GB with 194 MB resident weights; male CNS 1.26 GB with 347 MB.
  - Within tolerance of `examples/mem_audit.rs` on the parity CSR snapshot.
  - Every consumer above is read once for its own dense assumptions (`rows * cols` on
    shapes).

**(b) The node load paths build a dense runner before the import.**

- Today:
  - `main.rs` ~6467 (node preload) and `distributed.rs` ~22545 (`LoadNetwork`) call
    `Runner::new(.., snapshot.net, ..)`. That builds random dense matrices at the snapshot's
    layer size (H x H, about 284 GB for BANC), and its morphology, before
    `import_snapshot` replaces them.
  - `distributed.rs` ~22503 also forces `use_morphology`, `morpho_growth_enabled` and
    `growth_enabled` on the pre-import configuration of every AARNN load.
- Change:
  - Add `Runner::for_snapshot_import(lif, stdp, &net, model, learning)`. It is a runner with
    the snapshot's settings, one-cell layers, no random weights and no morphology. The import
    replaces sizes, weights, topology and RNG state.
  - The two paths use it when the snapshot holds a CSR matrix, or its resolved storage
    (above) is sparse. Dense snapshots keep `Runner::new`, so their generator draws and
    results stay bit-identical.
  - The other `Runner::new` sites that take a snapshot's configuration are checked too:
    `main.rs` ~1899, ~3720, ~5742; `distributed.rs` ~2069, ~2271, ~2308, ~10602.
  - `LoadNetwork` stops forcing routed morphology on a snapshot whose matrices are sparse,
    and logs it. A later `ConfigPayload` that turns it on is refused (review finding 4).
- Proof:
  - A `LoadNetwork` of the parity CSR snapshot through the distributed path: the
    pre-import runner's resident weights are under 1 MB, the import succeeds, and the state
    digest equals the bench's.
  - The same under `systemd-run -p MemoryMax=4G` for BANC on this laptop.
  - Dense loads unchanged: existing load tests and the default-hash test.

### Review fixes (19 Dec)

- Finding 1, CSR snapshots loaded as all-zero brains by older binaries:
  - A CSR matrix is now written without `data`, so main's `Matrix2` (`data` required)
    refuses the file. Dense output is byte for byte as before.
  - `format_version` is 1 when a snapshot holds CSR and absent otherwise. A newer format is
    refused at import.
  - Checked against main's `runner_step_bench` (19 Dec): it refuses a CSR snapshot from this
    branch with ``missing field `data` ``. Files written before the fix carry `data: []` and
    still load there as all-zero matrices.
- Finding 3: a built network whose sparse or auto request is ignored (routed morphology) now
  records `weight_storage = dense`, so its own snapshot re-imports.
- Finding 4: `apply_config` refuses a configuration that turns on routed morphology for a
  runner with sparse layers, and keeps the old configuration.
- Finding 5, import rewiring (`apply_import_topology_sparse_rewiring`): with the flag on, it
  removes the lowest-scored `1 - keep_fraction` of the synapses and rescales the rest by a
  distance and region gain. The profiles that turn it on are C. elegans 0.74, Drosophila
  0.78, hexapod 0.80 and zebrafish 0.78; profile backfill turns it on for a snapshot that does
  not name it. The complete fly snapshots name it off. Decided:
  - Sparse storage is refused at import, with the reason, when rewiring would run (flag on, no
    runtime state, parameters that change synapses). Designed networks that rewire stay dense.
  - Connectome imports are never rewired, in either storage: `fix/connectome-no-import-rewiring`
    (off `main`) adds a provenance marker to the labels and skips rewiring for it.
- Second review of these fixes:
  - The import checked the sparse rules only after it had replaced the configuration, labels
    and weights. A refused import into a live runner left it half-applied, with sparse layers
    next to `use_morphology`, the state that panics. The weights are now loaded and checked
    against the snapshot's configuration before anything changes.
  - `Runner::import_config_json`, which keeps the weights, applies the finding 4 check too.
  - `apply_config` returns whether it applied the configuration. The distributed config loop
    and the UI no longer keep a refused configuration as `initial_config` or resize I/O to it.
  - A sparse request next to routed morphology is recorded as dense on every path: build,
    `apply_config` and config import.
  - `EnginePayloadKind::Auto` returns a checkpoint's import error. Before, it read the
    checkpoint as a default `NetworkConfig` and returned `Ok`.

### Production load (`feat/sparse-production-load`, 19 Dec)

Parts (a) and (b) of the plan above, together. Dense snapshots take the code paths they took
before.

- (a) Size model:
  - `sparse::stores_sparse` decides storage for the import (`load_matrix`) and the estimate
    alike.
  - The metadata decoder reads `w_hh_rec` and, for `w_in`, `w_hh_rec` and `w_out`, the
    shape, whether the matrix is CSR, and its entries (the last `indptr` offset; indices
    and values are skipped). A dense `data` matrix that loads sparse (only under explicit
    `sparse` storage or a lowered threshold) is charged every cell: its non-zero values
    would have to be parsed to be counted, on every metadata decode.
  - CSR presence matrices are counted row by row from their offsets, as
    `PresenceCounts::from_csr` stores them. Before, their bytes read as empty rows.
  - `SnapshotMetadata::loads_sparse` and `Snapshot::loads_sparse` say whether a snapshot
    loads sparse.
  - `estimate_runner_memory` charges a sparse matrix its rows (48 B a row, 12 B a synapse),
    its ledger track (32 B a row, 4 B a synapse), and what a running network adds per
    synapse (9 B). Its decoded CSR (three doubling vectors) counts while the whole snapshot
    is decoded: the import releases it as the rows are built. It charges an import shell
    instead of the dense initial runner, and, at export, the CSR copy and pretty text. A
    network that loads sparse has its own per-cell constants (state, copy, text). Every new
    term is zero, or the old one, for a snapshot that loads dense, so dense estimates are
    the same numbers.
  - The constants are fitted on BANC v888 (188,508 cells, 13.6 M synapses) and the male
    CNS v1 (211,577 cells, 26.1 M synapses), with `examples/mem_audit.rs`. `steady` there is
    the running network (after steps), which holds a fifth more than just after the import.
  - Morphology. A network that loads sparse holds a morphology of its synapses once it is
    imported, so the estimate charges one whenever the import will hold one, and admission
    never under-counts it:
    - The import builds one (`rebuild_morphology`, whatever `use_morphology` says) unless
      the realtime policy skips the build (`NM_REALTIME_DISABLE_MORPHO`, or
      `NM_REALTIME_IPC` above `NM_REALTIME_MORPHO_MAX_SYNAPSES`). It restores one the
      snapshot stores, whatever the policy says. `SnapshotMetadata::stores_morphology`
      reads that from `runtime_state.morph` without decoding it.
    - `estimate_morphology_synapses` counts the synapses as the build's upper bound does
      (`morpho_synapse_upper_bound`): every dense entry and stored sparse synapse.
    - Charged per synapse: 336 B held (the morphology and the runner's routing caches; 325
      measured); 40 B more at the import peak while it is built (19-46 measured), or 288 B
      while a stored one is decoded (not measured: counted as a second copy); in an
      export, 288 B for its copy (276 measured) and 1728 B of pretty JSON (1680-1714
      measured).
    - A dense load is not charged: its per-cell term was fitted on designed networks, and
      the metadata does not count a dense matrix's non-zero entries.
- (b) Load paths: `Runner::for_snapshot_import(.., loads_sparse)` is `Runner::new` for a
  dense snapshot, and for a sparse one #173's `Runner::import_shell`. The shell is the
  default network (one-cell layers, no morphology, 672 bytes of weights). Its import sets the snapshot network's I/O
  defaults, so it loads what `Runner::new` of the snapshot's own configuration loads. It is
  used by:
  - `LoadNetwork`, which logs the shell's weight bytes;
  - the node preload. Main's #175 imports every startup snapshot into a shell
    (`node_preload`). This branch adds two things there:
    - When a snapshot that loads sparse fails to import, `import_into_new_runner` keeps the
      shell. Building its configuration instead would give dense matrices of its size.
    - A preload left as a shell records no configuration fingerprint, so the
      orchestrator's `LoadNetwork` of the network is applied.
    - Test: `node_preload::tests::failed_sparse_import_keeps_the_shell`.
  - the warm-copy and reload rebuilds (`RunnerParameters::new_runner_for`);
  - the startup resize (`align_startup_snapshot`) and `network axon-delay-model`;
  - `examples/mem_audit.rs`, and `examples/runner_step_bench.rs --node-load`.
- An import builds a network file's morphology once. Before, `import_snapshot_inner`
  rebuilt it and the reset after it rebuilt the same morphology again. Main's #186 made the
  same change (the reset builds it). This branch had its own fix, and the merge keeps
  main's.
- Complete connectomes run with morphology. The import builds it from the sparse rows
  (`Morphology::from_weights_rows`), and #186 skips the uniqueness pass for a snapshot of
  connectome provenance (`[import-geometry] uniqueness skipped (connectome provenance)`),
  so the build finishes. Routed morphology (`use_morphology`) stays dense-only:
  `check_sparse_net` refuses it for sparse layers. Measured below.
- The synapse sites are not anatomical. `from_weights_rows` puts both sites of every
  synapse at the midpoint of its two somata, plus a hash jitter, so a connectome's
  morphology path lengths are soma-to-midpoint lengths, not neurite lengths. The fix is
  `fix/connectome-physical-coordinates` (sites at the connectome's own coordinates), and it
  waits for the user.
- Not changed, follow-ups:
  - A `Reset` control rebuilds `Runner::new(initial_config)`. For a connectome that is a
    random network of its size, dense, which the node cannot hold. It should reload the
    snapshot or refuse.
  - The UI's startup and `RecreateRunner` paths still import into `Runner::new` of their
    own configuration.
  - `PresenceTrack::from_sparse` collects each row without its exact capacity. On BANC the
    ledger holds 86 MiB after the import where 64 MiB would do; the first steps rebuild its
    rows at their size (63.6 MiB). The estimate's per-synapse terms cover it.
  - A full-snapshot export of a complete connectome with its morphology does not fit a
    node. The morphology's pretty JSON is 22.3 GiB for BANC and 41.8 GiB for the male CNS,
    and `export_network_json` (and the node's snapshot capture) builds the whole text in
    memory next to a copy of the morphology. Both morphology runs were OOM-killed in the
    export at 8G and 16G. The estimate's export peak now counts it, and the node's startup
    warning names it. Streaming the snapshot to its file, or a binary morphology, is the
    fix.
  - A dense load's estimate has no morphology term (see the size model).
  - A preload whose snapshot fails to decode (rather than to import) still builds its
    configuration, dense.
- Proof: see the results below.

### Production load results (19 Dec, this laptop)

The node load path, on the complete connectomes:

- Setup:
  - release `runner_step_bench` (`growth3d,morpho`), 5 steps;
  - before the merge with #185 and main, on the 18 Dec files, with morphology off
    (`NM_REALTIME_DISABLE_MORPHO=1`, then needed: see the hot spot below);
  - each run under `heavy-slot` and `systemd-run --user --scope -p MemoryMax=.. -p
    MemorySwapMax=0`.
- `--node-load` builds the runner as `LoadNetwork` does: `for_snapshot_import` of the
  snapshot's configuration. The default path imports into `Runner::new` of the default
  configuration, as the bench always did.

| Network | Cap | Pre-import resident weights | Peak RSS, node load / default | Digest, node load and default |
|---|---|---|---|---|
| BANC v888 | 4G | 672 B (import shell) | 768 / 781 MB | `6ac90f501e9c791f`, both |
| male CNS v1 | 8G | 672 B (import shell) | 1299 / 1297 MB | `e549124090fc5ac3`, both |

- After the load, BANC holds 13,620,865 recurrent, 19,493 input and 727 output synapses,
  with 194 MB of resident weights. The male CNS holds 26,028,386, 21,891 and 764, with
  347 MB.
- `distributed::load_network_imports_a_sparse_snapshot_like_a_direct_import` passed with
  `NM_SPARSE_PARITY_DIR` and `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1`, on 19 Dec at
  12:00 UTC, at commit `26bbcd05` (before the squash; its code is `8ed2ae68`'s but for a
  test-only change). It ran a `LoadNetwork` of the BANC parity CSR snapshot through the
  distributed path, and logged `[sparse] LoadNetwork of parity: 40 steps identical to a
  direct import`.
  - The whole snapshot state equals that of a direct import into a default runner, the
    bench's load, after the load and after 40 steps. The test compares the whole state, so
    it recorded no digest.
  - The feedback map and the growth I/O targets are compared separately: they are the
    configuration's own.
  - The parity pair was deleted afterwards, in a cleanup of the complete-import agent's
    `target`. Making it again needs its source on cpu-b and the lost subset configuration, so
    it was not remade. On the merged tree the test runs its synthetic CSR snapshot (growth
    and plasticity on) only.

Tests on the merged tree (main `5b2a5e41`, #185 squashed, merged as `933c064f`, tree
`36438a40`), 21 Dec; only these notes changed after it:

- `cargo fmt --check`, `cargo check --locked --all-features --lib --bins --tests` and clippy
  (workspace, all features, lib, bins and examples) pass. Clippy warns on no line this
  branch changes.
- Lib tests filtered to the sparse, default-storage, snapshot, import, neuron-shard, matrix,
  `apply_config`, estimate, `synapse_weight`, shell, preload and `load_network` tests:
  - all features: 204 passed, 0 failed, 2 ignored;
  - `growth3d,morpho`: 190 passed, 1 failed, 2 ignored. The failure is
    `a_long_import_never_slows_the_networks_already_stepping`, the timing comparison (all
    three of #190's attempts missed at a load average of 22-28); it passes in the
    all-features run;
  - default features: 137 passed, 2 failed, 1 ignored. Both failures reproduce on main
    `5b2a5e41` (2 runs of 2), so they are not from this branch, and CI runs all features:
    `node_preload::tests::network_file_preload_matches_full_build_preload` (#175: the
    shell's `spk_hist_h` holds 6 layers against 3, and `spk_hist_s` is empty) and
    `runner::sparse_tests::parallel_per_cell_passes_match_serial` (#185: without
    `growth3d` the small network does not spike in 200 steps).
  - `failed_sparse_import_keeps_the_shell`,
    `load_network_imports_a_sparse_snapshot_like_a_direct_import` (synthetic CSR snapshot),
    `estimate_charges_the_morphology_a_sparse_import_holds`, the estimate tests and the
    dense-default pin pass in every build they compile in.
- The integration tests were not rerun after the merge: on `135ee954` they were not
  reached (the job stopped in the lib tests); before the merge 33 of 33 binaries passed on
  #185 (`d4ed5cd5`).

Tests before the merge with #185 and main: the source of commit `8ed2ae68`, tested as tree
`56ddfe43` before the WIP commits were squashed.

- `cargo fmt --check`, clippy (workspace, all features, lib, bins and examples) and
  `cargo check --locked --all-features --lib --bins` all pass.
  - Clippy warns on only two changed lines: the `lif.clone()` and `stdp.clone()` of
    `Copy` parameters in the node preload. Both moved unchanged from main's line.
- `cargo test --all-features --lib --bin web_ui`: 1292 passed, 0 failed, 5 ignored; web_ui
  71 passed. The superdense dense-default pin is among them.
- `--features growth3d,morpho`, filtered to the sparse, import, snapshot, estimate and
  storage tests: 166 passed and 1 failed.
  - The failure is `a_long_import_never_slows_the_networks_already_stepping`, a timing
    comparison. At a load average of 21-31 from other agents, all three attempts missed
    the sensitivity bound: the bound is 4 times the longest stall the load causes.
  - Run alone it passes on attempt 2.
  - The non-superdense dense-default pin passes.
- Integration tests (all features): 32 of 33 binaries pass. `placement_cli` fails 4 of 4,
  parallel and serial: the binary links UCX (feature `mpi`), and UCX writes
  `inotify_add_watch(/run/user/1000/ucx) failed: No space left on device` to stdout when
  the user's inotify watches are used up. The JSON the test parses then has trailing
  characters. This is environmental and independent of this branch.

Estimate calibration, without morphology:

- Setup:
  - release `examples/mem_audit.rs` (`growth3d,morpho`), 5 steps;
  - each run under `heavy-slot` and `systemd-run --user --scope -p MemoryMax=.. -p
    MemorySwapMax=0`: 4G for BANC and 8G for the male CNS;
  - `NM_REALTIME_DISABLE_MORPHO=1`. The size model's sparse terms were fitted on these
    runs; the morphology term is fitted on the runs with morphology below.
- The binaries carried the measurement-only geometry profile below. It only runs under
  `NM_MORPHO_GEOM_PROFILE=1` and was never committed.
- Both imports load into an import shell. Its resident weights are 672 bytes before the
  import.

| Network | Live after import | Live after steps | Import peak | Export peak | Peak RSS |
|---|---|---|---|---|---|
| BANC v888 | 437.6 MiB | 523.7 MiB | 523.7 MiB | 2958.7 MiB | 2.16 GB |
| male CNS v1 | 667.7 MiB | 827.1 MiB | 824.6 MiB | 3542.0 MiB | 3.64 GB |

| Network | Estimate steady vs after steps | Import peak | Export peak |
|---|---|---|---|
| BANC v888 | 544.6 MiB, +4.0 % | 544.6 MiB, +4.0 % | 3002.7 MiB, +1.5 % |
| male CNS v1 | 859.5 MiB, +3.9 % | 859.5 MiB, +4.2 % | 3613.6 MiB, +2.0 % |

- All three are within the +-11 % tolerance.
- `steady` is 24-29 % above the live bytes just after the import. That is by design: it
  charges the running network.
- What the first steps add (`heap_bytes_breakdown` before and after the steps):
  - `conn_presence_rec` grows from 5.8 to 109.7 MiB (BANC) and from 6.5 to 205.0 MiB (male
    CNS). That is 8 B per stored synapse, materialised by the first step.
  - The presence ledger shrinks from 86.1 to 63.6 MiB and from 156.8 to 112.3 MiB, as the
    steps rebuild its rows at their size.
  - These two changes are what the 9 B per synapse running term charges.
- Rerun on the merged tree and the current files (`wt/aarnn-fly-complete/target/flyc/nets`,
  read-only), 20 steps: the same estimates, +4.0 % (BANC) and +3.9 % (male CNS) of the live
  bytes after steps, +4.0 % and +4.2 % of the import peak.

With morphology (19 Dec evening, merged tree, the estimate with its morphology term):

- Setup:
  - release `examples/mem_audit.rs` (`growth3d,morpho`) at `097cd487`, 20 steps,
    `--no-export --morph-json`;
  - the current files, read-only;
  - morphology on (no `NM_REALTIME_DISABLE_MORPHO`); both loads logged
    `[import-geometry] uniqueness skipped (connectome provenance)`;
  - each run alone under `heavy-slot` and `systemd-run --user --scope -p MemoryMax=.. -p
    MemorySwapMax=0`: 8G for BANC and 16G for the male CNS, with morphology off as the
    baseline at 4G and 8G, back to back;
  - a load average of 8-13 on 16 cores from other agents, so the step times are noisy.

| Network | Morphology | Peak RSS | Decode + import | Live after steps | Step mean / p50 |
|---|---|---|---|---|---|
| BANC v888 | off | 0.68 GB | 7.3 + 1.2 s | 523.8 MiB | 280.8 / 264.9 ms |
| BANC v888 | on | 5.25 GB | 7.4 + 58.9 s | 4748.7 MiB | 303.6 / 274.5 ms |
| male CNS v1 | off | 1.08 GB | 10.5 + 1.7 s | 827.5 MiB | 358.3 / 334.2 ms |
| male CNS v1 | on | 9.51 GB | 11.4 + 58.3 s | 8918.7 MiB | 362.9 / 331.7 ms |

- Steps cost about the same with morphology: +8 % and +1 % mean, +4 % and -1 % p50, within
  this laptop's noise. The reference without morphology from other runs (not repeated
  here) is 180-260 ms a step. Earlier 5-step runs at a heavier load gave 340-1155 ms means,
  with and without morphology alike.
- The morphology costs memory: 325 B a synapse held (BANC 4225 MiB for 13.64 M synapses,
  the male CNS 8091 MiB for 26.05 M), and the import grows from about 2 s to about 60 s.
  Of that, the morphology's synapse records are 768 and 1536 MiB (48 B each), the receive
  lists 298 and 576 MiB, the index maps 208 and 398 MiB, and the path caches 130 and
  249 MiB (`heap_bytes_breakdown`).

| Network | Estimate steady vs after steps | Import peak (heap) | Import peak vs peak RSS | Export peak |
|---|---|---|---|---|
| BANC v888 | 4915.9 MiB, +3.5 % | 5436.3 MiB, +10.8 % | +6.0 % | 41,841 MiB, not run |
| male CNS v1 | 9207.6 MiB, +3.2 % | 10,201.4 MiB, +3.0 % | +9.9 % | 82,605 MiB, not run |

- Both are within the +-11 % tolerance, and neither under-counts.
- The export was not run: the 5-step runs with an export were OOM-killed in it at 8G and
  16G. The morphology's pretty JSON alone is 22.3 GiB for BANC (1714 B a synapse) and
  41.8 GiB for the male CNS (1680 B), and compact 9.4 and 17.5 GiB (741 and 722 B). A
  full snapshot holds it next to a 276 B a synapse copy of the morphology. See the
  follow-ups above.

Morphology geometry hot spot (coordinator item 4): confirms #186.

#186 found the cause independently and fixed the load (`docs/execplans/morphology-slimming.md`,
"The uniqueness pass"). A complete fly's contacts sit at soma midpoints, which pack into 159
grid cells of 1/64, with 1.0 M in one. Its `UniquenessIndex` replaced `SegmentBoxGrid`, and a
snapshot of connectome provenance skips the pass. The profile here reached the same cause from
the designed networks and the BANC parity pair, and is kept as confirmation.

- Method:
  - Timers and counters were added to `enforce_unique_geometry` in a local patch
    (`NM_MORPHO_GEOM_PROFILE`, never committed).
  - Each network was run once through release `runner_step_bench --snapshot X --steps 1`,
    under `MemoryMax`, with `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1`.
  - BANC itself was not profiled here; #186 instrumented its pass.
- The networks:
  - the three designed files;
  - the 660-cell BANC parity pair, which is the only mid-size network with complete-import
    geometry. Its dense and CSR twins give identical counts.

| Network | Synapses | Total | Build | Segment pass | Relax 0 / 1 | Long segments | All-synapse fallback | Candidates mean / max | Conflicts |
|---|---|---|---|---|---|---|---|---|---|
| C. elegans file | 3,842 | 0.013 s | 0.005 s | 0.002 s | 0.003 / 0.003 s | 0 | 0 | 22.5 / 256 | 2,256 |
| zebrafish file | 48,328 | 0.236 s | 0.064 s | 0.032 s | 0.059 / 0.053 s | 0 | 0 | 4.2 / 69 | 1,331 |
| FAFB file (20k cells) | 915,051 | 5.63 s | 1.42 s | 0.72 s | 1.34 / 1.29 s | 0 | 0 | 7.0 / 409 | 183,363 |
| BANC parity pair | 43,690 | 0.218 s | 0.070 s | 0.052 s | 0.039 / 0.039 s | 0 | 0 | 146.5 / 1,742 | 30,325 |

- What agrees with #186:
  - The cause is density, not long segments. The all-synapse fallback (`candidates(..)`
    returning `None`) never fired, and no segment was long. `from_weights_rows` places both
    sites of a synapse at the midpoint of its two somata, plus a hash jitter, so every
    segment is a few `eps` long.
  - The candidate list is what grows: its length is the local density of soma-pair
    midpoints. The designed files spread their cells and get 4-22 candidates. The parity
    pair has complete-import geometry and gets 146.5: 21 times FAFB's, with 1/21 of its
    synapses.
  - BANC's layout, read from the snapshot (a Python count, not a morphology run): the
    13,641,085 soma-pair midpoints fall in 162 cells of 1/64, with up to 1,015,527 in one
    (#186, from the morphology: 159 and 1,015,253). The 188,508 somata are distinct points
    in only 132 cells.
  - The constraint cannot be met at that density. 13.6 M midpoints in 6.2e-4 of the unit
    volume are about 3.6e-4 apart, against `eps` = 0.0015, so each synapse has a few hundred
    neighbours within `eps`. #186 counted 2,136 conflicts a contact.
- With the old grid this predicted about 40 CPU-hours for BANC's pass (5.5e12 pair checks
  at the parity pair's 26 ns). #186's index cuts the box tests, but not the 2.9e10
  conflicts (about 4 h on this laptop), hence the provenance skip.
- The synapse sites are not anatomical. The skip leaves them at the soma midpoints. The fix
  is `fix/connectome-physical-coordinates`, which places them at the connectome's own
  coordinates. It waits for the user. #186's follow-up ("contacts on real neurites") is the
  same fix.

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
