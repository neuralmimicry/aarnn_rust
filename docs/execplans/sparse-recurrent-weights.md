# ExecPlan: sparse recurrent weights (complete connectomes on one node)

Status: plan, 18 Dec 2026. Branch `feat/sparse-recurrent-weights` (off `origin/main` 5680885e).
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
- Guards (c) for paths the fly imports switch off: Dale (`enforce_dale_constraints_over`,
  `dale_column_masks`, `dale_violation_count`), import rewiring
  (`apply_import_topology_sparse_rewiring`), morphology (`rebuild_morphology`,
  `repopulate_matrices_from_synapses`, `apply_morpho_evolution_result`,
  `reconstruct_point_only_import`, `reset_with_morphology_rebuild`,
  `apply_dendritic_bouton_plasticity_overlay`) and the device paths (`sync_cl_sparse_rec`,
  `run_device_plasticity`, `device_shapes_ok`, `device_buffer_estimate_bytes`,
  `record_gpu_sparse_released_events`). The OpenCL sparse buffers can later be built from
  `SparseRows` directly.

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

**Phase 3: shards and the distributed engine.**
- `install_shard_rows`, `compact_to_shard_rows`, `owned_weight_matrices`, `weight_matrix_ids`,
  `traffic` and `neuron_shard.rs` (`rows_of`, `canonicalize_runner`, `skeleton_snapshot_json`)
  slice `SparseRows` by row range. Each shard holds only its rows' edges, and the coordinator
  never builds the whole matrix.

**Phase 4: w_in and w_out** (7.5 and 1.1 GB dense at complete BANC). They fit in 60 GB for
phase 1, so phase 1 densifies them from CSR with a budget check. Phase 4 makes them sparse the
same way (the H x S input is mostly empty).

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
